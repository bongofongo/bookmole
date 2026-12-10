//! Working out what an item is from what its file says, without being told.
//!
//! A file names identifiers (a DOI, an arXiv id, an ISBN) and titles. Each identifier is asked of
//! its owner (Crossref, arXiv, the book providers), and a record is taken as the item's only when
//! its title is one the file states. A record that fails that check is offered as a suggestion,
//! and its identifiers wait with it: a paper's pages name the DOIs of the works it cites, and an
//! identifier taken for the item would make it one with any other item holding it. Adding a file
//! never waits on, or fails because of, a provider.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::book::{Book, normalize_isbn};
use crate::copies::{LearnedFrom, NewCopy, Tenure};
use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::error::{EngineError, Result};
use crate::identifiers;
use crate::providers::{ItemRecord, ProviderId};
use crate::search::{self, FieldClaim};
use crate::storage::item_records::RecordWrite;
use crate::storage::{ItemCandidate, ItemSuggestion, Source};
use crate::{Engine, matching};

/// Most identifiers of one file asked about.
const MOST_ASKED: usize = 4;
/// Most items one [`Engine::identify_pending`] asks about.
const MOST_PENDING_PER_CALL: usize = 16;
/// Most items one [`Engine::identify_pending`] gives the kind `book` for their EPUB.
const MOST_KINDS_PER_CALL: usize = 256;
/// How far before a DOI, in bytes, the word that labels it may stand on its line.
const DOI_LABEL_REACH: usize = 48;
/// Longest run read as one identifier in text.
const MAX_TOKEN: usize = 300;

/// Where in a file an identifier was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FoundIn {
    /// A PDF's XMP metadata packet.
    Xmp,
    /// A PDF's document information dictionary.
    Info,
    /// The stamp arXiv prints in the margin of an e-print's first page.
    ArxivStamp,
    /// A labelled DOI on a PDF's first page, the only one there.
    FirstPage,
    /// A labelled ISBN on the first pages of a PDF long enough to be a book.
    CopyrightPage,
    /// An EPUB package's `dc:identifier`.
    Epub,
}

impl FoundIn {
    pub fn as_str(self) -> &'static str {
        match self {
            FoundIn::Xmp => "xmp",
            FoundIn::Info => "info",
            FoundIn::ArxivStamp => "arxiv-stamp",
            FoundIn::FirstPage => "first-page",
            FoundIn::CopyrightPage => "copyright-page",
            FoundIn::Epub => "epub",
        }
    }

    pub fn parse(word: &str) -> Option<FoundIn> {
        [
            FoundIn::Xmp,
            FoundIn::Info,
            FoundIn::ArxivStamp,
            FoundIn::FirstPage,
            FoundIn::CopyrightPage,
            FoundIn::Epub,
        ]
        .into_iter()
        .find(|f| f.as_str() == word)
    }

    /// Whether the file states it as its own identifier, in its metadata or arXiv's stamp,
    /// rather than it being read out of its text.
    pub fn is_declared(self) -> bool {
        matches!(
            self,
            FoundIn::Xmp | FoundIn::Info | FoundIn::ArxivStamp | FoundIn::Epub
        )
    }
}

/// The schemes of identifiers that each name one work: two items holding different ones of a
/// scheme, and none in common, are two works whatever their titles.
const WORK_SCHEMES: &[&str] = &["doi", "arxiv"];

/// The identifiers of [`WORK_SCHEMES`] among `ids`, each with those it implies (an arXiv DOI its
/// arXiv id).
pub(crate) fn work_identifiers<'a>(
    ids: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for (scheme, value) in ids {
        if WORK_SCHEMES.contains(&scheme) {
            out.insert((scheme.to_string(), value.to_string()));
            out.extend(
                identifiers::implied(scheme, value)
                    .into_iter()
                    .map(|(s, v)| (s.to_string(), v)),
            );
        }
    }
    out
}

/// Whether two items are two works by their [`work_identifiers`]: they hold none in common, and
/// of some scheme each holds one.
pub(crate) fn works_differ(a: &BTreeSet<(String, String)>, b: &BTreeSet<(String, String)>) -> bool {
    let holds =
        |ids: &BTreeSet<(String, String)>, scheme: &str| ids.iter().any(|(s, _)| s == scheme);
    a.is_disjoint(b) && WORK_SCHEMES.iter().any(|s| holds(a, s) && holds(b, s))
}

/// An identifier a file names, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundIdentifier {
    /// `doi`, `arxiv` or `isbn`.
    pub scheme: &'static str,
    /// Normalised by its scheme.
    pub value: String,
    pub found_in: FoundIn,
}

/// The values in order of first appearance, each once.
pub(crate) fn distinct(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// An identifier written in a metadata field: a DOI in any form `identifiers` reads, or an
/// arXiv id that says it is one. A bare number is not taken for an arXiv id.
pub(crate) fn labelled(value: &str) -> Option<(&'static str, String)> {
    let value = value.trim();
    let value = strip_ci(value, "urn:").unwrap_or(value);
    if let Some(doi) = identifiers::normalise_doi(value) {
        return Some(("doi", doi));
    }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("arxiv:") || lower.contains("arxiv.org/abs/") {
        return identifiers::normalise_arxiv(value).map(|a| ("arxiv", a));
    }
    None
}

fn strip_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// The run of non-space text starting at byte `at`, at most [`MAX_TOKEN`] bytes.
fn token_at(text: &str, at: usize) -> &str {
    let rest = &text[at..];
    let end = rest
        .char_indices()
        .find(|(i, c)| c.is_whitespace() || *i >= MAX_TOKEN)
        .map_or(rest.len(), |(i, _)| i);
    &rest[..end]
}

/// DOIs in a line of text that a label names as one (`doi:`, `DOI`, `https://doi.org/`, `Digital
/// Object Identifier`) within a few words before it. A bare DOI in running text is passed over.
pub(crate) fn dois_labelled_in(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = lower.get(from..).and_then(|s| s.find("10.")) {
        let start = from + at;
        from = start + 3;
        let before = lower[..start].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '.') {
            continue;
        }
        let mut reach = start.saturating_sub(DOI_LABEL_REACH);
        while !lower.is_char_boundary(reach) {
            reach -= 1;
        }
        let window = &lower[reach..start];
        if !(window.contains("doi") || window.contains("digital object identifier")) {
            continue;
        }
        if let Some(doi) = identifiers::normalise_doi(token_at(text, start)) {
            out.push(doi);
        }
    }
    out
}

/// arXiv ids a line of text names with `arXiv:`, as a citation or a subject line would.
pub(crate) fn arxiv_labelled_in(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = lower.get(from..).and_then(|s| s.find("arxiv:")) {
        let start = from + at + "arxiv:".len();
        from = start;
        let token = token_at(text, start).trim_end_matches([',', ';', '.', ')']);
        if let Some(id) = identifiers::normalise_arxiv(token) {
            out.push(id);
        }
    }
    out
}

/// The id in arXiv's own stamp on an e-print's first page: `arXiv:2401.00001v2 [cs.CL] 1 Jan
/// 2024`, or `arXiv:hep-th/9901001v1 6 Jan 1999`. A citation of another e-print is not written
/// with a version and a bracketed category, so it is passed over.
pub(crate) fn arxiv_stamps_in(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = lower.get(from..).and_then(|s| s.find("arxiv:")) {
        let start = from + at + "arxiv:".len();
        from = start;
        let token = token_at(text, start);
        let versioned = token.rfind(['v', 'V']).is_some_and(|v| {
            v > 0 && token[v + 1..].chars().all(|c| c.is_ascii_digit()) && v + 1 < token.len()
        });
        let after = text[start + token.len()..].trim_start();
        let old_style = token.contains('/');
        if versioned
            && (after.starts_with('[') || old_style)
            && let Some(id) = identifiers::normalise_arxiv(token)
        {
            out.push(id);
        }
    }
    out
}

/// ISBNs a line of text labels as such (`ISBN 978-…`, `ISBN-13: …`).
pub(crate) fn isbns_labelled_in(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = lower.get(from..).and_then(|s| s.find("isbn")) {
        let mut rest = &text[from + at + 4..];
        from += at + 4;
        for label in ["-13", "-10", "13", "10"] {
            if let Some(r) = rest.strip_prefix(label) {
                rest = r;
                break;
            }
        }
        let rest = rest.trim_start_matches([':', ' ', '\u{a0}']);
        let digits: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || matches!(c, 'X' | 'x' | '-' | ' ' | '\u{2010}'))
            .take(24)
            .filter(|c| !matches!(c, ' ' | '\u{2010}'))
            .collect();
        if let Some(isbn) = normalize_isbn(&digits) {
            out.push(isbn);
        }
    }
    out
}

/// A title before its subtitle's colon, where it has one.
fn main_title(title: &str) -> Option<String> {
    let (main, subtitle) = title.split_once(':')?;
    let main = search::normalize_keeping_marks(main);
    (!main.is_empty() && !search::normalize_keeping_marks(subtitle).is_empty()).then_some(main)
}

/// Words that make a title another work about the one it names (a reply to it, a correction of
/// it, a review of it), each with the one form its variants count as.
const ANSWERING_WORDS: &[(&str, &str)] = &[
    ("reply", "reply"),
    ("replies", "reply"),
    ("rejoinder", "rejoinder"),
    ("rejoinders", "rejoinder"),
    ("response", "response"),
    ("responses", "response"),
    ("comment", "comment"),
    ("comments", "comment"),
    ("commentary", "commentary"),
    ("commentaries", "commentary"),
    ("erratum", "erratum"),
    ("errata", "erratum"),
    ("corrigendum", "corrigendum"),
    ("corrigenda", "corrigendum"),
    ("correction", "correction"),
    ("corrections", "correction"),
    ("retraction", "retraction"),
    ("retractions", "retraction"),
    ("addendum", "addendum"),
    ("addenda", "addendum"),
    ("review", "review"),
    ("reviews", "review"),
];

/// The words of [`ANSWERING_WORDS`] a title carries, each in its one form.
fn answering_words(normalized: &str) -> std::collections::BTreeSet<&'static str> {
    normalized
        .split_whitespace()
        .filter_map(|w| {
            ANSWERING_WORDS
                .iter()
                .find(|(a, _)| *a == w)
                .map(|(_, one)| *one)
        })
        .collect()
}

