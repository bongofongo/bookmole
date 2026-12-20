//! Every field the language has: its scope, canonical name, aliases and the shape of its value.
//! The public docs (`docs/query.md`) list the same table; a test keeps the two in step.

use super::ast::Scope;

/// What a field's value looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    /// Any text, kept as written.
    Text,
    /// One word of a closed vocabulary, lower case.
    Word(&'static [&'static str]),
    /// Any one word, lower case: a vocabulary that grows (kinds, colours).
    FreeWord,
    /// A highlight origin: a free word, written with `-` where the stored word has `_`.
    Origin,
    Isbn,
    Doi,
    Arxiv,
    /// A Zotero item, as Zotero's links name it.
    Zotero,
    Number,
    Date,
    /// A sub-query in parentheses, in this scope.
    Sub(Scope),
    /// A sub-query in parentheses, or a word or phrase.
    SubOrText(Scope),
    /// A permanent reference.
    Ref,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FieldDef {
    pub scope: Scope,
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub shape: Shape,
}

pub(crate) const STATES: &[&str] = &["reading", "finished", "put-down", "unread"];
pub(crate) const COPY_FORMS: &[&str] = &["file", "print", "app", "none"];
pub(crate) const ITEM_HAS: &[&str] = &["cover", "notes", "passages", "file"];
pub(crate) const PASSAGE_HAS: &[&str] = &["note", "annotation", "citation"];
pub(crate) const NOTE_HAS: &[&str] = &["links", "backlinks", "parts"];
pub(crate) const MARKS: &[&str] = &["highlight", "underline", "strikeout", "note", "text"];

const fn field(
    scope: Scope,
    name: &'static str,
    aliases: &'static [&'static str],
    shape: Shape,
) -> FieldDef {
    FieldDef {
        scope,
        name,
        aliases,
        shape,
    }
}

use Scope::{Items, Notes, Passages};

pub(crate) const FIELDS: &[FieldDef] = &[
    field(Items, "kind", &[], Shape::FreeWord),
    field(Items, "title", &[], Shape::Text),
    field(Items, "author", &["authors"], Shape::Text),
    field(Items, "tag", &["tags"], Shape::Text),
    field(Items, "year", &[], Shape::Number),
    field(Items, "lang", &["language"], Shape::Text),
    field(Items, "series", &[], Shape::Text),
    field(Items, "publisher", &[], Shape::Text),
    field(Items, "isbn", &[], Shape::Isbn),
    field(Items, "doi", &[], Shape::Doi),
    field(Items, "arxiv", &[], Shape::Arxiv),
    field(Items, "zotero", &[], Shape::Zotero),
    field(Items, "citekey", &["citation-key"], Shape::Text),
    field(Items, "list", &[], Shape::Text),
    field(Items, "state", &[], Shape::Word(STATES)),
    field(Items, "started", &[], Shape::Date),
    field(Items, "finished", &[], Shape::Date),
    field(Items, "added", &[], Shape::Date),
    field(Items, "removed", &[], Shape::Date),
    field(Items, "copy", &[], Shape::Word(COPY_FORMS)),
    field(Items, "has", &[], Shape::Word(ITEM_HAS)),
    field(Items, "ref", &[], Shape::Ref),
    field(Items, "passage", &["passages"], Shape::Sub(Passages)),
    field(Items, "note", &["notes"], Shape::Sub(Notes)),
    field(Items, "part-of", &[], Shape::SubOrText(Items)),
    field(Items, "has-part", &[], Shape::SubOrText(Items)),
    field(Items, "links-from", &[], Shape::SubOrText(Notes)),
    field(Passages, "item", &["book"], Shape::SubOrText(Items)),
    field(Passages, "colour", &["color"], Shape::FreeWord),
    field(Passages, "origin", &[], Shape::Origin),
    field(Passages, "marked", &[], Shape::Date),
    field(Passages, "page", &[], Shape::Number),
    field(Passages, "label", &["page-label"], Shape::Text),
    field(Passages, "mark", &[], Shape::Word(MARKS)),
    field(Passages, "has", &[], Shape::Word(PASSAGE_HAS)),
    field(Passages, "ref", &[], Shape::Ref),
    field(Passages, "cited-by", &[], Shape::Sub(Notes)),
    field(Passages, "links-from", &[], Shape::SubOrText(Notes)),
    field(Notes, "kind", &[], Shape::FreeWord),
    field(Notes, "title", &[], Shape::Text),
    field(Notes, "item", &["book"], Shape::SubOrText(Items)),
    field(Notes, "links-to", &[], Shape::SubOrText(Notes)),
    field(Notes, "links-from", &[], Shape::SubOrText(Notes)),
    field(Notes, "cites", &[], Shape::Sub(Passages)),
    field(Notes, "created", &[], Shape::Date),
    field(Notes, "changed", &[], Shape::Date),
    field(Notes, "has", &[], Shape::Word(NOTE_HAS)),
    field(Notes, "ref", &[], Shape::Ref),
];

