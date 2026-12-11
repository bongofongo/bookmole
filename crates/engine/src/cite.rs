//! Citing items in writing kept elsewhere: a bibliography as BibLaTeX or CSL-JSON, and an item's
//! marked passages as Markdown whose citations Pandoc reads (`[@eliot1871middlemarch, p. 194]`).
//!
//! Everything here is a function of what is stored. Nothing is written back: a key made up for
//! an item that has none is made up again, the same, at the next export.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::book::Book;
use crate::storage::{Highlight, ItemField, ItemIdentifier};

/// What an item is cited from: its own record, and the one item it is a part of where there is
/// exactly one.
#[derive(Debug, Clone)]
pub struct CiteItem {
    pub book: Book,
    pub fields: Vec<ItemField>,
    pub identifiers: Vec<ItemIdentifier>,
    pub whole: Option<CiteWhole>,
}

/// The item another is a part of, and where in it the part sits.
#[derive(Debug, Clone)]
pub struct CiteWhole {
    pub book: Book,
    pub fields: Vec<ItemField>,
    pub locator: Option<String>,
}

/// The key one item is cited by in an export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiteKey {
    pub book_id: i64,
    pub key: String,
    /// The item holds no key: this one was made from its author, year and title.
    pub generated: bool,
    /// Another item holds or was given the same key, so one of them carries a number here.
    pub clashed: bool,
}

/// What an item's key is chosen from.
#[derive(Debug, Clone)]
pub struct KeySeed {
    pub book_id: i64,
    /// The key the item holds, where it holds one.
    pub stored: Option<String>,
    pub authors: Vec<String>,
    pub year: Option<i64>,
    pub title: Option<String>,
    /// Unix seconds. Of two items wanting one key, the earlier keeps it.
    pub created_at: i64,
    /// In Recently deleted: it keeps its place among those wanting its key until it is gone
    /// for good, so a key given to another does not move when it goes and comes back.
    pub removed: bool,
    /// The book's id in sync, where it has one: what orders two items alike in all else, the
    /// same on every device.
    pub gid: Option<String>,
}

/// The format of a bibliography.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BibliographyFormat {
    /// A `.bib` file BibLaTeX and Pandoc read; BibTeX reads all of it but `eprint`.
    BibLatex,
    /// A CSL-JSON array.
    CslJson,
}

/// A bibliography, and the key each item in it is cited by.
#[derive(Debug, Clone)]
pub struct Bibliography {
    pub text: String,
    pub keys: Vec<CiteKey>,
}

/// An item's marked passages as Markdown.
#[derive(Debug, Clone)]
pub struct Quotes {
    pub markdown: String,
    /// The items the Markdown cites, in the order first cited: the item, and any part of it a
    /// passage's page falls in.
    pub cited: Vec<CiteKey>,
    /// The highlights left out because no words were read under them.
    pub without_words: Vec<i64>,
}

/// A part of an item with the key it is cited by and where it sits.
#[derive(Debug, Clone)]
pub struct CitePart {
    pub key: CiteKey,
    pub locator: Option<String>,
}

const TITLE_SKIPPED: &[&str] = &["a", "an", "the", "on", "of", "in", "to", "and"];

/// The key an item asks for, and whether it was made up.
fn wanted_key(seed: &KeySeed) -> (String, bool) {
    match seed.stored.as_deref().and_then(crate::citekey::normalise) {
        Some(key) => (key, false),
        None => (generated_key(seed), true),
    }
}

/// An item wanting a key: the key, whether it was made up, and the item.
type Wanting<'a> = (String, bool, &'a KeySeed);

/// The items wanting one key (compared without case, as BibTeX compares keys), each group in the
/// order the key goes in: the key an item holds before one made up, then the item made first,
/// then by title, then by id in sync. Only the groups of `books` where they are named.
fn key_groups<'a>(
    seeds: &'a [KeySeed],
    books: Option<&[i64]>,
) -> (Vec<Vec<Wanting<'a>>>, HashSet<String>) {
    let mut groups: HashMap<String, Vec<Wanting<'a>>> = HashMap::new();
    for seed in seeds {
        let (key, generated) = wanted_key(seed);
        groups
            .entry(key.to_lowercase())
            .or_default()
            .push((key, generated, seed));
    }
    let all: HashSet<String> = groups.keys().cloned().collect();
    let chosen: Vec<Vec<Wanting<'a>>> = match books {
        None => groups.into_values().collect(),
        Some(books) => {
            let books: HashSet<i64> = books.iter().copied().collect();
            groups
                .into_values()
                .filter(|g| g.iter().any(|(.., s)| books.contains(&s.book_id)))
                .collect()
        }
    };
    let chosen = chosen
        .into_iter()
        .map(|mut g| {
            g.sort_by(|a, b| {
                (
                    a.1,
                    a.2.created_at,
                    &a.2.title,
                    a.2.gid.is_none(),
                    &a.2.gid,
                    a.2.book_id,
                )
                    .cmp(&(
                        b.1,
                        b.2.created_at,
                        &b.2.title,
                        b.2.gid.is_none(),
                        &b.2.gid,
                        b.2.book_id,
                    ))
            });
            g
        })
        .collect();
    (chosen, all)
}