/// Whether one title carries a word that makes it an answer to a work, a reply or an erratum,
/// that the other does not: then they are two works, however alike the rest.
pub(crate) fn answers_differ(a: &str, b: &str) -> bool {
    answering_words(&search::normalize(a)) != answering_words(&search::normalize(b))
}

/// Words that name one part, volume or edition of a work rather than what it is about.
const PART_WORDS: &[&str] = &[
    "part", "pt", "parts", "volume", "volumes", "vol", "vols", "book", "edition", "ed", "edn",
    "number", "no", "issue", "series", "chapter", "one", "two", "three", "four", "five", "six",
    "seven", "eight", "nine", "ten", "first", "second", "third", "fourth", "fifth", "sixth",
    "seventh", "eighth", "ninth", "tenth", "revised", "expanded",
];

/// Whether every word of `words` names a part, volume, edition or number.
fn only_part_words(words: &[&str]) -> bool {
    words
        .iter()
        .all(|w| PART_WORDS.contains(w) || number_of(w).is_some())
}

/// Most a roman numeral may count to and still be read as a part's number, so that ordinary
/// words spelt in its letters ("mix", "dim") are not.
const MOST_ROMAN: u32 = 100;

/// The number a word names: digits (with an ordinal's ending, "2nd"), a roman numeral written
/// as one is, or a number or ordinal word up to ten.
fn number_of(word: &str) -> Option<u32> {
    const WORDS: &[&[&str]] = &[
        &["one", "first"],
        &["two", "second"],
        &["three", "third"],
        &["four", "fourth"],
        &["five", "fifth"],
        &["six", "sixth"],
        &["seven", "seventh"],
        &["eight", "eighth"],
        &["nine", "ninth"],
        &["ten", "tenth"],
    ];
    if let Some(n) = WORDS.iter().position(|forms| forms.contains(&word)) {
        return u32::try_from(n + 1).ok();
    }
    let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let ending = &word[digits.len()..];
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        return ["", "st", "nd", "rd", "th"]
            .contains(&ending)
            .then(|| digits.parse().ok())
            .flatten();
    }
    roman(word).filter(|n| (1..=MOST_ROMAN).contains(n))
}