/// Why a field name was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unresolved {
    Unknown,
    /// A field of these other scopes.
    ElsewhereIn(Vec<Scope>),
}

/// The field `name` (case-blind, alias or canonical) names in `scope`.
pub(crate) fn resolve(scope: Scope, name: &str) -> Result<&'static FieldDef, Unresolved> {
    let name = name.to_ascii_lowercase();
    let named = |f: &&FieldDef| f.name == name || f.aliases.contains(&name.as_str());
    if let Some(f) = FIELDS.iter().filter(|f| f.scope == scope).find(named) {
        return Ok(f);
    }
    let mut elsewhere: Vec<Scope> = FIELDS.iter().filter(named).map(|f| f.scope).collect();
    elsewhere.dedup();
    if elsewhere.is_empty() {
        Err(Unresolved::Unknown)
    } else {
        Err(Unresolved::ElsewhereIn(elsewhere))
    }
}

/// The canonical field `name` of `scope`; `None` for a name that is not one.
pub(crate) fn canonical(scope: Scope, name: &str) -> Option<&'static FieldDef> {
    FIELDS.iter().find(|f| f.scope == scope && f.name == name)
}

/// The canonical field names of `scope`, in the order the docs list them.
pub fn field_names(scope: Scope) -> Vec<&'static str> {
    FIELDS
        .iter()
        .filter(|f| f.scope == scope)
        .map(|f| f.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_name_or_alias_is_taken_twice_in_one_scope() {
        for scope in Scope::ALL {
            let mut seen = std::collections::HashSet::new();
            for f in FIELDS.iter().filter(|f| f.scope == scope) {
                for n in std::iter::once(&f.name).chain(f.aliases) {
                    assert!(seen.insert(*n), "{n} twice in {scope}");
                    assert_eq!(n.to_ascii_lowercase(), *n, "{n} is lower case");
                }
            }
        }
    }

    #[test]
    fn a_field_of_another_scope_says_which() {
        assert_eq!(
            resolve(Items, "colour"),
            Err(Unresolved::ElsewhereIn(vec![Passages]))
        );
        assert_eq!(resolve(Items, "Colr"), Err(Unresolved::Unknown));
        assert_eq!(resolve(Passages, "Color").unwrap().name, "colour");
    }

    /// `docs/query.md` lists every field, with its aliases, under "Fields of <scope>".
    #[test]
    fn the_docs_list_every_field() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/query.md");
        let doc = std::fs::read_to_string(path).expect("docs/query.md");
        let ticked = |cell: &str| -> Vec<String> {
            cell.split(',')
                .map(|s| s.trim().trim_matches('`').to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };
        for scope in Scope::ALL {
            let heading = format!("### Fields of {scope}");
            let section = doc
                .split_once(heading.as_str())
                .unwrap_or_else(|| panic!("no {heading}"))
                .1
                .split("\n#")
                .next()
                .unwrap_or_default();
            let listed: Vec<(String, Vec<String>)> = section
                .lines()
                .filter(|l| l.starts_with("| `"))
                .map(|l| {
                    let cells: Vec<&str> = l.split('|').collect();
                    (ticked(cells[1]).concat(), ticked(cells[2]))
                })
                .collect();
            let defined: Vec<(String, Vec<String>)> = FIELDS
                .iter()
                .filter(|f| f.scope == scope)
                .map(|f| {
                    let aliases = f.aliases.iter().map(|a| (*a).to_string()).collect();
                    (f.name.to_string(), aliases)
                })
                .collect();
            assert_eq!(listed, defined, "{heading}");
        }
    }
}