/// The books among the groups of `books` (every group where `None`) whose place in their group
/// only their ids in sync decide: alike in all else to another wanting their key.
pub fn tied(seeds: &[KeySeed], books: Option<&[i64]>) -> Vec<i64> {
    let (groups, _) = key_groups(seeds, books);
    let mut out = Vec::new();
    for g in groups {
        for pair in g.windows(2) {
            if let [a, b] = pair
                && (a.1, a.2.created_at, &a.2.title) == (b.1, b.2.created_at, &b.2.title)
            {
                out.extend([a.2.book_id, b.2.book_id]);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The key each item is cited by, for every item wanting the key one of `books` wants (every
/// item where `None`). An item keeps the key it holds. One with none is given `authoryearword`
/// from its first author's surname, its year and the first telling word of its title, in
/// lowercase ASCII (`eliot1871middlemarch`). Where items want one key, the first in the order of
/// [`key_groups`] keeps it and the others carry `-2`, `-3`; a key an item holds is never numbered
/// in favour of one made up. A numbered key is never one another item wants, nor one given to
/// another item, and is short enough to be held. An item's key is the same whichever items are
/// asked for.
pub fn assign_keys(seeds: &[KeySeed], books: Option<&[i64]>) -> HashMap<i64, CiteKey> {
    // Keys alike but for their ends are cut to one before `-2`, so every group is numbered, in
    // the order of their keys, for any export to give the keys the whole library would.
    let (mut groups, wanted) = key_groups(seeds, None);
    groups.sort_by_cached_key(|g| g.first().map(|(key, ..)| key.to_lowercase()));
    let books: Option<HashSet<i64>> = books.map(|b| b.iter().copied().collect());
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = HashMap::new();
    for group in groups {
        let clashed = group.len() > 1;
        let asked = books
            .as_ref()
            .is_none_or(|b| group.iter().any(|(.., s)| b.contains(&s.book_id)));
        // Every number below the last one given in the group is given or refused, so the next
        // item starts above it: starting each at 1 is quadratic in the group's size.
        let mut n = 0;
        for (key, generated, seed) in group {
            n += 1;
            let mut given = if n == 1 {
                key.clone()
            } else {
                numbered(&key, n)
            };
            // Wanted is asked first, so a key refused as another's is not marked as given.
            while (n > 1 && wanted.contains(&given.to_lowercase()))
                || !taken.insert(given.to_lowercase())
            {
                n += 1;
                given = numbered(&key, n);
            }
            if !asked {
                continue;
            }
            out.insert(
                seed.book_id,
                CiteKey {
                    book_id: seed.book_id,
                    key: given,
                    generated,
                    clashed,
                },
            );
        }
    }
    out
}

/// `key` carrying `-n`, cut short enough that it can be held as a key.
fn numbered(key: &str, n: usize) -> String {
    let tail = format!("-{n}");
    let mut base = key.to_string();
    while base.len() + tail.len() > crate::citekey::MAX_LEN
        || base
            .chars()
            .next_back()
            .is_some_and(|c| !(c.is_alphanumeric() || c == '_'))
    {
        base.pop();
    }
    format!("{base}{tail}")
}

fn ascii_word(text: &str) -> String {
    crate::search::query::fold(text)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

fn generated_key(seed: &KeySeed) -> String {
    let surname = seed
        .authors
        .iter()
        .find(|a| !a.trim().is_empty())
        .map(|a| match name_of(a) {
            Name::Person { family, .. } => ascii_word(&family),
            Name::Literal(whole) => ascii_word(&whole),
        })
        .unwrap_or_default();
    let year = seed.year.map(|y| y.to_string()).unwrap_or_default();
    let folded = crate::search::query::fold(seed.title.as_deref().unwrap_or_default());
    let word = folded
        .split_whitespace()
        .map(ascii_word)
        .find(|w| !w.is_empty() && !TITLE_SKIPPED.contains(&w.as_str()))
        .unwrap_or_default();
    let mut key = format!("{surname}{year}{word}");
    key.truncate(64);
    if key.is_empty() || crate::citekey::normalise(&key).is_none() {
        return "item".into();
    }
    key
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Name {
    Person {
        family: String,
        given: String,
        /// `Jr.`, `III`: what BibTeX keeps apart as `Last, Jr, First`.
        suffix: Option<String>,
    },
    Literal(String),
}

/// What follows a surname and is no part of it or of the given names: as the library's names
/// read it.
fn is_suffix(part: &str) -> bool {
    crate::names::is_suffix(part.trim())
}

/// Whether text is written in Chinese, Japanese or Korean, where a name starts with the
/// family's.
fn is_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            u32::from(c),
            0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF
                | 0x2_0000..=0x2_FA1F
        )
    })
}

const BODIES: &[&str] = &[
    "society",
    "university",
    "institute",
    "institution",
    "committee",
    "association",
    "collaboration",
    "consortium",
    "group",
    "team",
    "council",
    "department",
    "organization",
    "organisation",
    "foundation",
    "press",
    "inc",
    "ltd",
    "project",
    "agency",
    "office",
    "ministry",
    "commission",
];

/// A stored name as a citation needs it. `Surname, Given` and `Surname, Given, Jr.` are taken at
/// their word. A name with no comma is split before its surname, particles kept with it; in
/// Chinese, Japanese or Korean script after its first word, the family's. One word, or a name
/// that reads as a body's (`The Middlemarch Society`, `Marks and Spencer`), is kept whole: see
/// [`names_a_body`].
fn name_of(stored: &str) -> Name {
    let stored = plain(stored);
    let stored = stored
        .trim_matches(|c: char| c == ',' || c == ' ')
        .to_string();
    let words: Vec<String> = stored
        .split([' ', ','])
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    let segments: Vec<&str> = stored.split(',').map(str::trim).collect();
    let body = words.first().is_some_and(|w| w == "the")
        || words.iter().any(|w| w == "and")
        || segments
            .iter()
            .enumerate()
            .any(|(i, s)| names_a_body(s, i > 0));
    if body || words.len() < 2 {
        return Name::Literal(stored);
    }
    let person = |family: &str, given: &str, suffix: Option<&str>| {
        let (family, given) = (family.trim(), given.trim());
        if family.is_empty() || given.is_empty() {
            Name::Literal(stored.clone())
        } else {
            Name::Person {
                family: family.into(),
                given: given.into(),
                suffix: suffix.map(|s| s.trim().to_string()),
            }
        }
    };
    match segments.as_slice() {
        [whole] => written_in_order(whole, None).unwrap_or_else(|| Name::Literal(stored.clone())),
        [whole, suffix] if is_suffix(suffix) => {
            written_in_order(whole, Some(suffix)).unwrap_or_else(|| Name::Literal(stored.clone()))
        }
        [family, given] => person(family, given, None),
        [family, given, suffix] if is_suffix(suffix) => person(family, given, Some(suffix)),
        [family, suffix, given] if is_suffix(suffix) => person(family, given, Some(suffix)),
        _ => Name::Literal(stored.clone()),
    }
}

/// A company's form, which as a part of a name of its own after the first (`Apple, Inc.`) makes the
/// name a body's. Never the first: a family name may be one (`Co, Zaldy`).
const COMPANY_FORMS: &[&str] = &["inc", "ltd", "llc", "co", "corp", "plc", "gmbh"];

/// Whether one part of a name between commas reads as a body's: it is a company's form alone,
/// after the first part (`after_first`, [`COMPANY_FORMS`]), or it has two words or more and one of
/// them is of [`BODIES`], unless that one is its last after an initial (`William H. Press`,
/// `W. H. Press Jr.`). So `W. K. Kellogg Foundation`, `University of California, Berkeley` and
/// `Wolfram Research, Inc.` are bodies, and `Press, William H.`, `Council, Ann` and `Co, Zaldy`
/// people.
fn names_a_body(segment: &str, after_first: bool) -> bool {
    let mut words: Vec<String> = segment
        .split(' ')
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    if after_first
        && let [only] = words.as_slice()
        && COMPANY_FORMS.contains(&only.as_str())
    {
        return true;
    }
    if words.len() > 2 && words.last().is_some_and(|w| is_suffix(w)) {
        words.pop();
    }
    let initial = |i: usize| words.get(i).is_some_and(|w| w.chars().count() == 1);
    words.len() >= 2
        && words.iter().enumerate().any(|(i, w)| {
            BODIES.contains(&w.as_str())
                && !(i + 1 == words.len() && i.checked_sub(1).is_some_and(initial))
        })
}

/// A name written given names first (`George Eliot`, `John Smith Jr.`), or family first in
/// Chinese, Japanese or Korean script (`村上 春樹`); `None` where it cannot be split.
fn written_in_order(whole: &str, suffix: Option<&str>) -> Option<Name> {
    let mut words: Vec<&str> = whole.split(' ').collect();
    let mut suffix = suffix.map(str::to_string);
    if suffix.is_none() && words.len() > 2 && words.last().is_some_and(|w| is_suffix(w)) {
        suffix = words.pop().map(str::to_string);
    }
    if is_cjk(whole) {
        let (family, given) = words.split_first()?;
        return (!given.is_empty()).then(|| Name::Person {
            family: (*family).to_string(),
            given: given.join(" "),
            suffix,
        });
    }
    let whole = words.join(" ");
    let family = crate::names::last_name(&whole);
    let display = crate::names::display_order(&whole);
    let given = display
        .strip_suffix(family.as_str())
        .map(|g| g.trim().trim_end_matches(',').trim().to_string())
        .filter(|g| !g.is_empty())?;
    (!family.is_empty()).then_some(Name::Person {
        family,
        given,
        suffix,
    })
}

/// Names from a detail holding CSL-JSON names, else nothing.
fn csl_names(value: &str) -> Vec<Name> {
    let Ok(Value::Array(names)) = serde_json::from_str::<Value>(value) else {
        return Vec::new();
    };
    names
        .iter()
        .take(MAX_NAMES)
        .filter_map(|n| {
            let part = |k: &str| {
                n.get(k)
                    .and_then(Value::as_str)
                    .map(plain)
                    .filter(|v| !v.is_empty())
            };
            match (part("family"), part("given"), part("literal")) {
                (Some(family), Some(given), _) => Some(Name::Person {
                    family,
                    given,
                    suffix: part("suffix"),
                }),
                (Some(one), None, _) | (None, Some(one), _) | (None, None, Some(one)) => {
                    Some(Name::Literal(one))
                }
                (None, None, None) => None,
            }
        })
        .collect()
}

/// The most names one list is read to.
const MAX_NAMES: usize = 200;

/// One item as every format writes it.
#[derive(Debug, Clone)]
struct Entry {
    csl_type: String,
    title: Option<String>,
    authors: Vec<Name>,
    editors: Vec<Name>,
    translators: Vec<Name>,
    year: Option<i64>,
    first_year: Option<i64>,
    container: Option<String>,
    volume: Option<String>,
    issue: Option<String>,
    pages: Option<String>,
    publisher: Option<String>,
    language: Option<String>,
    doi: Option<String>,
    isbn: Option<String>,
    arxiv: Option<String>,
    /// Other details passed on by their CSL names.
    other: BTreeMap<&'static str, String>,
}

/// The details passed on as they are, by CSL variable.
const PASSED_ON: &[&str] = &[
    "edition",
    "collection-title",
    "number-of-volumes",
    "chapter-number",
    "genre",
    "number",
    "event-title",
    "publisher-place",
];

fn entry(item: &CiteItem) -> Entry {
    let field = |fields: &[ItemField], name: &str| {
        fields
            .iter()
            .find(|f| f.field == name)
            .map(|f| f.value.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|v| !v.is_empty())
    };
    let own = |name: &str| field(&item.fields, name);
    let whole = item.whole.as_ref();
    let from_whole = |name: &str| whole.and_then(|w| field(&w.fields, name));
    let book = &item.book;

    let csl_type = own("type")
        .or_else(|| {
            book.shown_kind()
                .and_then(crate::kinds::profile)
                .map(|p| p.csl_type.to_string())
        })
        .unwrap_or_else(|| {
            if book.any_isbn().is_some() {
                "book".into()
            } else {
                "document".into()
            }
        });
    let names = |stored: &[String]| -> Vec<Name> {
        stored
            .iter()
            .filter(|a| !a.trim().is_empty())
            .take(MAX_NAMES)
            .map(|a| name_of(a))
            .collect()
    };
    let authors = own("author")
        .map(|v| csl_names(&v))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| names(&book.authors));
    let editors = own("editor")
        .or_else(|| from_whole("editor"))
        .map(|v| csl_names(&v))
        .unwrap_or_default();
    let editors = if editors.is_empty() && authors.is_empty() {
        // A whole with no editors named is credited to whoever it is filed under.
        whole.map(|w| names(&w.book.authors)).unwrap_or_default()
    } else {
        editors
    };
    let identifier = |scheme: &str| {
        item.identifiers
            .iter()
            .find(|i| i.scheme == scheme)
            .map(|i| i.value.clone())
    };
    let mut other = BTreeMap::new();
    for name in PASSED_ON {
        if let Some(v) = own(name) {
            other.insert(*name, v);
        }
    }
    Entry {
        csl_type,
        title: book.title.clone().filter(|t| !t.trim().is_empty()),
        authors,
        editors,
        translators: names(&book.translators),
        year: book
            .publish_year
            .or_else(|| whole.and_then(|w| w.book.publish_year)),
        first_year: book.first_published,
        container: own("container-title").or_else(|| {
            whole
                .and_then(|w| w.book.title.clone())
                .filter(|t| !t.trim().is_empty())
        }),
        volume: own("volume"),
        issue: own("issue"),
        pages: own("page").or_else(|| whole.and_then(|w| w.locator.clone())),
        publisher: book
            .publisher
            .clone()
            .or_else(|| whole.and_then(|w| w.book.publisher.clone())),
        language: book.language.clone(),
        doi: identifier("doi"),
        isbn: book
            .any_isbn()
            .and_then(first_isbn)
            .or_else(|| own("ISBN").as_deref().and_then(first_isbn))
            .or_else(|| whole.and_then(|w| w.book.any_isbn()).and_then(first_isbn)),
        arxiv: identifier("arxiv"),
        other,
    }
}

/// Most ISBNs looked through in one detail.
const MAX_ISBNS: usize = 16;

/// The first ISBN that checks out in text that may list several (`978-0-14-143954-9 0141439548`).
fn first_isbn(text: &str) -> Option<String> {
    text.split([',', ';']).take(MAX_ISBNS).find_map(|part| {
        crate::book::normalize_isbn(part).or_else(|| {
            part.split_whitespace()
                .take(MAX_ISBNS)
                .find_map(crate::book::normalize_isbn)
        })
    })
}

fn arxiv_url(id: &str) -> String {
    format!("https://arxiv.org/abs/{id}")
}

/// A bibliography of `items` in `format`, each under its key in `keys`, sorted by key. An item
/// with no key in `keys` is left out.
pub fn bibliography(
    items: &[CiteItem],
    keys: &HashMap<i64, CiteKey>,
    format: BibliographyFormat,
) -> Bibliography {
    let mut keyed: Vec<(&CiteKey, &CiteItem)> = items
        .iter()
        .filter_map(|i| Some((keys.get(&i.book.id?)?, i)))
        .collect();
    keyed.sort_by(|a, b| {
        (a.0.key.to_lowercase(), &a.0.key).cmp(&(b.0.key.to_lowercase(), &b.0.key))
    });
    keyed.dedup_by(|a, b| a.0.book_id == b.0.book_id);
    // Each entry is made as it is written, so a large library is never held as entries at once.
    let text = match format {
        BibliographyFormat::BibLatex => {
            let mut text = String::new();
            for (n, (k, i)) in keyed.iter().enumerate() {
                if n > 0 {
                    text.push('\n');
                }
                text.push_str(&biblatex(&k.key, &entry(i)));
            }
            text
        }
        BibliographyFormat::CslJson => {
            use serde::Serializer as _;
            let mut out = Vec::new();
            let written = serde_json::Serializer::pretty(&mut out)
                .collect_seq(keyed.iter().map(|(k, i)| csl(&k.key, &entry(i))));
            let mut text = match written {
                Ok(()) => String::from_utf8(out).unwrap_or_else(|_| "[]".into()),
                Err(_) => "[]".into(),
            };
            text.push('\n');
            text
        }
    };
    Bibliography {
        text,
        keys: keyed.into_iter().map(|(k, _)| k.clone()).collect(),
    }
}

fn csl_name(name: &Name) -> Value {
    match name {
        Name::Person {
            family,
            given,
            suffix,
        } => {
            let mut out = json!({ "family": plain(family), "given": plain(given) });
            if let Some(suffix) = suffix {
                out["suffix"] = plain(suffix).into();
            }
            out
        }
        Name::Literal(whole) => json!({ "literal": plain(whole) }),
    }
}

/// Text as CSL-JSON carries it: on one line, without control characters.
fn plain(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn csl(key: &str, e: &Entry) -> Value {
    let mut out = Map::new();
    let mut put = |name: &str, value: Option<Value>| {
        if let Some(v) = value {
            out.insert(name.to_string(), v);
        }
    };
    let text = |v: &Option<String>| v.as_deref().map(|t| Value::String(plain(t)));
    let names = |n: &[Name]| (!n.is_empty()).then(|| n.iter().map(csl_name).collect());
    let date = |y: Option<i64>| y.map(|y| json!({ "date-parts": [[y]] }));
    put("id", Some(key.into()));
    put("citation-key", Some(key.into()));
    put("type", Some(e.csl_type.clone().into()));
    put("title", text(&e.title));
    put("author", names(&e.authors));
    put("editor", names(&e.editors));
    put("translator", names(&e.translators));
    put("issued", date(e.year));
    put(
        "original-date",
        date(e.first_year.filter(|y| e.year.is_some_and(|i| i != *y))),
    );
    put("container-title", text(&e.container));
    put("volume", text(&e.volume));
    put("issue", text(&e.issue));
    put("page", text(&e.pages));
    put("publisher", text(&e.publisher));
    put("language", text(&e.language));
    put("DOI", text(&e.doi));
    put("ISBN", text(&e.isbn));
    put(
        "URL",
        e.arxiv
            .as_deref()
            .filter(|_| e.doi.is_none())
            .map(|id| arxiv_url(id).into()),
    );
    if let Some(id) = &e.arxiv {
        put("note", Some(format!("arXiv:{id}").into()));
    }
    for (name, value) in &e.other {
        put(name, Some(plain(value).into()));
    }
    Value::Object(out)
}

fn bib_type(e: &Entry) -> &'static str {
    match e.csl_type.as_str() {
        "article-journal" | "article-magazine" | "article-newspaper" => "article",
        "article" if e.container.is_some() => "article",
        "paper-conference" => "inproceedings",
        "book" => "book",
        "chapter" => "incollection",
        "thesis" => "thesis",
        "report" => "report",
        "dataset" => "dataset",
        _ => "misc",
    }
}

/// Text as a BibTeX value reads it: each character TeX would act on is written as itself. A brace
/// is written as a command, since BibTeX counts every brace, a backslash before it or not.
fn bib_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
    {
        match c {
            '\\' => out.push_str("\\textbackslash{}"),
            '{' => out.push_str("\\textbraceleft{}"),
            '}' => out.push_str("\\textbraceright{}"),
            '&' | '%' | '$' | '#' | '_' => {
                out.push('\\');
                out.push(c);
            }
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A DOI, an identifier or an address, which BibLaTeX reads as written: only what would end the
/// value early is spelled out.
fn bib_verbatim(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .map(|c| match c {
            '{' => "%7B".to_string(),
            '}' => "%7D".to_string(),
            c => c.to_string(),
        })
        .collect()
}

fn bib_names(names: &[Name]) -> String {
    names
        .iter()
        .map(|n| match n {
            Name::Person {
                family,
                given,
                suffix: Some(suffix),
            } => format!(
                "{}, {}, {}",
                bib_name_part(family),
                bib_name_part(suffix),
                bib_name_part(given)
            ),
            Name::Person { family, given, .. } => {
                format!("{}, {}", bib_name_part(family), bib_name_part(given))
            }
            Name::Literal(whole) => format!("{{{}}}", bib_text(whole)),
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

/// One part of a name, braced where BibTeX would split it: at a comma, or at `and`.
fn bib_name_part(part: &str) -> String {
    let text = bib_text(part);
    let splits = part.contains(',')
        || part
            .split_whitespace()
            .any(|w| w.eq_ignore_ascii_case("and"));
    if splits { format!("{{{text}}}") } else { text }
}

/// A page range with the dash BibTeX wants between two numbers.
fn bib_pages(pages: &str) -> String {
    let pages = pages.replace(['\u{2013}', '\u{2014}'], "-");
    match pages.split_once('-') {
        Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() && !b.contains('-') => {
            format!("{}--{}", bib_text(a.trim()), bib_text(b.trim()))
        }
        _ => bib_text(&pages),
    }
}

fn biblatex(key: &str, e: &Entry) -> String {
    let kind = bib_type(e);
    let mut lines: Vec<(&str, String)> = Vec::new();
    let mut put = |name: &'static str, value: Option<String>| {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            lines.push((name, v));
        }
    };
    let text = |v: &Option<String>| v.as_deref().map(bib_text);
    put("author", Some(bib_names(&e.authors)));
    put("editor", Some(bib_names(&e.editors)));
    put("translator", Some(bib_names(&e.translators)));
    put("title", text(&e.title));
    put("year", e.year.map(|y| y.to_string()));
    put(
        "origyear",
        e.first_year
            .filter(|y| e.year.is_some_and(|i| i != *y))
            .map(|y| y.to_string()),
    );
    let container = match kind {
        "article" => "journal",
        "incollection" | "inproceedings" => "booktitle",
        _ => "howpublished",
    };
    put(container, text(&e.container));
    put("volume", text(&e.volume));
    put(
        "number",
        text(&e.issue).or_else(|| text(&e.other.get("number").cloned())),
    );
    put("pages", e.pages.as_deref().map(bib_pages));
    put("publisher", text(&e.publisher));
    put("edition", text(&e.other.get("edition").cloned()));
    put("series", text(&e.other.get("collection-title").cloned()));
    put("type", text(&e.other.get("genre").cloned()));
    put("doi", e.doi.as_deref().map(bib_verbatim));
    put("isbn", e.isbn.as_deref().map(bib_text));
    if let Some(id) = &e.arxiv {
        put("eprint", Some(bib_verbatim(id)));
        put("eprinttype", Some("arxiv".into()));
        if e.doi.is_none() {
            put("url", Some(bib_verbatim(&arxiv_url(id))));
        }
    }
    let mut out = format!("@{kind}{{{key},\n");
    for (name, value) in lines {
        out.push_str(&format!("  {name} = {{{value}}},\n"));
    }
    out.push_str("}\n");
    out
}

/// Text as Pandoc's Markdown shows it, character for character: whatever would start emphasis,
/// a link, a citation, code, maths or markup is written with a backslash before it.
fn md_exact(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 8);
    for (i, c) in line.chars().enumerate() {
        let leads = i == 0 && matches!(c, '#' | '>' | '-' | '+' | '=' | '|' | ':');
        if leads
            || matches!(
                c,
                '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '&' | '@' | '$' | '^' | '~'
            )
        {
            out.push('\\');
        }
        out.push(c);
    }
    // A list's marker at the start of a line: `1.`, `1)`, `a.`, `iv)`, `(c)`.
    if out.starts_with('(')
        && let Some(n) = list_marker(&out[1..])
        && out[1 + n..].starts_with(')')
    {
        out.insert(0, '\\');
    } else if let Some(n) = list_marker(&out)
        && matches!(out[n..].chars().next(), Some('.' | ')'))
    {
        out.insert(n, '\\');
    }
    out
}

/// A key as a Pandoc citation: `@key` where Pandoc reads the key whole that way (letters, digits
/// and `_`, with punctuation only between them), else `@{key}`.
fn cite(key: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let chars: Vec<char> = key.chars().collect();
    let whole = chars.first().is_some_and(|c| word(*c))
        && chars.iter().enumerate().all(|(i, c)| {
            word(*c) || (":.#$%&-+?<>~/".contains(*c) && chars.get(i + 1).is_some_and(|n| word(*n)))
        });
    if whole {
        format!("@{key}")
    } else {
        format!("@{{{key}}}")
    }
}

/// The length of what Pandoc may take for a list's number at the start of `line`: digits, one
/// letter, or a roman numeral. All of it is ASCII, so the length is in bytes too.
fn list_marker(line: &str) -> Option<usize> {
    let n = line.chars().take_while(char::is_ascii_alphanumeric).count();
    let run = line.get(..n)?;
    let numbered = run.chars().all(|c| c.is_ascii_digit())
        || n == 1
        || run.chars().all(|c| "ivxlcdmIVXLCDM".contains(c));
    (n > 0 && numbered).then_some(n)
}

fn block_quote(text: &str) -> String {
    let mut out = String::new();
    for line in text.trim().lines() {
        let line = line.trim();
        if line.is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str("> ");
            out.push_str(&md_exact(line));
            out.push('\n');
        }
    }
    out
}

/// A page label as a citation's locator, where it can be written as one: letters and digits,
/// and one dash for a range. Anything else (`A-3`, `12, 14`) gives none, and the citation
/// names the item alone.
fn locator(label: &str) -> Option<String> {
    let label = label.trim().replace(['\u{2013}', '\u{2014}'], "-");
    let plain = |s: &str| !s.is_empty() && s.len() <= 16 && s.chars().all(char::is_alphanumeric);
    match label.split_once('-') {
        None if plain(&label) => Some(format!("p. {label}")),
        Some((a, b)) if plain(a) && plain(b) && a.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("pp. {a}-{b}"))
        }
        _ => None,
    }
}

/// The pages a part's locator spans, where it is one number or two with a dash.
fn page_span(locator: &str) -> Option<(u32, u32)> {
    let locator = locator.trim().replace(['\u{2013}', '\u{2014}'], "-");
    let number = |s: &str| {
        let s = s.trim();
        (!s.is_empty() && s.len() <= 9 && s.chars().all(|c| c.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    match locator.split_once('-') {
        None => number(&locator).map(|n| (n, n)),
        Some((a, b)) => {
            let (a, b) = (number(a)?, number(b)?);
            (a <= b).then_some((a, b))
        }
    }
}

/// The marked passages of an item as Markdown: each as a block quote of its words, exactly,
/// followed by a citation with the page as the document prints it, then what the reader wrote
/// beside it. A passage on a page that exactly one of the item's parts spans is cited as that
/// part. A highlight with no words is left out and listed.
pub fn quotes(item: &Book, key: &CiteKey, parts: &[CitePart], highlights: &[Highlight]) -> Quotes {
    let spans: Vec<(&CitePart, (u32, u32))> = parts
        .iter()
        .filter_map(|p| Some((p, page_span(p.locator.as_deref()?)?)))
        .collect();
    let mut cited: Vec<CiteKey> = vec![key.clone()];
    let mut without_words = Vec::new();
    let title = Some(one_line(item.display_title()))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "(untitled)".to_owned());
    let mut out = format!("# {}\n\n", heading(&title));
    let mut by = Vec::new();
    let authors: Vec<String> = item
        .authors
        .iter()
        .map(|a| one_line(a))
        .filter(|a| !a.is_empty())
        .collect();
    if !authors.is_empty() {
        by.push(authors.join(", "));
    }
    if let Some(year) = item.publish_year {
        by.push(format!("({year})"));
    }
    let by = md_exact(&by.join(" "));
    let citation = format!("[{}]", cite(&key.key));
    if by.is_empty() {
        out.push_str(&citation);
    } else {
        out.push_str(&format!("{by} {citation}"));
    }
    out.push('\n');

    for h in highlights {
        let words = cleaned(&h.text);
        let words = words.trim();
        // The reader's own note is their Markdown; an app's is plain text, written as it reads.
        let said = match h.annotation.as_deref().map(cleaned) {
            Some(own) if !own.trim().is_empty() => Some(own.trim().to_owned()),
            _ => h
                .origin_note
                .as_deref()
                .and_then(|note| line_block(&cleaned(note))),
        };
        if h.text_unavailable || (words.is_empty() && said.is_none()) {
            without_words.push(h.id);
            continue;
        }
        let label = h
            .page_label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty());
        let page = label.and_then(|l| {
            l.chars()
                .all(|c| c.is_ascii_digit())
                .then(|| l.parse::<u32>().ok())
                .flatten()
        });
        let within: Vec<&CitePart> = match page {
            Some(n) => spans
                .iter()
                .filter(|(_, (a, b))| (*a..=*b).contains(&n))
                .map(|(p, _)| *p)
                .collect(),
            None => Vec::new(),
        };
        let cites = match within.as_slice() {
            [one] => &one.key,
            _ => key,
        };
        if !cited.iter().any(|c| c.book_id == cites.book_id) {
            cited.push(cites.clone());
        }
        let citation = match label.and_then(locator) {
            Some(locator) => format!("[{}, {locator}]", cite(&cites.key)),
            None => format!("[{}]", cite(&cites.key)),
        };
        out.push('\n');
        if !words.is_empty() {
            out.push_str(&block_quote(words));
            out.push('\n');
        }
        out.push_str(&citation);
        out.push('\n');
        if let Some(said) = said {
            out.push('\n');
            out.push_str(&said);
            out.push('\n');
        }
    }
    Quotes {
        markdown: out,
        cited,
        without_words,
    }
}

/// Text with no control but line breaks and tabs: a form feed, a vertical tab, a carriage return
/// not before a line break, or a next-line parts words, so it is a space. Nothing where only
/// white space and characters that show nothing are left (a byte-order mark, a zero-width
/// space). Done before escaping: a control taken out after would leave what followed it at the
/// start of a line, unescaped.
fn cleaned(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' | '\u{b}' | '\u{c}' | '\u{85}' => out.push(' '),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    if out.chars().all(|c| c.is_whitespace() || shows_nothing(c)) {
        out.clear();
    }
    out
}

/// Whether `c` is drawn as nothing: Unicode's default-ignorable code points, and the braille
/// blank.
fn shows_nothing(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x2800
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFF8
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// Plain text as a Pandoc line block, `| ` before each line, which keeps its lines and their
/// indent, each escaped; `None` where it has no words. Blank lines before and after are left out.
fn line_block(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let first = lines.iter().position(|l| !l.trim_start().is_empty())?;
    let last = lines.iter().rposition(|l| !l.trim_start().is_empty())?;
    let block: Vec<String> = lines
        .get(first..=last)?
        .iter()
        .map(|line| {
            if line.is_empty() {
                "|".to_owned()
            } else {
                format!("| {}", md_exact(line))
            }
        })
        .collect();
    Some(block.join("\n"))
}

/// A title as an ATX heading's text: escaped as any text, and what Pandoc would take for the
/// heading's end escaped too, so it is read as text. That is a run of `#` at the end, with or
/// without a space before it (`C#`), and attributes in braces (`{#id}`, `{.class}`, `{-}`,
/// `{key=value}`); a brace in a quoted value may close them, so every `{` goes.
fn heading(title: &str) -> String {
    let body = title.trim_end_matches('#');
    let run = title.len() - body.len();
    let mut out = md_exact(body);
    if run == 0 && body.ends_with('}') {
        out = out.replace('{', "\\{");
    }
    out.push_str(&"\\#".repeat(run));
    out
}

/// Text on one line, as a heading or a by-line needs it: each run of white space, line breaks
/// among it, is one space, and no control is kept. Nothing where nothing would show.
fn one_line(text: &str) -> String {
    let line = text
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if line.chars().all(|c| c == ' ' || shows_nothing(c)) {
        return String::new();
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(book_id: i64, stored: Option<&str>, author: &str, year: i64, title: &str) -> KeySeed {
        KeySeed {
            book_id,
            stored: stored.map(Into::into),
            authors: if author.is_empty() {
                Vec::new()
            } else {
                vec![author.into()]
            },
            year: (year != 0).then_some(year),
            title: (!title.is_empty()).then(|| title.into()),
            created_at: book_id,
            removed: false,
            gid: None,
        }
    }

    fn key_of(keys: &HashMap<i64, CiteKey>, id: i64) -> &str {
        &keys[&id].key
    }

    #[test]
    fn a_key_is_made_from_surname_year_and_the_first_telling_word() {
        let keys = assign_keys(
            &[
                seed(1, None, "George Eliot", 1871, "Middlemarch"),
                seed(
                    2,
                    None,
                    "Borges, Jorge Luis",
                    1944,
                    "The Garden of Forking Paths",
                ),
                seed(
                    3,
                    None,
                    "Gabriel García Márquez",
                    1967,
                    "Cien años de soledad",
                ),
                seed(
                    4,
                    None,
                    "Ludwig van Beethoven",
                    0,
                    "On the Heiligenstadt Testament",
                ),
                seed(5, None, "", 1611, "The Holy Bible"),
                seed(6, None, "The Middlemarch Society", 2020, "Annual Report"),
                seed(7, None, "", 0, ""),
                seed(8, None, "夏目漱石", 1914, "こころ"),
            ],
            None,
        );
        assert_eq!(key_of(&keys, 1), "eliot1871middlemarch");
        assert_eq!(key_of(&keys, 2), "borges1944garden");
        assert_eq!(key_of(&keys, 3), "marquez1967cien");
        assert_eq!(key_of(&keys, 4), "vanbeethovenheiligenstadt");
        assert_eq!(key_of(&keys, 5), "1611holy");
        assert_eq!(key_of(&keys, 6), "themiddlemarchsociety2020annual");
        assert_eq!(key_of(&keys, 7), "item");
        assert_eq!(key_of(&keys, 8), "1914");
        assert!(keys.values().all(|k| k.generated && !k.clashed));
        for k in keys.values() {
            assert_eq!(
                crate::citekey::normalise(&k.key).as_deref(),
                Some(k.key.as_str())
            );
        }
    }

    #[test]
    fn a_held_key_is_kept_and_a_made_one_gives_way() {
        let keys = assign_keys(
            &[
                seed(1, None, "George Eliot", 1871, "Middlemarch"),
                seed(
                    2,
                    Some("Eliot1871Middlemarch"),
                    "George Eliot",
                    1871,
                    "Middlemarch",
                ),
                seed(3, Some("@eliot_romola"), "George Eliot", 1863, "Romola"),
                seed(4, None, "George Eliot", 1871, "Middlemarch: A Study"),
            ],
            None,
        );
        assert_eq!(key_of(&keys, 2), "Eliot1871Middlemarch");
        assert!(!keys[&2].generated && keys[&2].clashed);
        assert_eq!(key_of(&keys, 1), "eliot1871middlemarch-2");
        assert!(keys[&1].generated && keys[&1].clashed);
        assert_eq!(key_of(&keys, 4), "eliot1871middlemarch-3");
        assert_eq!(key_of(&keys, 3), "eliot_romola");
        assert!(!keys[&3].clashed);
    }

    #[test]
    fn two_items_holding_one_key_are_told_apart_and_marked() {
        let keys = assign_keys(
            &[
                seed(9, Some("eliot1871"), "George Eliot", 1871, "Middlemarch"),
                seed(
                    3,
                    Some("Eliot1871"),
                    "George Eliot",
                    1871,
                    "Middlemarch, volume 2",
                ),
                seed(
                    5,
                    Some("eliot1871-2"),
                    "George Eliot",
                    1872,
                    "Middlemarch, volume 3",
                ),
            ],
            None,
        );
        assert_eq!(key_of(&keys, 3), "Eliot1871", "the earlier item keeps it");
        assert_eq!(key_of(&keys, 5), "eliot1871-2");
        assert_eq!(key_of(&keys, 9), "eliot1871-3");
        assert!(keys[&3].clashed && keys[&9].clashed && !keys[&5].clashed);
    }

    /// A numbered key is one a key can be, however long the key it numbers; a key wanted by
    /// another item is never given as a number; items made in one second with one title are
    /// ordered by their ids in sync; only the groups asked for are given keys.
    #[test]
    fn numbered_keys_stay_keys_and_ties_go_by_the_id_in_sync() {
        let long = "e".repeat(crate::citekey::MAX_LEN);
        let keys = assign_keys(
            &[
                seed(1, Some(&long), "George Eliot", 1871, "Middlemarch"),
                seed(2, Some(&long), "George Eliot", 1871, "Middlemarch"),
                seed(3, Some("eliot1871-2"), "George Eliot", 1872, "Middlemarch"),
                seed(4, Some("eliot1871"), "George Eliot", 1871, "Middlemarch"),
                seed(5, Some("eliot1871"), "George Eliot", 1871, "Middlemarch"),
            ],
            None,
        );
        let second = key_of(&keys, 2);
        assert_eq!(crate::citekey::normalise(second).as_deref(), Some(second));
        assert!(second.ends_with("-2") && second.len() <= crate::citekey::MAX_LEN);
        assert_eq!(key_of(&keys, 3), "eliot1871-2");
        assert_eq!(key_of(&keys, 5), "eliot1871-3", "not the key book 3 holds");

        let mut tied = vec![
            seed(7, Some("brooke1871"), "Dorothea Brooke", 1871, "Notes"),
            seed(8, Some("brooke1871"), "Dorothea Brooke", 1871, "Notes"),
        ];
        for s in &mut tied {
            s.created_at = 100;
        }
        assert_eq!(super::tied(&tied, None), [7, 8]);
        tied[0].gid = Some("ff".into());
        tied[1].gid = Some("0a".into());
        let keys = assign_keys(&tied, Some(&[7]));
        assert_eq!(key_of(&keys, 8), "brooke1871");
        assert_eq!(key_of(&keys, 7), "brooke1871-2");

        let mut gone = seed(10, None, "George Eliot", 1871, "Middlemarch");
        gone.removed = true;
        let seeds = [gone, seed(11, None, "George Eliot", 1871, "Middlemarch")];
        let keys = assign_keys(&seeds, Some(&[11]));
        assert_eq!(
            key_of(&keys, 11),
            "eliot1871middlemarch-2",
            "the removed one holds its place"
        );
        assert_eq!(
            assign_keys(
                &[seed(12, None, "Celia Brooke", 1871, "Letters")],
                Some(&[99])
            )
            .len(),
            0
        );
    }

    #[test]
    fn names_are_split_only_where_the_surname_is_plain() {
        let person = |f: &str, g: &str| Name::Person {
            family: f.into(),
            given: g.into(),
            suffix: None,
        };
        let suffixed = |f: &str, g: &str| Name::Person {
            family: f.into(),
            given: g.into(),
            suffix: Some("Jr.".into()),
        };
        assert_eq!(name_of("George Eliot"), person("Eliot", "George"));
        assert_eq!(
            name_of("Borges, Jorge Luis"),
            person("Borges", "Jorge Luis")
        );
        assert_eq!(
            name_of("Ludwig van Beethoven"),
            person("van Beethoven", "Ludwig")
        );
        for stored in [
            "Martin Luther King, Jr.",
            "Martin Luther King Jr.",
            "King, Martin Luther, Jr.",
            "King, Jr., Martin Luther",
        ] {
            assert_eq!(
                name_of(stored),
                suffixed("King", "Martin Luther"),
                "{stored}"
            );
        }
        assert_eq!(name_of("村上 春樹"), person("村上", "春樹"));
        assert_eq!(
            name_of("Le Guin, Ursula K."),
            person("Le Guin", "Ursula K.")
        );
        assert_eq!(name_of("Smith,"), Name::Literal("Smith".into()));
        assert_eq!(name_of(", John"), Name::Literal("John".into()));
        assert_eq!(name_of("\u{7}, George"), Name::Literal("George".into()));
        // Numerical Recipes: an organisation's word as a surname.
        for stored in ["William H. Press", "Press, William H."] {
            assert_eq!(name_of(stored), person("Press", "William H."), "{stored}");
        }
        assert_eq!(name_of("W. H. Press"), person("Press", "W. H."));
        assert_eq!(name_of("Council, Ann"), person("Council", "Ann"));
        assert_eq!(name_of("Co, Zaldy"), person("Co", "Zaldy"));
        assert_eq!(name_of("Co, Ramon S."), person("Co", "Ramon S."));
        assert_eq!(
            name_of("William H. Press Jr."),
            suffixed("Press", "William H.")
        );
        assert_eq!(
            name_of("Smith, John, PhD"),
            Name::Person {
                family: "Smith".into(),
                given: "John".into(),
                suffix: Some("PhD".into()),
            }
        );
        assert_eq!(
            name_of("Teukolsky, Saul A."),
            person("Teukolsky", "Saul A.")
        );
        for whole in [
            "Voltaire",
            "村上春樹",
            "The Middlemarch Society",
            "ATLAS Collaboration",
            "Marks and Spencer",
            "Procter AND Gamble",
            "Cambridge University Press",
            "University of Chicago",
            "University College London",
            "W. K. Kellogg Foundation",
            "Andrew W. Mellon Foundation",
            "Alfred P. Sloan Foundation",
            "H. M. Stationery Office",
            "U. S. Government Printing Office",
            "Working Group II",
            "University of California, Berkeley",
            "World Health Organization, Regional Office for Europe",
            "Press, Cambridge University",
            "CMS Collaboration, The",
            "Wolfram Research, Inc.",
            "Apple, Inc.",
            "O'Reilly Media, Inc.",
            "SPSS, Inc.",
            "Hodder & Stoughton, Ltd.",
            "Acme Widgets, LLC",
            "Harper & Brothers, Co.",
            "Dun & Bradstreet, Corp",
            "Rolls-Royce Holdings, PLC",
            "Springer-Verlag, GmbH",
        ] {
            assert_eq!(name_of(whole), Name::Literal(whole.into()), "{whole}");
        }
    }

    /// Every name as BibTeX reads it: as many names as were given, each with at most two commas
    /// at its own level, every brace balanced.
    #[test]
    fn names_are_written_as_bibtex_splits_them() {
        let names = [
            name_of("Smith, John, Jr."),
            name_of("George Eliot"),
            Name::Person {
                family: "Smith and Wesson".into(),
                given: "Horace".into(),
                suffix: None,
            },
            Name::Person {
                family: "Garth, Caleb".into(),
                given: "Mary".into(),
                suffix: None,
            },
            name_of("Marks and Spencer"),
            name_of("{Brace} Smith"),
        ];
        assert_eq!(
            bib_names(&names),
            "Smith, Jr., John and Eliot, George and {Smith and Wesson}, Horace and \
             {Garth, Caleb}, Mary and {Marks and Spencer} and \
             Smith, \\textbraceleft{}Brace\\textbraceright{}"
        );
    }

    fn field(name: &str, value: &str) -> ItemField {
        ItemField {
            field: name.into(),
            value: value.into(),
            source: "crossref".into(),
            fetched_at: 0,
        }
    }

    fn identifier(scheme: &str, value: &str) -> ItemIdentifier {
        ItemIdentifier {
            scheme: scheme.into(),
            value: value.into(),
            source: "crossref".into(),
            created_at: 0,
        }
    }

    fn paper() -> CiteItem {
        CiteItem {
            book: Book {
                id: Some(1),
                title: Some("Provincial Life & the \"Web\": 100% of {it}".into()),
                authors: vec!["Dorothea Brooke".into(), "The Middlemarch Society".into()],
                publish_year: Some(1871),
                kind: Some("paper".into()),
                language: Some("en".into()),
                ..Default::default()
            },
            fields: vec![
                field("container-title", "Journal of Provincial Studies"),
                field("volume", "12"),
                field("issue", "3"),
                field("page", "45\u{2013}67"),
                field("type", "article-journal"),
            ],
            identifiers: vec![identifier("doi", "10.5555/middle_march.1")],
            whole: None,
        }
    }

    fn keys_for(items: &[CiteItem]) -> HashMap<i64, CiteKey> {
        let seeds: Vec<KeySeed> = items
            .iter()
            .map(|i| KeySeed {
                book_id: i.book.id.unwrap(),
                stored: i
                    .fields
                    .iter()
                    .find(|f| f.field == "citation-key")
                    .map(|f| f.value.clone()),
                authors: i.book.authors.clone(),
                year: i.book.publish_year,
                title: i.book.title.clone(),
                created_at: i.book.id.unwrap(),
                removed: false,
                gid: None,
            })
            .collect();
        assign_keys(&seeds, None)
    }

    #[test]
    fn a_paper_is_written_as_biblatex_with_tex_kept_from_acting() {
        let items = [paper()];
        let bib = bibliography(&items, &keys_for(&items), BibliographyFormat::BibLatex);
        assert_eq!(
            bib.text,
            "@article{brooke1871provincial,\n  \
             author = {Brooke, Dorothea and {The Middlemarch Society}},\n  \
             title = {Provincial Life \\& the \"Web\": 100\\% of \\textbraceleft{}it\\textbraceright{}},\n  \
             year = {1871},\n  \
             journal = {Journal of Provincial Studies},\n  \
             volume = {12},\n  \
             number = {3},\n  \
             pages = {45--67},\n  \
             doi = {10.5555/middle_march.1},\n\
             }\n"
        );
        assert_eq!(bib.keys.len(), 1);
        assert!(bib.keys[0].generated);
    }

    /// An item is cited as the kind it shows: the reader's over the providers', and by its other
    /// details where the reader cleared it.
    #[test]
    fn an_item_is_cited_as_the_kind_it_shows() {
        let item = |reader: Option<&str>| CiteItem {
            book: Book {
                title: Some("Middlemarch".into()),
                kind: Some("book".into()),
                reader_kind: reader.map(Into::into),
                ..Default::default()
            },
            fields: Vec::new(),
            identifiers: Vec::new(),
            whole: None,
        };
        assert_eq!(entry(&item(None)).csl_type, "book");
        assert_eq!(entry(&item(Some("paper"))).csl_type, "article-journal");
        assert_eq!(entry(&item(Some(""))).csl_type, "document");
    }

    #[test]
    fn a_paper_is_written_as_csl_json() {
        let items = [paper()];
        let bib = bibliography(&items, &keys_for(&items), BibliographyFormat::CslJson);
        let parsed: Value = serde_json::from_str(&bib.text).unwrap();
        assert_eq!(
            parsed,
            json!([{
                "id": "brooke1871provincial",
                "citation-key": "brooke1871provincial",
                "type": "article-journal",
                "title": "Provincial Life & the \"Web\": 100% of {it}",
                "author": [
                    {"family": "Brooke", "given": "Dorothea"},
                    {"literal": "The Middlemarch Society"}
                ],
                "issued": {"date-parts": [[1871]]},
                "container-title": "Journal of Provincial Studies",
                "volume": "12",
                "issue": "3",
                "page": "45\u{2013}67",
                "language": "en",
                "DOI": "10.5555/middle_march.1"
            }])
        );
        assert!(bib.text.ends_with("]\n"));
    }

    #[test]
    fn a_chapter_takes_from_its_whole_what_it_does_not_say_itself() {
        let chapter = CiteItem {
            book: Book {
                id: Some(2),
                title: Some("George Eliot and Science".into()),
                authors: vec!["Diana Postlethwaite".into()],
                kind: Some("chapter".into()),
                ..Default::default()
            },
            fields: vec![field("citation-key", "postlethwaite2001")],
            identifiers: Vec::new(),
            whole: Some(CiteWhole {
                book: Book {
                    id: Some(1),
                    title: Some("The Cambridge Companion to George Eliot".into()),
                    publisher: Some("Cambridge University Press".into()),
                    publish_year: Some(2001),
                    isbn_13: Some("9780521662673".into()),
                    ..Default::default()
                },
                fields: vec![field("editor", r#"[{"family":"Levine","given":"George"}]"#)],
                locator: Some("98-118".into()),
            }),
        };
        let items = [chapter];
        let keys = keys_for(&items);
        let bib = bibliography(&items, &keys, BibliographyFormat::BibLatex);
        assert_eq!(
            bib.text,
            "@incollection{postlethwaite2001,\n  \
             author = {Postlethwaite, Diana},\n  \
             editor = {Levine, George},\n  \
             title = {George Eliot and Science},\n  \
             year = {2001},\n  \
             booktitle = {The Cambridge Companion to George Eliot},\n  \
             pages = {98--118},\n  \
             publisher = {Cambridge University Press},\n  \
             isbn = {9780521662673},\n\
             }\n"
        );
        assert!(!bib.keys[0].generated);
        let csl = bibliography(&items, &keys, BibliographyFormat::CslJson);
        let parsed: Value = serde_json::from_str(&csl.text).unwrap();
        assert_eq!(parsed[0]["type"], "chapter");
        assert_eq!(parsed[0]["page"], "98-118");
        assert_eq!(parsed[0]["editor"][0]["family"], "Levine");
    }

    #[test]
    fn a_preprint_names_its_arxiv_id_and_a_reissue_its_first_year() {
        let preprint = CiteItem {
            book: Book {
                id: Some(1),
                title: Some("Attention to Provincial Life".into()),
                authors: vec!["Tertius Lydgate".into()],
                publish_year: Some(2017),
                kind: Some("paper".into()),
                ..Default::default()
            },
            fields: vec![field("type", "article")],
            identifiers: vec![identifier("arxiv", "1706.03762")],
            whole: None,
        };
        let novel = CiteItem {
            book: Book {
                id: Some(2),
                title: Some("Middlemarch".into()),
                authors: vec!["George Eliot".into()],
                translators: vec!["Mary Garth".into()],
                publisher: Some("Penguin".into()),
                publish_year: Some(1994),
                first_published: Some(1871),
                isbn_13: Some("9780140433883".into()),
                ..Default::default()
            },
            fields: vec![field("edition", "2")],
            identifiers: Vec::new(),
            whole: None,
        };
        let items = [preprint, novel];
        let bib = bibliography(&items, &keys_for(&items), BibliographyFormat::BibLatex);
        assert_eq!(
            bib.text,
            "@book{eliot1994middlemarch,\n  \
             author = {Eliot, George},\n  \
             translator = {Garth, Mary},\n  \
             title = {Middlemarch},\n  \
             year = {1994},\n  \
             origyear = {1871},\n  \
             publisher = {Penguin},\n  \
             edition = {2},\n  \
             isbn = {9780140433883},\n\
             }\n\
             \n\
             @misc{lydgate2017attention,\n  \
             author = {Lydgate, Tertius},\n  \
             title = {Attention to Provincial Life},\n  \
             year = {2017},\n  \
             eprint = {1706.03762},\n  \
             eprinttype = {arxiv},\n  \
             url = {https://arxiv.org/abs/1706.03762},\n\
             }\n"
        );
        let csl = bibliography(&items, &keys_for(&items), BibliographyFormat::CslJson);
        let parsed: Value = serde_json::from_str(&csl.text).unwrap();
        assert_eq!(parsed[0]["original-date"]["date-parts"][0][0], 1871);
        assert_eq!(parsed[1]["URL"], "https://arxiv.org/abs/1706.03762");
        assert_eq!(parsed[1]["type"], "article");
    }

    fn passage(id: i64, text: &str, label: Option<&str>, said: Option<&str>) -> Highlight {
        Highlight {
            id,
            book_id: 1,
            text: text.into(),
            chapter: None,
            page: Some(id),
            origin_note: None,
            annotation: said.map(Into::into),
            ko_datetime: None,
            reading_id: None,
            source: "preview".into(),
            origin: crate::highlight_origin::HighlightOrigin::Preview,
            copy_id: None,
            origin_id: None,
            pos_kind: None,
            text_unavailable: false,
            created_at: 0,
            page_label: label.map(Into::into),
            mark: None,
        }
    }

    fn held(book_id: i64, key: &str) -> CiteKey {
        CiteKey {
            book_id,
            key: key.into(),
            generated: false,
            clashed: false,
        }
    }

    #[test]
    fn quotes_and_a_bibliography_carry_no_control_from_what_they_cite() {
        let odd = "Middle\u{1b}[31mmarch\u{7}\r \u{202e}a Study";
        let book = Book {
            id: Some(1),
            title: Some(odd.into()),
            authors: vec![format!("George {odd}")],
            ..Default::default()
        };
        let mut from_app = passage(1, odd, Some("3"), None);
        from_app.origin_note = Some(odd.into());
        let own = passage(2, "had that kind of beauty", Some("3"), Some(odd));
        let q = quotes(&book, &held(1, "eliot1871"), &[], &[from_app, own]);
        assert!(
            !q.markdown
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t')),
            "{:?}",
            q.markdown
        );
        assert!(q.markdown.contains("Middle\\[31mmarch \u{202e}a Study"));

        let item = CiteItem {
            book,
            fields: Vec::new(),
            identifiers: Vec::new(),
            whole: None,
        };
        let keys = HashMap::from([(1, held(1, "eliot1871"))]);
        for format in [BibliographyFormat::BibLatex, BibliographyFormat::CslJson] {
            let text = bibliography(std::slice::from_ref(&item), &keys, format).text;
            assert!(
                !text.chars().any(|c| c.is_control() && c != '\n'),
                "{text:?}"
            );
            assert!(text.contains('\u{202e}'), "{text}");
        }
    }

    /// Whether `line` would begin a block of Pandoc's Markdown other than a paragraph.
    fn begins_a_block(line: &str) -> bool {
        let text = line.trim_start_matches(' ');
        if line.starts_with('\t') || line.len() - text.len() >= 4 {
            return true;
        }
        if text.starts_with(['#', '>', '-', '+', '*', ':', '|', '=', '~', '`', '<']) {
            return true;
        }
        let marked = |rest: &str| {
            list_marker(rest).is_some_and(|n| matches!(rest[n..].chars().next(), Some('.' | ')')))
        };
        marked(text)
            || text
                .strip_prefix('(')
                .is_some_and(|rest| list_marker(rest).is_some_and(|n| rest[n..].starts_with(')')))
    }

    /// Whatever a passage, an app's note, a title or an author holds, no line of the quotes
    /// begins a block but the title's heading, the passage's own `> ` and the note's own line
    /// block: controls are taken out before escaping, and a title or an author is one line.
    #[test]
    fn no_text_cited_begins_a_block_of_its_own() {
        let probes = [
            "\u{7}# A heading",
            "\u{7}1. one",
            "\u{7}> quoted",
            "\u{7}:::",
            "\u{7}---",
            "\u{7}| a | b |",
            "\u{7}+ item",
            "\u{7}(iv) item",
            "\u{7}---\n\u{7}title: an injected title\n\u{7}---",
            "  - x",
            "   1. x",
            "  > x",
            "    code",
            "\tcode",
            "\u{1b}[31m- x\r\n\u{7}   2) y",
            "Middlemarch\n# A heading\r\n- a list",
        ];
        for probe in probes {
            let book = Book {
                id: Some(1),
                title: Some(probe.into()),
                authors: vec![probe.into(), format!("George Eliot\n{probe}")],
                publish_year: Some(1871),
                ..Default::default()
            };
            let mut from_app = passage(1, probe, Some("3"), None);
            from_app.origin_note = Some(probe.into());
            let q = quotes(&book, &held(1, "eliot1871"), &[], &[from_app]);
            let mut lines = q.markdown.lines();
            let heading = lines.next().unwrap_or_default();
            let title = heading.strip_prefix("# ").unwrap_or("# missing");
            assert!(!begins_a_block(title), "{probe:?}: {heading:?}");
            let mut noted = 0;
            for line in lines {
                // The app's note, as a line block: what follows `| ` is text.
                if line == "|" || line.starts_with("| ") {
                    noted += 1;
                    continue;
                }
                let text = match line.strip_prefix('>') {
                    Some(quoted) => quoted.strip_prefix(' ').unwrap_or(quoted),
                    None => line,
                };
                assert!(!begins_a_block(text), "{probe:?}: {line:?}\n{}", q.markdown);
            }
            assert_eq!(q.markdown.lines().filter(|l| l.starts_with('#')).count(), 1);
            assert_eq!(
                noted,
                cleaned(probe).trim().lines().count(),
                "{}",
                q.markdown
            );
        }

        // Nothing left once the controls are out, or nothing that shows, is no passage.
        let book = Book {
            id: Some(1),
            title: Some("\u{feff}\u{200b}\u{2800}".into()),
            authors: vec!["\u{2060}".into()],
            ..Default::default()
        };
        let mut bell = passage(1, "\u{7}", Some("3"), None);
        bell.origin_note = Some("\u{7}\r\n\u{7}".into());
        let mut unseen = passage(2, "\u{feff}\u{200b}\u{2060} \u{ad}", Some("3"), None);
        unseen.origin_note = Some("\u{200b}\n\u{feff}".into());
        let blank = passage(3, "\u{2800} \u{2800}", Some("3"), None);
        let q = quotes(&book, &held(1, "eliot1871"), &[], &[bell, unseen, blank]);
        assert_eq!(q.without_words, [1, 2, 3]);
        assert_eq!(q.markdown, "# (untitled)\n\n[@eliot1871]\n");
    }

    /// A form feed, a vertical tab, a lone carriage return or a next-line parts words; a carriage
    /// return before a line break is the line break. An app's note keeps its lines, their indent
    /// and its blank lines between, as a line block. A closing run of `#` in a title is kept.
    #[test]
    fn what_parts_words_or_lines_is_kept_as_it_reads() {
        let book = Book {
            id: Some(1),
            title: Some("C #".into()),
            ..Default::default()
        };
        let mut from_app = passage(
            1,
            "Miss\u{c}Brooke\u{b}had\rthat\u{85}kind\r\nof beauty",
            Some("3"),
            None,
        );
        from_app.origin_note = Some("\n  \nfirst *one*\n  indented\n\n\tlast\r\n  \n".into());
        let q = quotes(&book, &held(1, "eliot1871"), &[], &[from_app]);
        assert_eq!(
            q.markdown,
            "# C \\#\n\
             \n\
             [@eliot1871]\n\
             \n\
             > Miss Brooke had that kind\n\
             > of beauty\n\
             \n\
             [@eliot1871, p. 3]\n\
             \n\
             | first \\*one\\*\n\
             |   indented\n\
             |\n\
             | \tlast\n"
        );
    }

    /// The text Pandoc reads from an ATX heading line: what follows `# `, up to the first place
    /// outside an escape from which only a run of `#`, spaces and one group in braces are left
    /// (its closing sequence, braces taken for attributes whatever they hold), escapes undone.
    fn read_heading(line: &str) -> String {
        let chars: Vec<char> = line.strip_prefix("# ").unwrap().chars().collect();
        let closes = |rest: &[char]| {
            let mut rest = rest;
            while let [before @ .., ' '] = rest {
                rest = before;
            }
            let hashes = rest.iter().take_while(|c| **c == '#').count();
            let rest = &rest[hashes..];
            let spaces = rest.iter().take_while(|c| **c == ' ').count();
            let rest = &rest[spaces..];
            rest.is_empty()
                || (rest.first() == Some(&'{')
                    && rest.last() == Some(&'}')
                    && !rest[1..].contains(&'{'))
        };
        let mut end = chars.len();
        let mut escaped = false;
        for i in 0..=chars.len() {
            if !escaped && closes(&chars[i..]) {
                end = i;
                break;
            }
            escaped = !escaped && chars.get(i) == Some(&'\\');
        }
        let mut out = String::new();
        let mut text = chars[..end].iter().peekable();
        while let Some(&c) = text.next() {
            if c == '\\'
                && let Some(&&next) = text.peek()
                && next.is_ascii_punctuation()
            {
                out.push(next);
                text.next();
                continue;
            }
            out.push(c);
        }
        out.trim().to_string()
    }

    /// A title is read back whole from its heading: Pandoc ends a heading at a run of `#`, with
    /// or without a space before it, and at attributes in braces, so those are escaped.
    #[test]
    fn a_title_is_read_back_whole_from_its_heading() {
        assert_eq!(read_heading("# Head First C#"), "Head First C");
        assert_eq!(read_heading("# Notes {#id}"), "Notes");
        assert_eq!(read_heading("# Notes{.c}"), "Notes");
        assert_eq!(read_heading("# C# {.x}"), "C");
        assert_eq!(read_heading("# a \\# b \\{-}"), "a # b {-}");
        for title in [
            "Middlemarch",
            "C#",
            "Head First C#",
            "Programming F#",
            "C #",
            "###",
            "# C",
            "a \\#",
            "C# {.x}",
            "Notes {#id}",
            "Notes {.c}",
            "Notes {-}",
            "Notes {k=v}",
            "Notes{#id}",
            "Notes {}",
            "Notes {k=\"{\"}",
            "Title {#id} #",
            "Set {x} theory",
        ] {
            let line = format!("# {}", heading(title));
            assert_eq!(read_heading(&line), title, "{line}");
        }
        let book = Book {
            id: Some(1),
            title: Some("Head First C#".into()),
            ..Default::default()
        };
        let q = quotes(&book, &held(1, "eliot1871"), &[], &[]);
        assert!(
            q.markdown.starts_with("# Head First C\\#\n"),
            "{}",
            q.markdown
        );
    }

    /// Twenty thousand items wanting one key are numbered at once: each starts above the last
    /// number given, not at 1 (items with no author, year or Latin title all want `item`).
    #[test]
    fn many_items_wanting_one_key_are_numbered_at_once() {
        const MANY: i64 = 20_000;
        let seeds: Vec<KeySeed> = (1..=MANY).map(|id| seed(id, None, "", 0, "")).collect();
        let started = std::time::Instant::now();
        let keys = assign_keys(&seeds, None);
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
        let given: HashSet<&str> = keys.values().map(|k| k.key.as_str()).collect();
        assert_eq!(given.len(), keys.len());
        assert_eq!(keys.len(), seeds.len());
        assert_eq!(key_of(&keys, 1), "item");
        assert_eq!(key_of(&keys, MANY), format!("item-{MANY}"));
    }

    /// Two held keys alike in their first 126 bytes are cut to one before `-2`; the second is
    /// numbered past it, in an export of its group alone too.
    #[test]
    fn keys_cut_alike_before_their_number_are_still_two() {
        let stem = "a".repeat(crate::citekey::MAX_LEN - 2);
        let (one, two) = (format!("{stem}bc"), format!("{stem}de"));
        let seeds = [
            seed(1, Some(&one), "Eliot", 1871, "Middlemarch"),
            seed(2, Some(&one), "Eliot", 1872, "Middlemarch"),
            seed(3, Some(&two), "Eliot", 1873, "Middlemarch"),
            seed(4, Some(&two), "Eliot", 1874, "Middlemarch"),
        ];
        let keys = assign_keys(&seeds, None);
        let mut given: Vec<String> = keys.values().map(|k| k.key.to_lowercase()).collect();
        given.sort();
        given.dedup();
        assert_eq!(given.len(), 4, "{given:?}");
        for key in keys.values() {
            assert_eq!(
                crate::citekey::normalise(&key.key).as_deref(),
                Some(key.key.as_str())
            );
        }
        assert_eq!(keys[&2].key, format!("{stem}-2"));
        assert_eq!(keys[&4].key, format!("{stem}-3"));
        let alone = assign_keys(&seeds, Some(&[4]));
        assert_eq!(alone.len(), 2);
        assert_eq!(alone[&4].key, format!("{stem}-3"));
    }

    /// A key Pandoc would read only in part is written in braces; a year alone at the start of a
    /// line is no list's number; an app's note is plain text, the reader's own is Markdown.
    #[test]
    fn keys_years_and_notes_are_written_as_pandoc_reads_them() {
        assert_eq!(cite("eliot1871"), "@eliot1871");
        assert_eq!(
            cite("DBLP:journals/corr/abs-1706-03762"),
            "@DBLP:journals/corr/abs-1706-03762"
        );
        assert_eq!(cite("müller2020"), "@müller2020");
        assert_eq!(cite("eliot..1871"), "@{eliot..1871}");
        assert_eq!(cite("eliot:/1871"), "@{eliot:/1871}");

        let book = Book {
            id: Some(1),
            title: Some("Middlemarch".into()),
            publish_year: Some(1871),
            ..Default::default()
        };
        let mut from_app = passage(1, "Miss Brooke", Some("3"), None);
        from_app.origin_note = Some("*not* emphasis [@nobody]".into());
        let own = passage(2, "had that kind of beauty", Some("3"), Some("*mine*"));
        let q = quotes(&book, &held(1, "eliot..1871"), &[], &[from_app, own]);
        assert_eq!(
            q.markdown,
            "# Middlemarch\n\
             \n\
             \\(1871) [@{eliot..1871}]\n\
             \n\
             > Miss Brooke\n\
             \n\
             [@{eliot..1871}, p. 3]\n\
             \n\
             | \\*not\\* emphasis \\[\\@nobody\\]\n\
             \n\
             > had that kind of beauty\n\
             \n\
             [@{eliot..1871}, p. 3]\n\
             \n\
             *mine*\n"
        );
    }

    #[test]
    fn passages_are_quoted_exactly_and_cited_by_the_printed_page() {
        let book = Book {
            id: Some(1),
            title: Some("Middlemarch".into()),
            authors: vec!["George Eliot".into()],
            publish_year: Some(1871),
            ..Default::default()
        };
        let mut unread = passage(4, "", Some("201"), None);
        unread.text_unavailable = true;
        let q = quotes(
            &book,
            &held(1, "eliot1871"),
            &[],
            &[
                passage(
                    1,
                    "If we had a keen vision and feeling of all ordinary human life,\n\
                     it would be like hearing the grass grow",
                    Some("194"),
                    Some("The *roar* passage."),
                ),
                passage(
                    2,
                    "# not a heading, 2 * 3 = 6 [sic] @home",
                    Some("xiv"),
                    None,
                ),
                passage(
                    3,
                    "1. not a list\na) nor this\nIV. nor this\n(c) nor this\nMr. Brooke & co",
                    Some("12, 14"),
                    None,
                ),
                unread,
                passage(5, "", Some("300-301"), Some("Come back to this.")),
                passage(6, "no page known", None, None),
            ],
        );
        assert_eq!(
            q.markdown,
            "# Middlemarch\n\
             \n\
             George Eliot (1871) [@eliot1871]\n\
             \n\
             > If we had a keen vision and feeling of all ordinary human life,\n\
             > it would be like hearing the grass grow\n\
             \n\
             [@eliot1871, p. 194]\n\
             \n\
             The *roar* passage.\n\
             \n\
             > \\# not a heading, 2 \\* 3 = 6 \\[sic\\] \\@home\n\
             \n\
             [@eliot1871, p. xiv]\n\
             \n\
             > 1\\. not a list\n\
             > a\\) nor this\n\
             > IV\\. nor this\n\
             > \\(c) nor this\n\
             > Mr. Brooke \\& co\n\
             \n\
             [@eliot1871]\n\
             \n\
             [@eliot1871, pp. 300-301]\n\
             \n\
             Come back to this.\n\
             \n\
             > no page known\n\
             \n\
             [@eliot1871]\n"
        );
        assert_eq!(q.without_words, [4]);
        assert_eq!(q.cited, [held(1, "eliot1871")]);
    }

    #[test]
    fn a_passage_on_a_page_one_part_spans_is_cited_as_that_part() {
        let volume = Book {
            id: Some(1),
            title: Some("The Cambridge Companion to George Eliot".into()),
            ..Default::default()
        };
        let part = |id: i64, key: &str, locator: Option<&str>| CitePart {
            key: held(id, key),
            locator: locator.map(Into::into),
        };
        let q = quotes(
            &volume,
            &held(1, "levine2001"),
            &[
                part(2, "science", Some("98-118")),
                part(3, "politics", Some("118\u{2013}140")),
                part(4, "chronology", Some("xi-xiv")),
                part(5, "unplaced", None),
            ],
            &[
                passage(1, "in the chapter on science", Some("100"), None),
                passage(2, "on a page two chapters share", Some("118"), None),
                passage(3, "in the front matter", Some("xii"), None),
                passage(4, "past every chapter", Some("300"), None),
            ],
        );
        // The first is the heading's citation of the whole.
        let citations: Vec<&str> = q
            .markdown
            .lines()
            .filter(|l| l.starts_with("[@"))
            .skip(1)
            .collect();
        assert_eq!(
            citations,
            [
                "[@science, p. 100]",
                "[@levine2001, p. 118]",
                "[@levine2001, p. xii]",
                "[@levine2001, p. 300]",
            ]
        );
        assert_eq!(q.cited, [held(1, "levine2001"), held(2, "science")]);
    }

    #[test]
    fn locators_are_written_only_for_labels_a_citation_can_carry() {
        for (label, want) in [
            ("194", Some("p. 194")),
            ("xiv", Some("p. xiv")),
            ("S12", Some("p. S12")),
            ("300-301", Some("pp. 300-301")),
            ("300\u{2013}301", Some("pp. 300-301")),
            ("A-3", None),
            ("12, 14", None),
            ("p]", None),
            ("", None),
        ] {
            assert_eq!(locator(label).as_deref(), want, "{label:?}");
        }
    }

    #[test]
    fn an_isbn_is_the_first_that_checks_out_and_csl_json_carries_no_controls() {
        let isbn = |text| crate::book::normalize_isbn(text);
        assert_eq!(
            first_isbn("978-0-14-143954-9 0141439548"),
            isbn("978-0-14-143954-9")
        );
        assert_eq!(first_isbn("0141439548; 9780141439549"), isbn("0141439548"));
        assert_eq!(first_isbn("ISBN pending, &_#%\\"), None);
        assert_eq!(
            plain("Middle\u{0}march\u{7}\n  a Study"),
            "Middlemarch a Study"
        );
        assert_eq!(
            csl_name(&name_of("Eliot\u{7}, George")),
            json!({ "family": "Eliot", "given": "George" })
        );
        let names = csl_names(r#"[{"family": "\u0007", "given": "George"}]"#);
        assert_eq!(names, [Name::Literal("George".into())]);
        assert_eq!(bib_names(&names), "{George}");
    }
}