/// The value of a roman numeral written in its one canonical form.
fn roman(word: &str) -> Option<u32> {
    const DIGITS: &[(u32, &str)] = &[
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    if word.is_empty() || word.len() > 15 {
        return None;
    }
    let mut rest = word;
    let mut value = 0;
    for &(n, s) in DIGITS {
        let mut seen = 0;
        while let Some(after) = rest.strip_prefix(s) {
            rest = after;
            value += n;
            seen += 1;
            if seen > 3 {
                return None;
            }
        }
    }
    if !rest.is_empty() {
        return None;
    }
    let mut canonical = String::new();
    let mut left = value;
    for &(n, s) in DIGITS {
        while left >= n {
            canonical.push_str(s);
            left -= n;
        }
    }
    (canonical == word).then_some(value)
}

/// Words that say what kind of part a number names, each with the one form its variants count
/// as.
const MARKER_WORDS: &[(&str, &str)] = &[
    ("part", "part"),
    ("pt", "part"),
    ("volume", "volume"),
    ("vol", "volume"),
    ("book", "book"),
    ("edition", "edition"),
    ("ed", "edition"),
    ("edn", "edition"),
    ("number", "number"),
    ("no", "number"),
    ("issue", "number"),
    ("chapter", "chapter"),
];

/// The parts, volumes, editions and numbers a normalised title names, each as its kind and
/// number: "part ii" and "2nd edition" alike.
fn part_markers(normalized: &str) -> std::collections::BTreeSet<(&'static str, u32)> {
    let words: Vec<&str> = normalized.split_whitespace().collect();
    let kind = |w: &str| MARKER_WORDS.iter().find(|(m, _)| *m == w).map(|(_, k)| *k);
    let mut out = std::collections::BTreeSet::new();
    for (i, pair) in words.windows(2).enumerate() {
        if let (Some(k), Some(n)) = (kind(pair[0]), number_of(pair[1])) {
            out.insert((k, n));
        } else if let (Some(n), Some(k)) = (number_of(pair[0]), kind(pair[1])) {
            let after_marker = i > 0 && kind(words[i - 1]).is_some();
            if !after_marker {
                out.insert((k, n));
            }
        }
    }
    out
}

/// The title without the words that name its parts, volumes, editions and numbers.
fn without_part_words(normalized: &str) -> String {
    let words: Vec<&str> = normalized.split_whitespace().collect();
    let marker = |w: &str| MARKER_WORDS.iter().any(|(m, _)| *m == w);
    let mut keep = vec![true; words.len()];
    for i in 0..words.len().saturating_sub(1) {
        let (x, y) = (words[i], words[i + 1]);
        if (marker(x) && number_of(y).is_some()) || (number_of(x).is_some() && marker(y)) {
            keep[i] = false;
            keep[i + 1] = false;
        }
    }
    words
        .iter()
        .zip(keep)
        .filter_map(|(w, k)| k.then_some(*w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether both titles name a part, volume, edition or number, and not the same ones: two parts
/// of one work, however alike the rest.
fn parts_differ(normalized_a: &str, normalized_b: &str) -> bool {
    let (a, b) = (part_markers(normalized_a), part_markers(normalized_b));
    !a.is_empty() && !b.is_empty() && a != b
}

/// The numbers a normalised title names: each written in digits ("3", "2nd", "1871"), and each a
/// part, volume, edition or number word names however it is written ("vol ii", "part two"). A
/// roman numeral or a number word standing alone is not read as one: "I" and "one" are words.
pub(crate) fn numbers_named(normalized: &str) -> BTreeSet<u32> {
    let digits = normalized
        .split_whitespace()
        .filter(|w| w.starts_with(|c: char| c.is_ascii_digit()))
        .filter_map(number_of);
    part_markers(normalized)
        .into_iter()
        .map(|(_, n)| n)
        .chain(digits)
        .collect()
}

/// Whether two titles differ in a number, given the numbers each names ([`numbers_named`]): each
/// names one the other does not ("Number 3", "Number 4"). One number written two ways is one
/// ("Volume II", "Volume 2"), and a number one title adds to all of the other's (an edition, a
/// place in a series) is no difference here.
pub(crate) fn numbers_differ(a: &BTreeSet<u32>, b: &BTreeSet<u32>) -> bool {
    !a.is_subset(b) && !b.is_subset(a)
}

/// Whether two titles name one work. Titles answering differently ([`answers_differ`]) never
/// do, nor two naming different parts of a work ([`parts_differ`]) or differing in a number
/// ([`numbers_differ`]); two naming the same parts
/// agree if the rest of them is the same. A title that is the other with words after it (`X, Part II`, `X Revisited`) is another
/// work, unless those words are a subtitle after a colon, `drop_subtitle` is set, and they name
/// more than a part, volume or edition. Where exactly one has a subtitle and the words are not
/// the same, the part before its colon must be like the other title, with `drop_subtitle`;
/// otherwise the titles are compared whole.
pub(crate) fn titles_agree_as(a: &str, b: &str, drop_subtitle: bool) -> bool {
    let (a, b) = (&without_marks(a), &without_marks(b));
    let similar = |x: &str, y: &str| matching::title_similarity(x, y) >= matching::AUTO_MATCH;
    let (whole_a, whole_b) = (
        search::normalize_keeping_marks(a),
        search::normalize_keeping_marks(b),
    );
    if whole_a.is_empty()
        || whole_b.is_empty()
        || answers_differ(a, b)
        || parts_differ(&whole_a, &whole_b)
        || numbers_differ(&numbers_named(&whole_a), &numbers_named(&whole_b))
    {
        return false;
    }
    if whole_a == whole_b {
        return true;
    }
    if !part_markers(&whole_a).is_empty() && !part_markers(&whole_b).is_empty() {
        let (rest_a, rest_b) = (without_part_words(&whole_a), without_part_words(&whole_b));
        if !rest_a.is_empty() && rest_a == rest_b {
            return true;
        }
    }
    let (words_a, words_b): (Vec<&str>, Vec<&str>) = (
        whole_a.split_whitespace().collect(),
        whole_b.split_whitespace().collect(),
    );
    let longer = if words_b.starts_with(&words_a) {
        Some((b, &words_b, words_a.len()))
    } else if words_a.starts_with(&words_b) {
        Some((a, &words_a, words_b.len()))
    } else {
        None
    };
    if let Some((long, words, shared)) = longer {
        return drop_subtitle
            && main_title(long).is_some_and(|main| main.split_whitespace().count() == shared)
            && !only_part_words(&words[shared..]);
    }
    match (main_title(a), main_title(b)) {
        (Some(main), None) => drop_subtitle && similar(&main, &whole_b),
        (None, Some(main)) => drop_subtitle && similar(&whole_a, &main),
        _ => similar(&whole_a, &whole_b),
    }
}

/// `title` in compatibility form with the diacritics on its Latin and Greek letters dropped, so
/// that two titles differing only in Unicode form or in those read alike ("Café", "Cafe\u{301}",
/// "Cafe"; Vietnamese tones; polytonic, monotonic and capital Greek), and every Greek sigma read
/// as `σ`, final or capital. A mark on any other letter stays: in other scripts it makes another
/// word (Japanese ガラス/カラス, Russian Война/Воина, Hindi कमला/कमल). Composed again, so that a
/// letter and its marks, or a Hangul syllable, are weighed as the one letter they are read as.
fn without_marks(title: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let diacritic = |c: char| {
        matches!(
            u32::from(c),
            0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
        )
    };
    let latin = |c: char| {
        c.is_ascii_alphabetic()
            || (c.is_alphabetic()
                && matches!(
                    u32::from(c),
                    0x00C0..=0x024F | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F | 0xA720..=0xA7FF | 0xAB30..=0xAB6F
                ))
    };
    let greek =
        |c: char| c.is_alphabetic() && matches!(u32::from(c), 0x0370..=0x03FF | 0x1F00..=0x1FFF);
    let mut on_folded = false;
    let mut out = String::with_capacity(title.len());
    for c in title.nfkd() {
        if diacritic(c) {
            if !on_folded {
                out.push(c);
            }
            continue;
        }
        if !unicode_normalization::char::is_combining_mark(c) {
            on_folded = latin(c) || greek(c);
        }
        out.push(if matches!(c, 'ς' | 'Σ') { 'σ' } else { c });
    }
    out.nfc().collect()
}

/// Whether two titles name one work, a subtitle dropped where one has it.
#[cfg(test)]
pub(crate) fn titles_agree(a: &str, b: &str) -> bool {
    titles_agree_as(a, b, true)
}

/// Whether `record`, found by an identifier the file names `found_in` there, is the file's: its
/// title is one of the titles the file states. A subtitle may be missing on one side only where
/// the file declares the identifier; a DOI read off a first page may be a cited work's, whose
/// title the citing one often repeats. A file stating no title verifies nothing.
pub(crate) fn verified(record: &ItemRecord, titles: &[String], found_in: FoundIn) -> bool {
    let Some(theirs) = record.book.title.as_deref() else {
        return false;
    };
    titles
        .iter()
        .any(|t| titles_agree_as(theirs, t, found_in.is_declared()))
}

/// Whether a file naming `f`, and stating `titles`, is the book holding it by a row of `source`
/// under the title `held`. A file stating titles is that book only where one agrees with its
/// title; a file stating none, only where it declares the identifier and a provider's record of
/// the book or the reader gave the book it.
pub(crate) fn file_is_holder(
    f: &FoundIdentifier,
    titles: &[String],
    source: &str,
    held: Option<&str>,
) -> bool {
    if source.ends_with(crate::providers::RELATION_SUFFIX) {
        return false;
    }
    if titles.is_empty() {
        return f.found_in.is_declared() && crate::storage::identifiers::confirmed(source);
    }
    held.is_some_and(|held| {
        titles
            .iter()
            .any(|t| titles_agree_as(t, held, f.found_in.is_declared()))
    })
}

/// A record as `item_suggestions` keeps it.
#[derive(Debug, Serialize, Deserialize)]
struct Kept {
    title: Option<String>,
    #[serde(default)]
    authors: Vec<String>,
    publisher: Option<String>,
    publish_year: Option<i64>,
    first_published: Option<i64>,
    language: Option<String>,
    description: Option<String>,
    kind: Option<String>,
    isbn_10: Option<String>,
    isbn_13: Option<String>,
    #[serde(default)]
    fields: Vec<(String, String)>,
    #[serde(default)]
    identifiers: Vec<(String, String)>,
    #[serde(default)]
    related: Vec<(String, String)>,
}

pub(crate) fn encode(record: &ItemRecord) -> Result<String> {
    let b = &record.book;
    Ok(serde_json::to_string(&Kept {
        title: b.title.clone(),
        authors: b.authors.clone(),
        publisher: b.publisher.clone(),
        publish_year: b.publish_year,
        first_published: b.first_published,
        language: b.language.clone(),
        description: b.description.clone(),
        kind: b.kind.clone(),
        isbn_10: b.isbn_10.clone(),
        isbn_13: b.isbn_13.clone(),
        fields: record.fields.clone(),
        identifiers: record.identifiers.clone(),
        related: record.related.clone(),
    })?)
}

/// The record a suggestion keeps; refused when a provider this build does not know made it.
pub(crate) fn decode(s: &ItemSuggestion) -> Result<ItemRecord> {
    let provider = ProviderId::parse(&s.provider).ok_or_else(|| {
        EngineError::InvalidInput(format!(
            "a suggestion from {:?}, a provider this build does not know",
            s.provider
        ))
    })?;
    let k: Kept = serde_json::from_str(&s.record)?;
    let book = Book {
        title: k.title,
        authors: k.authors,
        publisher: k.publisher,
        publish_year: k.publish_year,
        first_published: k.first_published,
        language: k.language,
        description: k.description,
        kind: k.kind,
        isbn_10: k.isbn_10.as_deref().and_then(normalize_isbn),
        isbn_13: k.isbn_13.as_deref().and_then(normalize_isbn),
        ..Default::default()
    };
    let normal = |ids: Vec<(String, String)>| -> Vec<(String, String)> {
        ids.into_iter()
            .filter_map(|(scheme, value)| {
                identifiers::normalise(&scheme, &value).map(|v| (scheme, v))
            })
            .collect()
    };
    Ok(ItemRecord::of(
        provider,
        s.key.clone(),
        book,
        k.fields,
        normal(k.identifiers),
    )
    .with_related(normal(k.related)))
}

/// Whether asking may wait for a provider's turn. Adding a file does not: a provider whose turn
/// is further off than [`IMPATIENT_WAIT`] is not asked, and what it would have been asked waits
/// for [`Engine::identify_pending`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Patience {
    Wait,
    NoWait,
}

/// The longest wait for a provider's turn that adding a file takes.
const IMPATIENT_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// What asking about one identifier came to.
#[derive(Debug)]
pub(crate) enum Asked {
    Found(Box<ItemRecord>),
    /// Every provider asked answered, and none knows it: an answer, not a failure.
    Unknown,
    /// A provider was asked and failed: an error, an answer too large or unreadable, or none in
    /// time.
    Failed,
    /// No provider was asked: none's turn was free, or each had asked to be left alone.
    Unanswered,
    /// No provider that could answer is enabled.
    Nobody,
}

/// What asking about a file's identifiers came to.
#[derive(Debug, Default)]
pub(crate) struct Answers {
    /// Records whose title is one the file states, strongest identifier first.
    pub verified: Vec<(FoundIdentifier, ItemRecord)>,
    pub unverified: Vec<(FoundIdentifier, ItemRecord)>,
    pub unknown: Vec<FoundIdentifier>,
    pub unanswered: Vec<FoundIdentifier>,
    /// Of the unanswered, those a provider was asked about and failed on ([`Asked::Failed`]).
    pub failed: Vec<FoundIdentifier>,
    /// Not asked about: a record the file bears out names it already.
    pub covered: Vec<FoundIdentifier>,
    /// Their records are the file's by title, but a book the reader gave the identifier, under
    /// another title, holds it: the record is offered, not taken.
    pub apart: Vec<FoundIdentifier>,
    pub warnings: Vec<Diagnostic>,
}

impl Answers {
    fn covers(&self, f: &FoundIdentifier) -> bool {
        self.verified
            .iter()
            .any(|(_, r)| holds(r, f.scheme, &f.value))
    }

    /// Takes back the record of `f` that was to be the item's, whose write failed: `f` waits to
    /// be asked about again.
    pub(crate) fn unwrite(&mut self, f: &FoundIdentifier) {
        self.verified.retain(|(g, _)| g != f);
        self.unanswered.push(f.clone());
    }

    /// Offers the record of `f` that was to be the item's rather than taking it: a book the
    /// reader gave `f` under another title holds it ([`Landing::Apart`]).
    pub(crate) fn hold_apart(&mut self, f: &FoundIdentifier) {
        let (taken, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.verified)
            .into_iter()
            .partition(|(g, _)| g == f);
        self.verified = rest;
        self.unverified.extend(taken);
        self.apart.push(f.clone());
    }
}

/// Whether a warning says a provider was asked and failed, rather than not asked: its turn was not
/// free, or it had asked to be left alone ([`Diagnostic::provider_rate_limited`]).
fn attempt_failed(d: &Diagnostic) -> bool {
    match d.kind {
        DiagnosticKind::ProviderTimedOut { .. } => true,
        DiagnosticKind::ProviderFailed { .. } => {
            !d.detail.contains(crate::providers::TURN_NOT_FREE)
        }
        _ => false,
    }
}

/// Whether a record names an identifier, an ISBN among its book's columns included.
fn holds(record: &ItemRecord, scheme: &str, value: &str) -> bool {
    match scheme {
        "isbn" => {
            record.book.isbn_13.as_deref() == Some(value)
                || record.book.isbn_10.as_deref() == Some(value)
        }
        _ => record
            .identifiers
            .iter()
            .chain(&record.related)
            .any(|(s, v)| s == scheme && v == value),
    }
}

impl FoundIdentifier {
    fn candidate(&self) -> ItemCandidate {
        ItemCandidate {
            scheme: self.scheme.to_string(),
            value: self.value.clone(),
            found_in: self.found_in.as_str().to_string(),
        }
    }

    fn of_candidate(c: &ItemCandidate) -> Option<FoundIdentifier> {
        let scheme = match c.scheme.as_str() {
            "isbn" => "isbn",
            other => identifiers::scheme(other)?.name,
        };
        Some(FoundIdentifier {
            scheme,
            value: c.value.clone(),
            found_in: FoundIn::parse(&c.found_in)?,
        })
    }
}

/// The source an identifier the file declares is linked as.
fn file_source(f: &FoundIdentifier) -> Source {
    match f.found_in {
        FoundIn::Epub => Source::Epub,
        _ => Source::Pdf,
    }
}

/// What [`Engine::save_item_record_reported`] did with a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordSaved {
    /// Written onto the book returned, or made into it.
    Written,
    /// Offered to the book returned, which holds one of its ISBNs under a title the reader gave
    /// it that is not the record's: to accept or dismiss.
    Offered,
    /// Not written, as for `Offered`, and not offered again: the reader dismissed its offer.
    Dismissed,
}

/// Where a record lands among the books in the library ([`Engine::landing`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Landing {
    On(i64),
    Nowhere,
    /// The reader gave this book the record's identifier, and its title is not the record's.
    Apart(i64),
    /// This book holds one of the record's ISBNs, and its title is one the reader gave it that
    /// is not the record's ([`reader_titled_otherwise`]): the record is offered to it, never
    /// written onto it unasked.
    Titled(i64),
}

/// Whether the reader gave `book` its title and the record's title is not one with it: the
/// record has none, or the two do not name one work by [`titles_agree_as`], the comparison
/// that decides whether a record's title is borne out by an item's anywhere in identifying.
async fn reader_titled_otherwise(
    storage: &crate::storage::Storage,
    book: &Book,
    record_title: Option<&str>,
    drop_subtitle: bool,
) -> Result<bool> {
    let Some(id) = book.id else {
        return Ok(false);
    };
    let readers = storage
        .field_provenance(id)
        .await?
        .iter()
        .any(|c| c.field == "title" && c.source == Source::User.as_str());
    let agrees = matches!(
        (book.title.as_deref(), record_title),
        (Some(h), Some(t)) if titles_agree_as(h, t, drop_subtitle)
    );
    Ok(readers && !agrees)
}

/// What writing a record did.
#[derive(Debug)]
pub(crate) struct Written {
    /// The book that holds the record now.
    pub book_id: i64,
    pub created: bool,
    /// Details and identifiers left out.
    pub warnings: Vec<Diagnostic>,
}

/// What the work of identifying items did.
#[derive(Debug, Default)]
pub struct IdentifyReport {
    /// Items that took a provider's record as theirs.
    pub identified: Vec<i64>,
    /// Items offered a record whose title is not one their file states.
    pub suggested: Vec<i64>,
    /// Items given the kind `book` for their EPUB.
    pub kinds: usize,
    /// Providers that failed; what they were asked about is asked again later.
    pub warnings: Vec<Diagnostic>,
}

impl Engine {
    /// Asks one identifier's owner about it: Crossref a DOI, arXiv an arXiv id (and a DOI arXiv
    /// registered), the book providers an ISBN. OpenAlex is asked a DOI or an arXiv id only once
    /// its owner answered that it has no record of it. An owner that failed or whose turn is not
    /// free is asked again later, and OpenAlex is not asked meanwhile; an owner the reader
    /// switched off is not asked, and nor is OpenAlex, so switching a provider off keeps its
    /// identifiers from going anywhere else.
    pub(crate) async fn ask_identifier(
        &self,
        scheme: &str,
        value: &str,
        patience: Patience,
    ) -> (Asked, Vec<Diagnostic>) {
        match patience {
            // A turn further off than a provider's whole budget could only time out, as though
            // the provider had been asked and failed: it is not waited for, and nobody is asked.
            Patience::Wait => {
                crate::providers::with_patience(
                    search::PROVIDER_TIMEOUT,
                    self.ask_identifier_now(scheme, value, patience),
                )
                .await
            }
            Patience::NoWait => {
                crate::providers::with_patience(
                    IMPATIENT_WAIT,
                    self.ask_identifier_now(scheme, value, patience),
                )
                .await
            }
        }
    }

    async fn ask_identifier_now(
        &self,
        scheme: &str,
        value: &str,
        patience: Patience,
    ) -> (Asked, Vec<Diagnostic>) {
        if scheme == "isbn" {
            let providers = self.providers();
            if providers.is_empty() {
                return (Asked::Nobody, Vec::new());
            }
            let outcome = search::lookup_isbn_result(&providers, value).await;
            // A provider that failed, or whose turn was not free, may still know it.
            let unanswered = !outcome.warnings.is_empty();
            let failed = outcome.warnings.iter().any(attempt_failed);
            return match outcome.results.into_iter().next() {
                Some(r) => (
                    Asked::Found(Box::new(isbn_record(r, value))),
                    outcome.warnings,
                ),
                None if failed => (Asked::Failed, outcome.warnings),
                None if unanswered => (Asked::Unanswered, outcome.warnings),
                None => (Asked::Unknown, outcome.warnings),
            };
        }
        let arxiv = match scheme {
            "arxiv" => Some(value.to_string()),
            "doi" => identifiers::implied("doi", value)
                .into_iter()
                .find(|(s, _)| *s == "arxiv")
                .map(|(_, v)| v),
            _ => return (Asked::Unknown, Vec::new()),
        };
        let owner = if arxiv.is_some() {
            ProviderId::Arxiv
        } else {
            ProviderId::Crossref
        };
        let providers = self.item_providers();
        let Some(owner) = providers.iter().find(|p| p.id() == owner) else {
            return (Asked::Nobody, Vec::new());
        };
        let after = providers.iter().find(|p| p.id() == ProviderId::OpenAlex);
        for p in std::iter::once(owner).chain(after) {
            let off = p.manners().map_or(
                std::time::Duration::ZERO,
                crate::providers::Manners::wait_before_turn,
            );
            if patience == Patience::NoWait && off > IMPATIENT_WAIT {
                return (Asked::Unanswered, Vec::new());
            }
            // A turn within the budget is waited for before the budget starts, so the answer has
            // all of it; one further off is not waited for ([`Engine::ask_identifier`]).
            if patience == Patience::Wait && !off.is_zero() && off <= search::PROVIDER_TIMEOUT {
                tokio::time::sleep(off).await;
            }
            let call = async {
                match &arxiv {
                    Some(id) => p.by_arxiv(id).await,
                    None => p.by_doi(value).await,
                }
            };
            match search::ask_provider(p.as_ref(), search::provider_deadline(), call).await {
                Ok(Some(mut record)) => {
                    record.hold_own_identifiers_to_one();
                    return (Asked::Found(Box::new(record)), Vec::new());
                }
                Ok(None) => {}
                Err(d) if attempt_failed(&d) => return (Asked::Failed, vec![d]),
                Err(d) => return (Asked::Unanswered, vec![d]),
            }
        }
        (Asked::Unknown, Vec::new())
    }

    /// Asks about a file's identifiers, strongest first, and checks each record found against
    /// the titles the file states. An identifier a record already found names is not asked
    /// about again.
    pub(crate) async fn ask_about(
        &self,
        found: &[FoundIdentifier],
        titles: &[String],
        patience: Patience,
    ) -> Answers {
        let mut answers = Answers::default();
        for f in found.iter().take(MOST_ASKED) {
            if answers.covers(f) {
                answers.covered.push(f.clone());
                continue;
            }
            let (asked, warnings) = self.ask_identifier(f.scheme, &f.value, patience).await;
            answers.warnings.extend(warnings);
            match asked {
                Asked::Found(record) if verified(&record, titles, f.found_in) => {
                    answers.verified.push((f.clone(), *record));
                }
                Asked::Found(record) => answers.unverified.push((f.clone(), *record)),
                Asked::Unknown => answers.unknown.push(f.clone()),
                Asked::Failed => {
                    answers.failed.push(f.clone());
                    answers.unanswered.push(f.clone());
                }
                Asked::Unanswered | Asked::Nobody => answers.unanswered.push(f.clone()),
            }
        }
        answers
    }

    /// The book a record would land on, among the books in the library holding one of its
    /// identifiers, else the one holding one of its ISBNs; `except` is passed over. A book a
    /// provider's record gave the identifier takes the record whatever the reader has since
    /// titled it; any other holder takes it only where its title agrees with the record's. A
    /// book the reader gave the identifier under another title keeps it, and the record lands on
    /// none ([`Landing::Apart`]): nothing of the reader's is overwritten. A book holding one of
    /// its ISBNs under a title the reader gave it that is not the record's is
    /// [`Landing::Titled`]: the record is offered to it rather than written onto it, even in
    /// Recently deleted, where writing it would bring the book back under the record's title.
    pub(crate) async fn landing(
        &self,
        record: &ItemRecord,
        except: Option<i64>,
        drop_subtitle: bool,
    ) -> Result<Landing> {
        use crate::storage::identifiers::by_provider_record;
        let theirs = record.book.title.as_deref();
        let (mut by_record, mut agreeing, mut apart) = (None, None, None);
        for (scheme, value) in &record.identifiers {
            for (book, source, held) in self.storage.identifier_holders(scheme, value).await? {
                if Some(book) == except {
                    continue;
                }
                let agrees = matches!(
                    (held.as_deref(), theirs),
                    (Some(h), Some(t)) if titles_agree_as(h, t, drop_subtitle)
                );
                if by_provider_record(&source) {
                    by_record.get_or_insert(book);
                } else if agrees {
                    agreeing.get_or_insert(book);
                } else if source == Source::User.as_str() {
                    apart.get_or_insert(book);
                }
            }
        }
        if let Some(book) = by_record.or(agreeing) {
            return Ok(Landing::On(book));
        }
        if let Some(book) = apart {
            return Ok(Landing::Apart(book));
        }
        for isbn in [&record.book.isbn_13, &record.book.isbn_10]
            .into_iter()
            .flatten()
        {
            if let Some(book) = self.storage.find_book_by_isbn(isbn).await?
                && let Some(id) = book.id
                && Some(id) != except
            {
                if reader_titled_otherwise(&self.storage, &book, theirs, drop_subtitle).await? {
                    return Ok(Landing::Titled(id));
                }
                if !self.storage.is_removed(id).await? {
                    return Ok(Landing::On(id));
                }
            }
        }
        Ok(Landing::Nowhere)
    }

    /// Writes a record onto `onto`, or where [`Storage::write_item_record`] puts it, with its
    /// provider's provenance; a value the user gave stays. The identifiers its relations name
    /// are linked as the relation's, even where the reader took the record: taking it confirms
    /// its own identifiers, not another work's. A detail or identifier the library cannot hold
    /// is left out and said in the warnings.
    pub(crate) async fn write_record(
        &self,
        record: &ItemRecord,
        onto: Option<i64>,
        first_copy: Option<fn(i64) -> NewCopy>,
    ) -> Result<Written> {
        let mut held = record.clone();
        held.hold_own_identifiers_to_one();
        let record = &held;
        let claims = crate::claimed_columns(&record.claims)?;
        let mut warnings = Vec::new();
        let mut book = record.book.clone();
        if crate::kinds::normalise_in(&mut book).is_err() {
            book.kind = None;
            warnings.push(Diagnostic::provider_record_trimmed(
                record.provider,
                "kind".into(),
            ));
        }
        let relation = crate::providers::relation_source(record.provider);
        let source: Source = record.provider.into();
        let written = self
            .storage
            .write_item_record(
                RecordWrite {
                    book: &book,
                    claims: &claims,
                    fields: &record.fields,
                    identifiers: &record.identifiers,
                    related: &record.related,
                    own: &[],
                    source,
                    related_source: &relation,
                    zotero: None,
                },
                onto,
                first_copy,
            )
            .await?;
        self.storage
            .drop_offers_of(record.provider.as_str(), &record.key)
            .await?;
        for &book in &written.joined.remains {
            self.follow_book_in_store(book).await;
        }
        self.remove_cover_files(&written.joined.orphaned_covers)
            .await;
        warnings.extend(
            written
                .skipped
                .into_iter()
                .map(|field| Diagnostic::provider_record_trimmed(record.provider, field)),
        );
        for d in &warnings {
            tracing::debug!(diagnostic = %d, "a provider's record was written in part");
        }
        Ok(Written {
            book_id: written.book_id,
            created: written.created,
            warnings,
        })
    }

    /// What follows asking about a file's identifiers, once the item it went to is `book_id`:
    /// the records not taken offered as suggestions, with their identifiers; an identifier no
    /// provider knows linked, joining nothing, where the file declares it its own; an unanswered
    /// one kept to ask about again.
    pub(crate) async fn settle(
        &self,
        book_id: i64,
        answers: &Answers,
        taken: Option<&str>,
        titles: &[String],
    ) -> Result<()> {
        let offered = answers
            .verified
            .iter()
            .chain(&answers.unverified)
            .filter(|(_, r)| Some(r.key.as_str()) != taken);
        for (_, record) in offered {
            let suggested = async {
                let json = encode(record)?;
                self.storage
                    .suggest_for_item(book_id, record.provider.as_str(), &record.key, &json)
                    .await
            };
            if let Err(e) = suggested.await {
                tracing::warn!(class = ?crate::ErrorClass::from(&e), "a record found for an item was not kept as a suggestion");
            }
        }
        // Kept as the file's word, which joins nothing: two files can declare one placeholder DOI.
        let declared = answers
            .unknown
            .iter()
            .chain(&answers.covered)
            .filter(|f| f.found_in.is_declared());
        for f in declared.chain(&answers.apart) {
            if f.scheme == "isbn" {
                continue;
            }
            self.storage
                .link_item_identifier(book_id, f.scheme, &f.value, file_source(f))
                .await?;
        }
        let waiting: Vec<ItemCandidate> = answers
            .unanswered
            .iter()
            .map(FoundIdentifier::candidate)
            .collect();
        if !waiting.is_empty() {
            self.storage
                .keep_item_candidates(book_id, &waiting, titles)
                .await?;
        }
        Ok(())
    }

    /// Asks again about the identifiers files named that no provider could answer when they were
    /// added, and gives the kind `book` to items with an EPUB here that have none. At most
    /// [`MOST_PENDING_PER_CALL`] items are asked about, and at most [`MOST_KINDS_PER_CALL`]
    /// given a kind, per call.
    pub async fn identify_pending(&self) -> Result<IdentifyReport> {
        let mut report = IdentifyReport::default();
        for pending in self.storage.pending_items(MOST_PENDING_PER_CALL).await? {
            let found: Vec<FoundIdentifier> = pending
                .candidates
                .iter()
                .filter_map(FoundIdentifier::of_candidate)
                .take(MOST_ASKED)
                .collect();
            for c in &pending.candidates {
                if FoundIdentifier::of_candidate(c).is_none() {
                    self.storage
                        .drop_item_candidate(pending.book_id, &c.scheme, &c.value)
                        .await?;
                }
            }
            let mut answers = self
                .ask_about(&found, &pending.titles, Patience::Wait)
                .await;
            report.warnings.extend(answers.warnings.iter().cloned());
            let mut book_id = pending.book_id;
            let mut taken = None;
            if let Some((f, record)) = answers.verified.first().cloned() {
                let apart = matches!(
                    self.landing(&record, Some(book_id), f.found_in.is_declared())
                        .await?,
                    Landing::Apart(_)
                );
                if apart {
                    answers.hold_apart(&f);
                } else {
                    match self.write_record(&record, Some(book_id), None).await {
                        Ok(written) => {
                            book_id = written.book_id;
                            report.warnings.extend(written.warnings);
                            report.identified.push(book_id);
                            taken = Some(record.key);
                        }
                        Err(e) => {
                            tracing::warn!(class = ?crate::ErrorClass::from(&e), "a record found for an item could not be written; asked again later");
                            answers.unwrite(&f);
                        }
                    }
                }
            }
            // Only now is it known which were answered: a candidate goes once what answered it is
            // written, and one whose answer could not be written stays. One a provider failed on
            // waits longer each time before it is asked again.
            for f in &found {
                if answers.unanswered.contains(f) {
                    self.storage
                        .tried_item_candidate(
                            pending.book_id,
                            f.scheme,
                            &f.value,
                            answers.failed.contains(f),
                        )
                        .await?;
                } else {
                    self.storage
                        .drop_item_candidate(pending.book_id, f.scheme, &f.value)
                        .await?;
                }
            }
            // Its unanswered candidates are kept already, with the time they were tried.
            let rest = Answers {
                unanswered: Vec::new(),
                ..answers
            };
            self.settle(book_id, &rest, taken.as_deref(), &pending.titles)
                .await?;
            if !rest.unverified.is_empty() || rest.verified.len() > usize::from(taken.is_some()) {
                report.suggested.push(book_id);
            }
        }
        for book_id in self
            .storage
            .epub_books_without_kind(MOST_KINDS_PER_CALL)
            .await?
        {
            self.fill_epub_kind(book_id).await?;
            report.kinds += 1;
        }
        Ok(report)
    }

    /// Gives a book with an EPUB the kind `book`, where nothing has given it one and the reader
    /// has not cleared it.
    pub(crate) async fn fill_epub_kind(&self, book_id: i64) -> Result<()> {
        self.storage
            .fill_book(
                book_id,
                &Book {
                    kind: Some("book".into()),
                    ..Default::default()
                },
                Some(Source::Epub),
            )
            .await
    }

    /// Looks an identifier up with its owner: an ISBN as [`Engine::lookup_isbn_result`] does, a
    /// DOI with Crossref (or arXiv, for a DOI arXiv registered), an arXiv id with arXiv, and a DOI
    /// or arXiv id its owner has no record of with OpenAlex. An identifier no provider knows is
    /// an empty answer: nothing is searched for by title. A result for an item the library holds
    /// says so in `shelf_id`.
    #[tracing::instrument(skip_all)]
    pub async fn lookup_identifier(&self, text: &str) -> Result<ItemLookup> {
        let (scheme, value) = identifiers::classify(text)
            .ok_or_else(|| EngineError::InvalidInput("not an ISBN, a DOI or an arXiv id".into()))?;
        let mut out = ItemLookup::default();
        if scheme == "isbn" {
            out.none_asked = self.providers().is_empty();
            let outcome = self.lookup_isbn_result(&value).await?;
            out.warnings = outcome.warnings;
            for r in outcome.results {
                let shelf_id = r.shelf_id;
                out.results.push(ItemResult {
                    record: isbn_record(r, &value),
                    shelf_id,
                });
            }
            return Ok(out);
        }
        let (asked, warnings) = self.ask_identifier(scheme, &value, Patience::Wait).await;
        out.warnings = warnings;
        out.none_asked = matches!(asked, Asked::Nobody);
        if let Asked::Found(record) = asked {
            let shelf_id = self.shelf_of_item(&record).await?;
            out.results.push(ItemResult {
                record: *record,
                shelf_id,
            });
        }
        Ok(out)
    }

    /// The library's book for a record: one holding one of its identifiers, else [`Engine::shelf_of`]
    /// by its ISBNs.
    pub async fn shelf_of_item(&self, record: &ItemRecord) -> Result<Option<i64>> {
        match self.landing(record, None, true).await? {
            Landing::On(id) => Ok(Some(id)),
            Landing::Titled(id) if !self.storage.is_removed(id).await? => Ok(Some(id)),
            Landing::Apart(_) => Ok(None),
            Landing::Titled(_) | Landing::Nowhere => self.shelf_of(&record.book).await,
        }
    }

    /// Saves a record [`Engine::lookup_identifier`] found: onto the book it lands on
    /// ([`Engine::landing`]), else as a new book with a first copy, as
    /// [`Engine::save_book_unrecorded`] makes one. Its identifiers are linked and join the books
    /// holding them where a join may be made, its details written, each field stamped with its
    /// provider. Saving it twice makes one book. A record whose own identifiers are not one
    /// record's is refused ([`ItemRecord::check_own_identifiers`]). Where a book holds one of its
    /// ISBNs under a title the reader gave it that is not the record's ([`Landing::Titled`]),
    /// nothing is written: the record is offered to that book, to accept or dismiss, and that
    /// book is returned as it was; one dismissed stays dismissed. A record written is offered
    /// no longer, to any book.
    pub async fn save_item_record(&self, record: &ItemRecord) -> Result<Book> {
        Ok(self.save_item_record_reported(record).await?.0)
    }

    /// [`Engine::save_item_record`], saying whether the record was written or offered.
    pub async fn save_item_record_reported(
        &self,
        record: &ItemRecord,
    ) -> Result<(Book, RecordSaved)> {
        record.check_own_identifiers()?;
        let first_copy: fn(i64) -> NewCopy =
            |id| NewCopy::new(id, None, Tenure::Unrecorded, LearnedFrom::User);
        let (id, saved) = match self.landing(record, None, true).await? {
            Landing::On(home) => (
                self.write_record(record, Some(home), None).await?.book_id,
                RecordSaved::Written,
            ),
            Landing::Titled(home) => {
                let offer = self
                    .storage
                    .suggest_for_item(
                        home,
                        record.provider.as_str(),
                        &record.key,
                        &encode(record)?,
                    )
                    .await?;
                let standing = self
                    .storage
                    .item_suggestions(home)
                    .await?
                    .iter()
                    .any(|s| s.id == offer);
                let saved = if standing {
                    RecordSaved::Offered
                } else {
                    RecordSaved::Dismissed
                };
                (home, saved)
            }
            Landing::Nowhere | Landing::Apart(_) => (
                self.write_record(record, None, Some(first_copy))
                    .await?
                    .book_id,
                RecordSaved::Written,
            ),
        };
        let book = self
            .storage
            .get_book(id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {id}")))?;
        Ok((book, saved))
    }

    /// The records providers offered for an item and the reader has not dismissed, less those
    /// the item already holds: offers stay on the device that found them, so one the reader
    /// took on another device is taken here once its identifiers arrive.
    pub async fn item_suggestions(&self, book_id: i64) -> Result<Vec<ItemSuggestion>> {
        use crate::storage::identifiers::by_provider_record;
        let mut standing = Vec::new();
        for offer in self.storage.item_suggestions(book_id).await? {
            let mut held = false;
            if let Ok(mut record) = decode(&offer) {
                record.hold_own_identifiers_to_one();
                held = !record.identifiers.is_empty();
                for (scheme, value) in &record.identifiers {
                    held = held
                        && self
                            .storage
                            .identifier_holders(scheme, value)
                            .await?
                            .iter()
                            .any(|(book, source, _)| {
                                *book == book_id && by_provider_record(source)
                            });
                }
            }
            if !held {
                standing.push(offer);
            }
        }
        Ok(standing)
    }

    /// The item's details beyond its book's columns.
    pub async fn item_fields(&self, book_id: i64) -> Result<Vec<crate::storage::ItemField>> {
        self.storage.item_fields(book_id).await
    }

    /// Takes a suggested record as the item's: written as a provider's record is, so a value the
    /// user gave stays; its identifiers are linked, and join the books holding them where a join
    /// may be made: never a book the reader gave one under another title. Returns the book that
    /// holds the item.
    pub async fn accept_item_suggestion(&self, suggestion_id: i64) -> Result<i64> {
        let suggestion = self
            .storage
            .item_suggestion(suggestion_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("suggestion {suggestion_id}")))?;
        self.refuse_removed(suggestion.book_id).await?;
        let record = decode(&suggestion)?;
        let book_id = self
            .write_record(&record, Some(suggestion.book_id), None)
            .await?
            .book_id;
        self.storage.delete_item_suggestion(suggestion_id).await?;
        for (scheme, value) in &record.identifiers {
            self.storage
                .drop_item_candidate(book_id, scheme, value)
                .await?;
        }
        Ok(book_id)
    }

    /// Sets a suggestion aside for good; the same record offered again stays dismissed. Whether
    /// it stood until now; not found where there is no such suggestion.
    pub async fn dismiss_item_suggestion(&self, suggestion_id: i64) -> Result<bool> {
        if self.storage.item_suggestion(suggestion_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("suggestion {suggestion_id}")));
        }
        self.storage.dismiss_item_suggestion(suggestion_id).await
    }

    /// Sets what kind of item a book is, as the reader's: the book shows it whatever a provider
    /// says. A book in Recently deleted is not changed. [`Engine::clear_item_kind`] clears it,
    /// and [`Engine::reset_item_kind`] gives it back to the providers.
    pub async fn set_item_kind(&self, book_id: i64, kind: &str) -> Result<Book> {
        let kind = crate::kinds::normalise(kind)?;
        self.refuse_removed(book_id).await?;
        let fields = Book {
            kind: Some(kind),
            ..Default::default()
        };
        self.set_book_fields(book_id, &fields).await
    }

    /// Sets one detail of an item as the reader's: the item shows it whatever a provider gives.
    /// An empty value is refused; [`Engine::clear_item_field`] clears a detail, and
    /// [`Engine::reset_item_field`] gives it back to the providers.
    pub async fn set_item_field(&self, book_id: i64, field: &str, value: &str) -> Result<()> {
        if value.trim().is_empty() {
            return Err(EngineError::InvalidInput(
                "a detail cannot be set to nothing".into(),
            ));
        }
        self.refuse_removed(book_id).await?;
        self.storage
            .set_item_field(book_id, field, value, Source::User)
            .await?;
        Ok(())
    }

    /// Returns a book to no known kind, whoever said the one it had, as the reader's choice on
    /// every device: it shows none whatever a provider or its EPUB says, until
    /// [`Engine::set_item_kind`] says one again or [`Engine::reset_item_kind`] gives it back. A
    /// book in Recently deleted is not changed. Returns the book.
    pub async fn clear_item_kind(&self, book_id: i64) -> Result<Book> {
        self.refuse_removed(book_id).await?;
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        self.storage.clear_item_kind(book_id).await?;
        self.storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))
    }

    /// Gives a book's kind back to the providers, on every device: it shows what they or its
    /// file say, if anything, where the reader had said a kind or cleared it. A book in Recently
    /// deleted is not changed. Returns the book.
    pub async fn reset_item_kind(&self, book_id: i64) -> Result<Book> {
        self.refuse_removed(book_id).await?;
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        self.storage.reset_item_kind(book_id).await?;
        self.storage
            .get_book(book_id)
            .await?
            .ok_or_else(|| EngineError::NotFound(format!("book id {book_id}")))
    }

    /// Clears one detail of an item, whoever gave it, as the reader's choice on every device: it
    /// shows none whatever a provider gives, until [`Engine::set_item_field`] gives one again or
    /// [`Engine::reset_item_field`] gives it back. A book in Recently deleted is not changed.
    /// Returns whether the item had that detail.
    pub async fn clear_item_field(&self, book_id: i64, field: &str) -> Result<bool> {
        self.refuse_removed(book_id).await?;
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        self.storage.clear_item_field(book_id, field).await
    }

    /// Gives one detail of an item back to the providers, on every device: it shows what they
    /// give, if anything, where the reader had given a value or cleared it. A book in Recently
    /// deleted is not changed. Returns whether the reader had a value or a clearing for it here.
    pub async fn reset_item_field(&self, book_id: i64, field: &str) -> Result<bool> {
        self.refuse_removed(book_id).await?;
        if self.storage.get_book(book_id).await?.is_none() {
            return Err(EngineError::NotFound(format!("book id {book_id}")));
        }
        self.storage.reset_item_field(book_id, field).await
    }

    /// The identifiers a file of the item named that no provider has answered about yet, those
    /// asked about least recently first: [`Engine::identify_pending`] asks again.
    pub async fn pending_identifiers(&self, book_id: i64) -> Result<Vec<ItemCandidate>> {
        self.storage.item_candidates(book_id).await
    }
}

impl ItemSuggestion {
    /// The record offered. Refused where it names a provider this build does not know.
    pub fn record(&self) -> Result<ItemRecord> {
        decode(self)
    }
}

/// An ISBN lookup's merged result as a record: its claims as the merge made them, and the kind
/// `book` where no provider said otherwise, since an ISBN is a book's.
fn isbn_record(r: search::RankedResult, isbn: &str) -> ItemRecord {
    let provider = r
        .sources
        .first()
        .copied()
        .unwrap_or(ProviderId::OpenLibrary);
    let mut book = r.book;
    let mut claims = r.claims;
    if book.kind.is_none() {
        book.kind = Some("book".into());
        claims.push(FieldClaim {
            field: "kind".into(),
            provider,
        });
    }
    ItemRecord {
        provider,
        key: format!("isbn:{isbn}"),
        book,
        claims,
        fields: Vec::new(),
        identifiers: Vec::new(),
        related: Vec::new(),
    }
}

/// What looking an identifier up found.
#[derive(Debug, Default)]
pub struct ItemLookup {
    /// At most one: the identifier's record.
    pub results: Vec<ItemResult>,
    pub warnings: Vec<Diagnostic>,
    /// No provider that could answer is enabled, so nothing was asked.
    pub none_asked: bool,
}

#[derive(Debug, Clone)]
pub struct ItemResult {
    pub record: ItemRecord,
    /// The library's book for it, where it holds one.
    pub shelf_id: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_doi_counts_only_where_a_label_names_it() {
        assert_eq!(
            dois_labelled_in("Journal 12 (1871). doi:10.5555/Own.1 Received 1 May"),
            ["10.5555/own.1"]
        );
        assert_eq!(
            dois_labelled_in("https://doi.org/10.5555/own.2."),
            ["10.5555/own.2"]
        );
        assert_eq!(
            dois_labelled_in("Digital Object Identifier 10.5555/own.3"),
            ["10.5555/own.3"]
        );
        assert!(dois_labelled_in("as shown in 10.5555/cited.4 and elsewhere").is_empty());
        assert!(dois_labelled_in("doi: x210.5555/cited.5").is_empty());
    }

    #[test]
    fn arxiv_s_stamp_is_told_from_a_citation() {
        assert_eq!(
            arxiv_stamps_in("arXiv:2401.00001v2 [cs.CL] 1 Jan 2024"),
            ["2401.00001"]
        );
        assert_eq!(
            arxiv_stamps_in("arXiv:hep-th/9901001v1 6 Jan 1999"),
            ["hep-th/9901001"]
        );
        assert!(arxiv_stamps_in("see arXiv:2401.00002 for the proof").is_empty());
        assert!(arxiv_stamps_in("see arXiv:2401.00002v1, which").is_empty());
        assert_eq!(
            arxiv_labelled_in("Preprint arXiv:2401.00002."),
            ["2401.00002"]
        );
    }

    #[test]
    fn an_isbn_counts_where_it_is_labelled() {
        assert_eq!(
            isbns_labelled_in("ISBN 978-1-900000-17-8 (hardback)  ISBN-10: 1-900000-17-2"),
            ["9781900000178", "1900000172"]
        );
        assert!(isbns_labelled_in("ISBN pending").is_empty());
        assert!(isbns_labelled_in("978-1-900000-17-8").is_empty());
    }

    #[test]
    fn a_metadata_value_is_a_doi_or_an_arxiv_id_that_says_so() {
        assert_eq!(
            labelled("doi:10.5555/Own.1"),
            Some(("doi", "10.5555/own.1".into()))
        );
        assert_eq!(
            labelled("urn:doi:10.5555/own.1"),
            Some(("doi", "10.5555/own.1".into()))
        );
        assert_eq!(
            labelled("arXiv:2401.00001v1"),
            Some(("arxiv", "2401.00001".into()))
        );
        assert_eq!(labelled("2401.00001"), None);
        assert_eq!(labelled("uuid:1234"), None);
    }

    fn record(title: &str) -> ItemRecord {
        ItemRecord::of(
            ProviderId::Crossref,
            "doi:10.5555/x".into(),
            Book {
                title: Some(title.into()),
                ..Default::default()
            },
            Vec::new(),
            Vec::new(),
        )
    }

    #[test]
    fn a_record_is_the_file_s_when_its_title_is_one_the_file_states() {
        let r = record("Provincial Life in Middlemarch: A Study");
        let declared = FoundIn::Xmp;
        assert!(verified(
            &r,
            &["Provincial life in Middlemarch".into()],
            declared
        ));
        assert!(verified(
            &r,
            &["PROVINCIAL LIFE IN MIDDLEMARCH: A STUDY".into()],
            FoundIn::FirstPage
        ));
        assert!(!verified(
            &r,
            &["Bulstrode's Bank and Its Failure".into()],
            declared
        ));
        assert!(
            !verified(&r, &[], declared),
            "a file stating no title verifies nothing"
        );
        assert!(!verified(
            &record("Middlesex"),
            &["Middlemarch".into()],
            declared
        ));
    }

    #[test]
    fn a_subtitle_is_dropped_only_from_one_side_and_only_for_a_declared_identifier() {
        let study = record("Middlemarch: A Study of Provincial Life");
        let file = ["Middlemarch".to_string()];
        assert!(
            !verified(&study, &file, FoundIn::FirstPage),
            "a DOI read off a page may be a cited work's"
        );
        assert!(verified(&study, &file, FoundIn::Info));
        assert!(
            !verified(
                &record("Middlemarch: A Review of the Novel and Its Critics"),
                &file,
                FoundIn::Info
            ),
            "a review is another work"
        );
        assert!(
            !verified(
                &record("Introduction: Provincial Life"),
                &["Introduction: Bulstrode's Bank".into()],
                FoundIn::Xmp
            ),
            "two subtitles are compared whole"
        );
        assert!(!titles_agree(
            "Introduction: Provincial Life",
            "Introduction: Bulstrode's Bank"
        ));
        assert!(titles_agree(
            "Middlemarch",
            "Middlemarch: A Study of Provincial Life"
        ));
    }

    /// A reply, an erratum or a comment names the work it answers in its title; it is never that
    /// work, by any measure.
    #[test]
    fn an_answer_to_a_work_is_not_that_work() {
        let parent = "Provincial Life in Middlemarch";
        for answer in [
            "Provincial Life in Middlemarch: A Reply",
            "Provincial Life in Middlemarch: Reply",
            "Provincial Life in Middlemarch: A Rejoinder",
            "Provincial Life in Middlemarch: A Reply to Critics",
            "Erratum: Provincial Life in Middlemarch",
            "Correction to: Provincial Life in Middlemarch",
            "Reply to Provincial Life in Middlemarch",
            "Comment on \"Provincial Life in Middlemarch\"",
            "Provincial Life in Middlemarch, Part II",
            "Provincial Life in Middlemarch (2nd edition)",
            "Provincial Life in Middlemarch Revisited",
            "Provincial Life in Middlemarch, Volume 2",
            "Provincial Life in Middlemarch: Part II",
            "Provincial Life in Middlemarch: Volume Two",
        ] {
            for drop_subtitle in [false, true] {
                assert!(
                    !titles_agree_as(answer, parent, drop_subtitle),
                    "{answer} / {drop_subtitle}"
                );
                assert!(!titles_agree_as(parent, answer, drop_subtitle), "{answer}");
            }
            assert!(!titles_agree(answer, parent), "{answer}");
        }
        assert!(titles_agree_as(
            "Middlemarch",
            "Middlemarch: A Study of Provincial Life",
            true
        ));
        assert!(!titles_agree_as(
            "Middlemarch",
            "Middlemarch: A Study of Provincial Life",
            false
        ));
        assert!(titles_agree_as(
            "Provincial Life in Middlemarch: A Reply",
            "Provincial life in Middlemarch: a reply",
            false
        ));
        assert!(titles_agree(
            "Comments on Provincial Life in Middlemarch",
            "Comment on Provincial Life in Middlemarch"
        ));
        assert!(!answers_differ(
            "Errata: Middlemarch",
            "Erratum: Middlemarch"
        ));
        assert!(!answers_differ(
            "Corrigenda to Middlemarch",
            "Corrigendum to Middlemarch"
        ));
        for (a, b) in [
            (
                "Provincial Life in Middlemarch.",
                "provincial life in middlemarch",
            ),
            ("Peer Review in Middlemarch", "Peer-Review in Middlemarch"),
            (
                "Middlemarch \u{2013} A Study of Provincial Life",
                "Middlemarch: A Study of Provincial Life",
            ),
            (
                "Middlemarch: Book One: Miss Brooke",
                "Middlemarch: Book One: Miss Brooke",
            ),
        ] {
            for drop_subtitle in [false, true] {
                assert!(titles_agree_as(a, b, drop_subtitle), "{a} / {b}");
            }
        }
    }

    /// Two parts, volumes or editions of one work are two works, however alike the rest of their
    /// titles; the same part named in other words is one.
    #[test]
    fn sibling_parts_of_a_work_are_two_works() {
        for (a, b) in [
            ("Middlemarch, Part II", "Middlemarch, Part III"),
            ("Middlemarch, Volume 1", "Middlemarch, Volume 2"),
            ("Middlemarch: Part I", "Middlemarch: Part II"),
            ("Middlemarch, 2nd edition", "Middlemarch, 3rd edition"),
            ("Middlemarch, Book One", "Middlemarch, Book Two"),
            ("Middlemarch, Vol. 3", "Middlemarch, Volume 4"),
            ("Middlemarch No. 5", "Middlemarch No. 6"),
            (
                "Middlemarch: Book One: Miss Brooke",
                "Middlemarch: Book Two: Old and Young",
            ),
        ] {
            for drop_subtitle in [false, true] {
                assert!(!titles_agree_as(a, b, drop_subtitle), "{a} / {b}");
                assert!(!titles_agree_as(b, a, drop_subtitle), "{b} / {a}");
            }
        }
        for (a, b) in [
            ("Middlemarch, Part II", "Middlemarch, Part 2"),
            ("Middlemarch, Volume One", "Middlemarch, Vol. 1"),
            ("Middlemarch, Second Edition", "Middlemarch, 2nd ed."),
            ("Middlemarch, Part II", "Middlemarch Part II"),
        ] {
            assert!(titles_agree(a, b), "{a} / {b}");
        }
    }

    /// Titles differing in a number name two works, whatever word stands before it; the same
    /// number written two ways is one, and a number one title adds is left to the rest of the
    /// comparison.
    #[test]
    fn titles_differing_in_a_number_name_two_works() {
        for (a, b) in [
            (
                "Provincial Life in Middlemarch, Number 0",
                "Provincial Life in Middlemarch, Number 1",
            ),
            (
                "Provincial Life in Middlemarch, Lecture 3",
                "Provincial Life in Middlemarch, Lecture 4",
            ),
            (
                "Middlemarch Field Report 2019",
                "Middlemarch Field Report 2020",
            ),
            ("Middlemarch, Vol. II", "Middlemarch, Vol. III"),
            ("Middlemarch 3", "Middlemarch 4"),
        ] {
            assert!(
                numbers_differ(
                    &numbers_named(&search::normalize(a)),
                    &numbers_named(&search::normalize(b))
                ),
                "{a} / {b}"
            );
            for drop_subtitle in [false, true] {
                assert!(!titles_agree_as(a, b, drop_subtitle), "{a} / {b}");
                assert!(!titles_agree_as(b, a, drop_subtitle), "{b} / {a}");
            }
        }
        for (a, b) in [
            (
                "Provincial Life in Middlemarch, Volume II",
                "Provincial Life in Middlemarch, Volume 2",
            ),
            (
                "Provincial Life in Middlemarch, Number Three",
                "Provincial Life in Middlemarch, No. 3",
            ),
            (
                "Provincial Life in Middlemarch, Lecture 3",
                "Provincial life in Middlemarch: lecture 3",
            ),
        ] {
            assert!(titles_agree(a, b), "{a} / {b}");
        }
        for (a, b) in [
            ("I, Middlemarch", "Middlemarch 2"),
            ("Middlemarch 1871", "Middlemarch 1871, 2nd edition"),
            ("One Middlemarch", "Middlemarch 1"),
        ] {
            assert!(
                !numbers_differ(
                    &numbers_named(&search::normalize(a)),
                    &numbers_named(&search::normalize(b))
                ),
                "{a} / {b}"
            );
        }
    }

    /// Two items holding different DOIs, or different arXiv ids, are two works; one held in
    /// common, an arXiv DOI and its arXiv id among them, makes them one, and an item naming none
    /// of a scheme is no evidence either way.
    #[test]
    fn different_dois_or_arxiv_ids_are_different_works() {
        let ids = |list: &[(&'static str, &'static str)]| work_identifiers(list.iter().copied());
        let one = ids(&[("doi", "10.5555/many.1")]);
        assert!(works_differ(&one, &ids(&[("doi", "10.5555/many.2")])));
        assert!(works_differ(
            &ids(&[("arxiv", "2401.00041")]),
            &ids(&[("arxiv", "2401.00042")])
        ));
        assert!(!works_differ(&one, &one));
        assert!(!works_differ(&one, &ids(&[("arxiv", "2401.00041")])));
        assert!(!works_differ(&one, &ids(&[])));
        assert!(!works_differ(
            &ids(&[("doi", "10.48550/arxiv.2401.00041")]),
            &ids(&[("arxiv", "2401.00041"), ("doi", "10.5555/published.41")])
        ));
        assert!(!works_differ(
            &ids(&[("isbn", "9780316769488")]),
            &ids(&[("isbn", "9780141439549")])
        ));
    }

    /// Titles differing only in Unicode form, in diacritics or in compatibility characters
    /// agree, whichever side has which; a title differing in a letter still does not.
    #[test]
    fn titles_agree_whatever_their_unicode_form_or_diacritics() {
        let nfc = "Caf\u{e9} Society in Middlemarch";
        for other in [
            "Cafe\u{301} Society in Middlemarch",
            "Cafe Society in Middlemarch",
            "CAF\u{c9} SOCIETY IN MIDDLEMARCH",
            "\u{ff23}af\u{e9} Society in Middlemarch",
        ] {
            for drop_subtitle in [false, true] {
                assert!(titles_agree_as(nfc, other, drop_subtitle), "{other}");
                assert!(titles_agree_as(other, nfc, drop_subtitle), "{other}");
            }
        }
        assert!(titles_agree("Ad\u{e8}le, Part II", "Adele, Part 2"));
        assert!(!titles_agree(
            nfc,
            "Bulstrode\u{2019}s Bank and Its Failure"
        ));
        assert!(!titles_agree("Ad\u{e8}le, Part II", "Adele, Part III"));
    }

    /// Polytonic, monotonic and capital Greek forms of one title agree, final sigma and all, as
    /// Latin titles do across their diacritics; a title differing in a word still does not.
    #[test]
    fn greek_titles_agree_across_their_accents_and_case() {
        let polytonic = "\u{1f49} \u{39a}\u{3b1}\u{3c0}\u{3b5}\u{3c4}\u{1f70}\u{3bd} \
                         \u{39c}\u{3b9}\u{3c7}\u{3ac}\u{3bb}\u{3b7}\u{3c2}";
        for other in [
            // Monotonic.
            "\u{39f} \u{39a}\u{3b1}\u{3c0}\u{3b5}\u{3c4}\u{3ac}\u{3bd} \
             \u{39c}\u{3b9}\u{3c7}\u{3ac}\u{3bb}\u{3b7}\u{3c2}",
            // Capitals, the last a capital sigma.
            "\u{39f} \u{39a}\u{391}\u{3a0}\u{395}\u{3a4}\u{391}\u{39d} \
             \u{39c}\u{399}\u{3a7}\u{391}\u{39b}\u{397}\u{3a3}",
            // Unaccented, written with a medial sigma at the end.
            "\u{3bf} \u{3ba}\u{3b1}\u{3c0}\u{3b5}\u{3c4}\u{3b1}\u{3bd} \
             \u{3bc}\u{3b9}\u{3c7}\u{3b1}\u{3bb}\u{3b7}\u{3c3}",
        ] {
            for drop_subtitle in [false, true] {
                assert!(titles_agree_as(polytonic, other, drop_subtitle), "{other}");
                assert!(titles_agree_as(other, polytonic, drop_subtitle), "{other}");
            }
        }
        // The Odyssey and the Iliad.
        assert!(!titles_agree(
            "\u{1f48}\u{3b4}\u{3cd}\u{3c3}\u{3c3}\u{3b5}\u{3b9}\u{3b1}",
            "\u{1f38}\u{3bb}\u{3b9}\u{3ac}\u{3c2}"
        ));
    }

    /// Only the diacritics on Latin and Greek letters are dropped: a mark on a letter of another
    /// script makes another word there, so the two titles are two works.
    #[test]
    fn marks_off_latin_letters_make_another_word() {
        for (a, b) in [
            // Japanese dakuten: glass, crow.
            (
                "\u{30ac}\u{30e9}\u{30b9}\u{306e}\u{4eee}\u{9762}",
                "\u{30ab}\u{30e9}\u{30b9}\u{306e}\u{4eee}\u{9762}",
            ),
            // Japanese dakuten: rose, field.
            (
                "\u{3070}\u{3089}\u{7269}\u{8a9e}",
                "\u{306f}\u{3089}\u{7269}\u{8a9e}",
            ),
            // Hindi vowel sign: Kamala, Kamal.
            ("\u{915}\u{92e}\u{932}\u{93e}", "\u{915}\u{92e}\u{932}"),
            // Tamil vowel sign and virama: milk, many.
            ("\u{baa}\u{bbe}\u{bb2}\u{bcd}", "\u{baa}\u{bb2}"),
            // Russian short i, a breve on a Cyrillic letter: war, warrior.
            (
                "\u{412}\u{43e}\u{439}\u{43d}\u{430} \u{438} \u{43c}\u{438}\u{440}",
                "\u{412}\u{43e}\u{438}\u{43d}\u{430} \u{438} \u{43c}\u{438}\u{440}",
            ),
            // A mark ending a word or the title. Japanese dakuten: riddles of a key, of a
            // persimmon; blowfish, luck.
            (
                "\u{306a}\u{305e}\u{306a}\u{305e}\u{30fb}\u{304b}\u{304e}",
                "\u{306a}\u{305e}\u{306a}\u{305e}\u{30fb}\u{304b}\u{304d}",
            ),
            ("\u{3075}\u{3050}", "\u{3075}\u{304f}"),
            // Japanese handakuten before a comma: bread and pa, bread and ha.
            (
                "\u{30d1}\u{30f3}\u{3068}\u{30d1}\u{3001}\u{65c5}",
                "\u{30d1}\u{30f3}\u{3068}\u{30cf}\u{3001}\u{65c5}",
            ),
            // Tamil virama: tooth, many.
            ("\u{baa}\u{bb2}\u{bcd}", "\u{baa}\u{bb2}"),
            // Hindi virama: kamal written with it and without.
            ("\u{915}\u{92e}\u{932}\u{94d}", "\u{915}\u{92e}\u{932}"),
            // Hindi nukta: za, ja.
            (
                "\u{91c}\u{93c}\u{930}\u{93e} \u{938}\u{93e}",
                "\u{91c}\u{930}\u{93e} \u{938}\u{93e}",
            ),
            // Thai tone mark: chicken, the same letters without it.
            ("\u{e44}\u{e01}\u{e48}", "\u{e44}\u{e01}"),
            // Korean, one final consonant: spring, summer, river; spring, summer, persimmon.
            // Weighed as decomposed letters the two are near enough to agree.
            (
                "\u{bd04} \u{c5ec}\u{b984} \u{ac15}",
                "\u{bd04} \u{c5ec}\u{b984} \u{ac10}",
            ),
        ] {
            for drop_subtitle in [false, true] {
                assert!(!titles_agree_as(a, b, drop_subtitle), "{a} / {b}");
                assert!(!titles_agree_as(b, a, drop_subtitle), "{b} / {a}");
            }
        }
        for (a, b) in [
            (
                "Caf\u{e9} Society in Middlemarch",
                "Cafe Society in Middlemarch",
            ),
            (
                "Sch\u{f6}n und Gut in Middlemarch",
                "Schon und Gut in Middlemarch",
            ),
            // Vietnamese tones, two marks on one letter among them.
            ("B\u{e0} gi\u{e0} v\u{e0} bi\u{1ec3}n", "Ba gia va bien"),
            // One Cyrillic letter written whole or as a letter and its mark.
            (
                "\u{412}\u{43e}\u{439}\u{43d}\u{430} \u{438} \u{43c}\u{438}\u{440}",
                "\u{412}\u{43e}\u{438}\u{306}\u{43d}\u{430} \u{438} \u{43c}\u{438}\u{440}",
            ),
        ] {
            for drop_subtitle in [false, true] {
                assert!(titles_agree_as(a, b, drop_subtitle), "{a} / {b}");
                assert!(titles_agree_as(b, a, drop_subtitle), "{b} / {a}");
            }
        }
    }

    #[test]
    fn only_numerals_and_part_words_count_as_part_words() {
        for words in [
            &["part", "ii"][..],
            &["vol", "3"],
            &["2nd", "edition"],
            &["xiv"],
            &["book", "one"],
        ] {
            assert!(only_part_words(words), "{words:?}");
        }
        for words in [
            &["mid"][..],
            &["civil"],
            &["dim"],
            &["mix"],
            &["iiii"],
            &["part", "mild"],
        ] {
            assert!(!only_part_words(words), "{words:?}");
        }
        assert!(titles_agree("Middlemarch", "Middlemarch: Mid"));
        assert!(!titles_agree("Middlemarch", "Middlemarch: XIV"));
        assert_eq!(roman("xiv"), Some(14));
        assert_eq!(roman("ic"), None);
        assert_eq!(number_of("mix"), None, "1009 is past any part's number");
    }

    #[test]
    fn a_file_is_the_holding_book_by_its_title_or_by_a_declared_confirmed_identifier() {
        let found = |found_in| FoundIdentifier {
            scheme: "doi",
            value: "10.5555/own.1".into(),
            found_in,
        };
        let titled = ["Middlemarch".to_string()];
        let (declared, read) = (found(FoundIn::Xmp), found(FoundIn::FirstPage));
        assert!(file_is_holder(&read, &titled, "pdf", Some("Middlemarch")));
        assert!(!file_is_holder(&declared, &titled, "user", Some("Romola")));
        assert!(!file_is_holder(
            &declared,
            &titled,
            "arxiv-relation",
            Some("Middlemarch")
        ));
        assert!(file_is_holder(&declared, &[], "user", Some("Romola")));
        assert!(file_is_holder(&declared, &[], "crossref", None));
        assert!(!file_is_holder(&declared, &[], "pdf", Some("Romola")));
        assert!(!file_is_holder(&declared, &[], "epub", Some("Romola")));
        assert!(!file_is_holder(&read, &[], "user", Some("Romola")));
    }

    #[test]
    fn a_suggestion_keeps_the_whole_record() {
        let r = ItemRecord::of(
            ProviderId::Crossref,
            "doi:10.5555/x".into(),
            Book {
                title: Some("Middlemarch".into()),
                authors: vec!["George Eliot".into()],
                kind: Some("paper".into()),
                ..Default::default()
            },
            vec![("volume".into(), "12".into())],
            vec![("doi".into(), "10.5555/x".into())],
        )
        .with_related(vec![("arxiv".into(), "2401.00001".into())]);
        let kept = ItemSuggestion {
            id: 1,
            book_id: 1,
            provider: "crossref".into(),
            key: r.key.clone(),
            record: encode(&r).unwrap(),
            found_at: 0,
        };
        let back = decode(&kept).unwrap();
        assert_eq!(back.book.title, r.book.title);
        assert_eq!(back.book.authors, r.book.authors);
        assert_eq!(back.fields, r.fields);
        assert_eq!(back.identifiers, r.identifiers);
        assert_eq!(back.related, r.related);
        assert_eq!(back.claims, r.claims);
        let newer = ItemSuggestion {
            provider: "somewhere-new".into(),
            ..kept
        };
        assert!(matches!(decode(&newer), Err(EngineError::InvalidInput(_))));
    }
}
