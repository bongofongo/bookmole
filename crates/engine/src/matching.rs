//! Decides whether a book arriving from elsewhere is one already held.
//! The single matcher for every import path; nothing else in the engine may use `strsim` for this.
//! A match needs a shared title word; disagreeing authors, volumes or numbers veto it outright,
//! as do words of each title's own that outweigh the words they share.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use strsim::jaro_winkler;

use crate::book::Book;
use crate::search::normalize;
use crate::volumes::Volumes;

/// At or above this a match is linked without asking. A const, not config: it defines "same book".
pub(crate) const AUTO_MATCH: f64 = 0.85;

/// Below this a match is noise; the band up to `AUTO_MATCH` is offered as a candidate.
pub(crate) const CANDIDATE_MIN: f64 = 0.60;

/// Share of the title score from character shape; the rest is shared words.
const TITLE_WEIGHT: f64 = 0.65;

// A title sharing no word cannot auto-match (`Prepared::words` relies on this).
const _: () = assert!(TITLE_WEIGHT < AUTO_MATCH);

/// Titles sharing no word differ unless near-identical (a typo of a one-word title).
/// `Middlemarch`/`Middlesex` scores 0.84 and must not pass.
const TYPO_ONLY: f64 = 0.90;

/// Words of two titles this alike are one word spelt two ways (`grey`/`gray` 0.87,
/// `colour`/`color` 0.97), not two words (`Lydgate`/`Bulstrode` 0.59, `Floss`/`Thames` 0.46).
const SPELT_ALIKE: f64 = 0.80;

// Titles whose own words outweigh their shared ones have a word-share of at most a half, so the
// veto on them only ever takes away a candidate: such a pair never reached an auto match.
const _: () = assert!(TITLE_WEIGHT + (1.0 - TITLE_WEIGHT) * 0.5 < AUTO_MATCH);

/// Authors sharing no name agree only if the strings nearly match. Kept high: character
/// scores cannot separate `J.R.R. Tolkien`/`John Ronald Reuel Tolkien` from unrelated names.
const AUTHOR_AGREE: f64 = 0.85;

/// Minimum length, in characters, of a shared name token, so a bare initial is not agreement.
const NAME_TOKEN_MIN: usize = 3;

/// Kept deliberately short: a general stopword list would strip words that are titles.
const STOPWORDS: &[&str] = &[
    "the", "a", "an", "of", "and", "or", "in", "on", "to", "for", "from", "with", "at", "by", "is",
];

pub(crate) struct Query<'a> {
    pub title: Option<&'a str>,
    pub authors: &'a [String],
}

impl<'a> Query<'a> {
    pub(crate) fn new(title: Option<&'a str>, authors: &'a [String]) -> Self {
        Self { title, authors }
    }
}

pub(crate) struct Verdict {
    pub score: f64,
    /// Whether this may be linked without asking; the author veto can withhold it.
    pub can_auto: bool,
}

pub(crate) struct Prepared {
    norm: String,
    tokens: BTreeSet<String>,
    authors: Vec<String>,
    volumes: Volumes,
    numbers: BTreeSet<u32>,
}

/// What a title is weighed by besides its characters, read off its normalized form.
struct Marks<'a> {
    tokens: &'a BTreeSet<String>,
    volumes: &'a Volumes,
    numbers: &'a BTreeSet<u32>,
}

impl Prepared {
    /// `None` for an empty title, which matches nothing.
    pub(crate) fn new(q: &Query<'_>) -> Option<Self> {
        let norm = normalize(q.title?);
        if norm.is_empty() {
            return None;
        }
        Some(Self {
            tokens: content_tokens(&norm),
            volumes: Volumes::of(&norm),
            numbers: crate::identify::numbers_named(&norm),
            norm,
            authors: q.authors.iter().map(|a| author_key(a)).collect(),
        })
    }

    /// `None` when the book is not a candidate at all: no shared word, or a different author.
    pub(crate) fn compare(&self, book: &Book) -> Option<Verdict> {
        let have = normalize(book.title.as_deref().unwrap_or(""));
        if have.is_empty() {
            return None;
        }
        let authors: Vec<String> = book.authors.iter().map(|a| author_key(a)).collect();
        let marks = Marks {
            tokens: &content_tokens(&have),
            volumes: &Volumes::of(&have),
            numbers: &crate::identify::numbers_named(&have),
        };
        self.verdict(&have, &marks, &authors)
    }

    pub(crate) fn compare_prepared(&self, other: &Prepared) -> Option<Verdict> {
        let marks = Marks {
            tokens: &other.tokens,
            volumes: &other.volumes,
            numbers: &other.numbers,
        };
        self.verdict(&other.norm, &marks, &other.authors)
    }

    /// The content words. An auto match shares one: with none, the score is at most
    /// [`TITLE_WEIGHT`], below [`AUTO_MATCH`].
    pub(crate) fn words(&self) -> impl Iterator<Item = &str> {
        self.tokens.iter().map(String::as_str)
    }

    /// Volumes and numbers are read off the normalized title on both sides so both compare paths
    /// agree.
    fn verdict(&self, have: &str, marks: &Marks<'_>, authors: &[String]) -> Option<Verdict> {
        let theirs = marks.tokens;
        let chars = jaro_winkler(&self.norm, have);
        let shared = self.tokens.intersection(theirs).count();
        if shared == 0 && chars < TYPO_ONLY {
            return None;
        }
        let dice = if self.tokens.is_empty() || theirs.is_empty() {
            0.0
        } else {
            2.0 * shared as f64 / (self.tokens.len() + theirs.len()) as f64
        };

        if authors_disagree(&self.authors, authors) {
            return None;
        }
        if self.volumes.differ(marks.volumes)
            || crate::identify::numbers_differ(&self.numbers, marks.numbers)
        {
            return None;
        }
        if shared > 0 && own_words_outweigh((&self.norm, &self.tokens), (have, theirs), shared) {
            return None;
        }

        let score = TITLE_WEIGHT * chars + (1.0 - TITLE_WEIGHT) * dice;
        Some(Verdict {
            score,
            can_auto: score >= AUTO_MATCH,
        })
    }
}

/// The books of a library prepared for matching once, and found by their title words, so that a
/// match costs no reading or preparing of the books it passes over. It finds every book whose
/// verdict scores at least [`CANDIDATE_MIN`]: those sharing a title word, through the words; and
/// those sharing none, whose titles must be near-identical strings, through their lengths and a
/// bound on Jaro-Winkler that only lengths and letters decide.
#[derive(Default)]
pub(crate) struct TitleIndex {
    books: HashMap<i64, Indexed>,
    by_word: HashMap<String, BTreeSet<i64>>,
    by_length: BTreeMap<usize, BTreeSet<i64>>,
}

struct Indexed {
    prepared: Prepared,
    chars: usize,
    /// The title's characters, sorted, each with its count.
    letters: Vec<(char, usize)>,
}

fn letters_of(text: &str) -> Vec<(char, usize)> {
    let mut all: Vec<char> = text.chars().collect();
    all.sort_unstable();
    let mut out: Vec<(char, usize)> = Vec::new();
    for c in all {
        match out.last_mut() {
            Some((last, n)) if *last == c => *n += 1,
            _ => out.push((c, 1)),
        }
    }
    out
}

/// How many characters two titles have in common, counted with repeats: Jaro matches no more.
fn common_letters(a: &[(char, usize)], b: &[(char, usize)]) -> usize {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                n += a[i].1.min(b[j].1);
                i += 1;
                j += 1;
            }
        }
    }
    n
}

/// The most Jaro-Winkler gives two titles of `a` and `b` characters with `common` in common:
/// Jaro is at most `(m/a + m/b + 1) / 3` with `m <= common`, and a shared prefix raises it to
/// `0.6 * jaro + 0.4` at most.
fn jaro_winkler_bound(a: usize, b: usize, common: usize) -> f64 {
    if a == 0 || b == 0 {
        return 0.0;
    }
    let m = common as f64;
    let jaro = ((m / a as f64 + m / b as f64 + 1.0) / 3.0).min(1.0);
    0.6 * jaro + 0.4
}

/// Below `floor` by more than rounding: a verdict needing `floor` cannot be reached.
fn short_of(bound: f64, floor: f64) -> bool {
    bound < floor - 1e-9
}

impl TitleIndex {
    /// Adds the book `id`, or prepares it again where its title or authors changed.
    pub(crate) fn note(&mut self, id: i64, title: Option<&str>, authors: &[String]) {
        self.forget(id);
        let Some(prepared) = Prepared::new(&Query::new(title, authors)) else {
            return;
        };
        for word in &prepared.tokens {
            self.by_word.entry(word.clone()).or_default().insert(id);
        }
        let chars = prepared.norm.chars().count();
        self.by_length.entry(chars).or_default().insert(id);
        let letters = letters_of(&prepared.norm);
        self.books.insert(
            id,
            Indexed {
                prepared,
                chars,
                letters,
            },
        );
    }

    pub(crate) fn forget(&mut self, id: i64) {
        let Some(gone) = self.books.remove(&id) else {
            return;
        };
        for word in &gone.prepared.tokens {
            if let Some(ids) = self.by_word.get_mut(word) {
                ids.remove(&id);
                if ids.is_empty() {
                    self.by_word.remove(word);
                }
            }
        }
        if let Some(ids) = self.by_length.get_mut(&gone.chars) {
            ids.remove(&id);
            if ids.is_empty() {
                self.by_length.remove(&gone.chars);
            }
        }
    }

    /// The books whose verdict on `query` scores at least [`CANDIDATE_MIN`], best first, ties
    /// by id: what [`Prepared::compare`] over every book gives, less the books scoring below
    /// it, which no caller links or offers.
    pub(crate) fn matches(&self, query: &Query<'_>) -> Vec<(i64, Verdict)> {
        let Some(q) = Prepared::new(query) else {
            return Vec::new();
        };
        let (q_chars, q_letters) = (q.norm.chars().count(), letters_of(&q.norm));
        let mut sharing: BTreeSet<i64> = BTreeSet::new();
        for word in &q.tokens {
            if let Some(ids) = self.by_word.get(word) {
                sharing.extend(ids);
            }
        }
        let mut found: Vec<(i64, Verdict)> = Vec::new();
        let mut weigh = |id: i64, book: &Indexed, floor: f64| {
            if authors_disagree(&q.authors, &book.prepared.authors) {
                return;
            }
            let common = common_letters(&q_letters, &book.letters);
            if short_of(jaro_winkler_bound(q_chars, book.chars, common), floor) {
                return;
            }
            if let Some(v) = q.compare_prepared(&book.prepared)
                && v.score >= CANDIDATE_MIN
            {
                found.push((id, v));
            }
        };
        for &id in &sharing {
            if let Some(book) = self.books.get(&id) {
                let shared = q.tokens.intersection(&book.prepared.tokens).count();
                let dice =
                    2.0 * shared as f64 / (q.tokens.len() + book.prepared.tokens.len()) as f64;
                weigh(
                    id,
                    book,
                    (CANDIDATE_MIN - (1.0 - TITLE_WEIGHT) * dice) / TITLE_WEIGHT,
                );
            }
        }
        // Sharing no word, a title is a candidate only as a near-identical string, which a
        // length far from the query's cannot be.
        let floor = TYPO_ONLY.max(CANDIDATE_MIN / TITLE_WEIGHT);
        let reach = |n: usize| !short_of(jaro_winkler_bound(q_chars, n, q_chars.min(n)), floor);
        let mut lo = q_chars;
        while lo > 1 && reach(lo - 1) {
            lo -= 1;
        }
        let mut hi = q_chars;
        while reach(hi + 1) {
            hi += 1;
        }
        for ids in self.by_length.range(lo..=hi).map(|(_, ids)| ids) {
            for &id in ids {
                if !sharing.contains(&id)
                    && let Some(book) = self.books.get(&id)
                {
                    weigh(id, book, floor);
                }
            }
        }
        found.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then(a.0.cmp(&b.0)));
        found
    }
}

/// The title blend over two already-normalized titles, with no veto and no `None`.
pub(crate) fn title_similarity(a: &str, b: &str) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let chars = jaro_winkler(a, b);
    let (ta, tb) = (content_tokens(a), content_tokens(b));
    let shared = ta.intersection(&tb).count();
    let dice = if ta.is_empty() || tb.is_empty() {
        0.0
    } else {
        2.0 * shared as f64 / (ta.len() + tb.len()) as f64
    };
    TITLE_WEIGHT * chars + (1.0 - TITLE_WEIGHT) * dice
}

/// Whether each of two titles, given normalized with their content words, has words of its own
/// at least as many as the `shared` ones, and its own are not the other's spelt otherwise: then
/// they share a word, not a work (`Lydgate Ledger`, `Bulstrode Ledger`), the word each has alone
/// being what names it. A title that is the other with words added is not this; it may be the
/// other with its subtitle.
fn own_words_outweigh(
    a: (&str, &BTreeSet<String>),
    b: (&str, &BTreeSet<String>),
    shared: usize,
) -> bool {
    // In title order, each once.
    let own = |(norm, mine): (&str, &BTreeSet<String>), other: &BTreeSet<String>| {
        let mut out: Vec<&str> = Vec::new();
        for w in norm.split_whitespace() {
            if mine.contains(w) && !other.contains(w) && !out.contains(&w) {
                out.push(w);
            }
        }
        out.concat()
    };
    let (own_a, own_b) = (own(a, b.1), own(b, a.1));
    let count = |(_, mine): (&str, &BTreeSet<String>), other: &BTreeSet<String>| {
        mine.difference(other).count()
    };
    count(a, b.1) >= shared
        && count(b, a.1) >= shared
        && jaro_winkler(&own_a, &own_b).max(jaro_winkler(&own_b, &own_a)) < SPELT_ALIKE
}

/// Falls back to every word when the title is all stopwords (`The End` must match itself).
fn content_tokens(normalized: &str) -> BTreeSet<String> {
    let all: BTreeSet<String> = normalized.split_whitespace().map(str::to_string).collect();
    let content: BTreeSet<String> = all
        .iter()
        .filter(|w| !STOPWORDS.contains(&w.as_str()))
        .cloned()
        .collect();
    if content.is_empty() { all } else { content }
}

/// Author name as sorted tokens, so `George Eliot` and `Eliot, George` agree.
/// Not `search::normalize`: that drops a leading article and would eat an initial `A.`.
fn author_key(name: &str) -> String {
    let mut tokens: Vec<String> = name
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect();
    tokens.sort();
    tokens.join(" ")
}

/// Whether two author lists are certainly different people. A veto only: empty on either
/// side is not disagreement, and "same person" is not decidable here.
fn authors_disagree(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    !a.iter().any(|x| b.iter().any(|y| one_author_agrees(x, y)))
}

fn one_author_agrees(x: &str, y: &str) -> bool {
    let xs: BTreeSet<&str> = x.split_whitespace().collect();
    let shared = y
        .split_whitespace()
        .any(|w| w.chars().count() >= NAME_TOKEN_MIN && xs.contains(w));
    shared || jaro_winkler(x, y) >= AUTHOR_AGREE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(title: &str, authors: &[&str]) -> Book {
        Book {
            title: Some(title.into()),
            authors: authors.iter().map(|a| (*a).to_string()).collect(),
            ..Default::default()
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Drop,
        Band,
        Auto,
    }

    fn outcome(q: (&str, &[&str]), b: (&str, &[&str])) -> Outcome {
        let authors: Vec<String> = q.1.iter().map(|a| (*a).to_string()).collect();
        let query = Query::new(Some(q.0), &authors);
        match Prepared::new(&query).and_then(|p| p.compare(&book(b.0, b.1))) {
            None => Outcome::Drop,
            Some(v) if v.can_auto => Outcome::Auto,
            Some(v) if v.score >= CANDIDATE_MIN => Outcome::Band,
            Some(_) => Outcome::Drop,
        }
    }

    #[test]
    fn unrelated_works_are_not_offered_and_variants_still_are() {
        let none: &[&str] = &[];
        let cases: &[(&str, &str, Outcome)] = &[
            ("Middlemarch", "Middlesex", Outcome::Drop),
            ("Kafka on the Shore", "Klara and the Sun", Outcome::Drop),
            (
                "The Left Hand of Darkness",
                "The Lathe of Heaven",
                Outcome::Drop,
            ),
            ("The Sea, The Sea", "The Selfish Gene", Outcome::Drop),
            ("Blood Meridian", "Blindness", Outcome::Drop),
            (
                "Middlemarch",
                "Middlemarch: A Study of Provincial Life",
                Outcome::Band,
            ),
            (
                "Station Eleven",
                "Station Eleven: A Novel of Survival and the Travelling Symphony",
                Outcome::Band,
            ),
            (
                "Sapiens: A Brief History of Humankind",
                "Sapiens",
                Outcome::Band,
            ),
            // Same author and series, different book: must not auto-link.
            ("Dune", "Dune Messiah", Outcome::Band),
            ("Slaughterhouse-Five", "Slaughterhouse Five", Outcome::Auto),
            ("Neuromancer", "neuromancer", Outcome::Auto),
            ("The Dispossessed", "Dispossessed", Outcome::Auto),
        ];
        for (a, b, want) in cases {
            assert_eq!(outcome((a, none), (b, none)), *want, "{a:?} against {b:?}");
        }
    }

    #[test]
    fn two_volumes_of_a_set_are_two_books_and_two_editions_are_one() {
        let poe: &[&str] = &["Edgar Allan Poe"];
        let xen: &[&str] = &["Xenophon"];
        let goethe: &[&str] = &["Johann Wolfgang von Goethe"];
        let austen: &[&str] = &["Jane Austen"];
        assert_eq!(
            outcome(
                ("The Works of Edgar Allan Poe — Volume 2", poe),
                ("The Works of Edgar Allan Poe — Volume 1", poe)
            ),
            Outcome::Drop
        );
        assert_eq!(
            outcome(
                ("Κύρου Ανάβασις Τόμος 2", xen),
                ("Κύρου Ανάβασις Τόμος 1", xen)
            ),
            Outcome::Drop
        );
        assert_eq!(
            outcome(
                ("Faust: Eine Tragödie [erster Teil]", goethe),
                ("Faust: Der Tragödie erster Teil", goethe)
            ),
            Outcome::Auto
        );
        assert_eq!(
            outcome(
                ("Pride and Prejudice", austen),
                ("Pride and Prejudice", austen)
            ),
            Outcome::Auto
        );
        let none: &[&str] = &[];
        assert_eq!(
            outcome(
                ("Harry Potter and the Philosopher's Stone", none),
                (
                    "Harry Potter and the Philosopher's Stone (Harry Potter, Book 1)",
                    none
                )
            ),
            Outcome::Auto
        );
        assert_eq!(
            outcome(
                ("Les misérables, Tome I: Fantine", none),
                ("Les misérables Tome 1: Fantine", none)
            ),
            Outcome::Auto
        );
    }

    #[test]
    fn a_near_identical_string_survives_sharing_no_whole_word() {
        let none: &[&str] = &[];
        assert_ne!(
            outcome(("Neuromancer", none), ("Neuromacer", none)),
            Outcome::Drop
        );
    }

    #[test]
    fn an_author_who_is_somebody_else_ends_it() {
        assert_eq!(
            outcome(
                ("The Art of War", &["Sun Tzu"]),
                ("The Art of Racing in the Rain", &["Garth Stein"])
            ),
            Outcome::Drop
        );
        assert_eq!(
            outcome(
                ("Middlemarch", &["George Eliot"]),
                ("Middlemarch", &["Someone Else Entirely"])
            ),
            Outcome::Drop,
            "0.69 as strings — jaro-winkler's floor is no lower on names than on titles, \
             which is why a shared *name* and not a character score is what agrees"
        );
        assert_ne!(
            outcome(
                ("Good Omens", &["Terry Pratchett", "Neil Gaiman"]),
                ("Good Omens", &["Neil Gaiman"])
            ),
            Outcome::Drop
        );
        let none: &[&str] = &[];
        assert_eq!(
            outcome(
                ("The Art of War", none),
                ("The Art of War: Complete Texts", none)
            ),
            Outcome::Band
        );
        assert_eq!(
            outcome(
                ("The Art of War", &["Sun Tzu"]),
                ("The Art of War: Complete Texts", &["Garth Stein"])
            ),
            Outcome::Drop
        );
    }

    /// Titles each with a word of its own, as many as they share, share a word and not a work:
    /// the word each has alone is what names it. Not an auto match before, it is no longer
    /// offered either. A word spelt two ways is still one word, and a title with words added is
    /// still offered.
    #[test]
    fn a_word_each_title_has_alone_is_not_noise() {
        let none: &[&str] = &[];
        let cases: &[(&str, &str, Outcome)] = &[
            ("Lydgate Ledger", "Bulstrode Ledger", Outcome::Drop),
            (
                "The Art of War",
                "The Art of Racing in the Rain",
                Outcome::Drop,
            ),
            (
                "The Mill on the Floss",
                "The Mill on the Thames",
                Outcome::Drop,
            ),
            (
                "Harry Potter and the Chamber of Secrets",
                "Harry Potter and the Prisoner of Azkaban",
                Outcome::Drop,
            ),
            ("The Grey King", "The Gray King", Outcome::Band),
            ("Lydgate Ledger", "Lydgate Ledgers", Outcome::Band),
            ("Ledger", "Lydgate Ledger", Outcome::Band),
            (
                "Provincial Life in Lydgate",
                "Provincial Life in Bulstrode",
                Outcome::Band,
            ),
        ];
        for (a, b, want) in cases {
            assert_eq!(outcome((a, none), (b, none)), *want, "{a:?} against {b:?}");
            assert_eq!(outcome((b, none), (a, none)), *want, "{b:?} against {a:?}");
        }
    }

    /// Titles differing in a number are two works, whatever word stands before it; one number
    /// written two ways is one.
    #[test]
    fn titles_differing_in_a_number_never_match() {
        let none: &[&str] = &[];
        let cases: &[(&str, &str, Outcome)] = &[
            (
                "Provincial Life in Middlemarch, Number 0",
                "Provincial Life in Middlemarch, Number 1",
                Outcome::Drop,
            ),
            (
                "Provincial Life in Middlemarch, Lecture 3",
                "Provincial Life in Middlemarch, Lecture 4",
                Outcome::Drop,
            ),
            (
                "Provincial Life in Middlemarch, 2nd edition",
                "Provincial Life in Middlemarch, 3rd edition",
                Outcome::Drop,
            ),
            (
                "Provincial Life in Middlemarch, Volume II",
                "Provincial Life in Middlemarch, Volume 2",
                Outcome::Auto,
            ),
            (
                "Provincial Life in Middlemarch, Number Three",
                "Provincial Life in Middlemarch, No. 3",
                Outcome::Band,
            ),
        ];
        for (a, b, want) in cases {
            assert_eq!(outcome((a, none), (b, none)), *want, "{a:?} against {b:?}");
            assert_eq!(outcome((b, none), (a, none)), *want, "{b:?} against {a:?}");
        }
    }

    #[test]
    fn the_same_author_written_both_ways_is_one_person() {
        assert_eq!(
            outcome(
                ("Middlemarch", &["George Eliot"]),
                ("Middlemarch", &["Eliot, George"])
            ),
            Outcome::Auto
        );
        assert_eq!(
            outcome(
                ("The Hobbit", &["J.R.R. Tolkien"]),
                ("The Hobbit", &["John Ronald Reuel Tolkien"])
            ),
            Outcome::Auto
        );
        assert_eq!(
            outcome(
                ("The Dispossessed", &["Ursula K. Le Guin"]),
                ("The Dispossessed", &["Ursula Le Guin"])
            ),
            Outcome::Auto
        );
    }

    #[test]
    fn a_title_of_nothing_but_stopwords_matches_itself() {
        let none: &[&str] = &[];
        assert_eq!(outcome(("The End", none), ("The End", none)), Outcome::Auto);
        assert_eq!(outcome(("It", none), ("It", none)), Outcome::Auto);
    }

    #[test]
    fn an_empty_query_prepares_to_nothing() {
        assert!(Prepared::new(&Query::new(None, &[])).is_none());
        assert!(Prepared::new(&Query::new(Some("   "), &[])).is_none());
        assert!(Prepared::new(&Query::new(Some("!!!"), &[])).is_none());
    }

    #[test]
    fn the_index_finds_typos_split_words_and_stopword_titles_and_forgets() {
        let books: Vec<(String, Vec<String>)> = [
            ("Middlemarch", "George Eliot"),
            ("Midlemarch", "George Eliot"),
            ("Middle march", "George Eliot"),
            ("Middlemarch, Volume 2", "George Eliot"),
            ("The End", ""),
            ("The Ends", ""),
            ("Provincial Life in Middlemarch", "Dorothea Brooke"),
            ("Provincial Life in Midlemarch", "Celia Brooke"),
            ("Sketches of Rome", "Will Ladislaw"),
        ]
        .into_iter()
        .map(|(t, a)| {
            let authors = if a.is_empty() {
                vec![]
            } else {
                vec![a.to_string()]
            };
            (t.to_string(), authors)
        })
        .collect();
        for (q, a) in [
            ("Middlemarch", vec!["Eliot, George".to_string()]),
            ("Middlemarch", vec![]),
            ("The End", vec![]),
            ("Provincial Life in Middlemarch", vec!["Brooke".to_string()]),
            ("Lowick", vec![]),
        ] {
            let query = Query::new(Some(q), &a);
            let found = props::indexed(&books, &query);
            assert_eq!(found, props::every_book(&books, &query), "{q}");
        }
        let near = Query::new(Some("Middlemarch"), &[]);
        assert!(props::indexed(&books, &near).iter().any(|(id, _)| *id == 1));

        let mut index = TitleIndex::default();
        index.note(1, Some("Middlemarch"), &[]);
        index.note(1, Some("Sketches of Rome"), &[]);
        assert!(index.matches(&near).is_empty());
        index.note(2, Some("Middlemarch"), &[]);
        index.forget(2);
        assert!(index.matches(&near).is_empty());
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        fn title() -> impl Strategy<Value = String> {
            "[a-zA-Z ]{1,40}"
        }

        /// What comparing `query` with every book gives, less what scores below the band, best
        /// first, ties by id.
        pub(super) fn every_book(
            books: &[(String, Vec<String>)],
            query: &Query<'_>,
        ) -> Vec<(i64, f64)> {
            let Some(p) = Prepared::new(query) else {
                return Vec::new();
            };
            let mut all: Vec<(i64, f64)> = books
                .iter()
                .enumerate()
                .filter_map(|(id, (t, a))| {
                    let b = Book {
                        title: Some(t.clone()),
                        authors: a.clone(),
                        ..Default::default()
                    };
                    let v = p.compare(&b)?;
                    (v.score >= CANDIDATE_MIN).then_some((id as i64, v.score))
                })
                .collect();
            all.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            all
        }

        pub(super) fn indexed(
            books: &[(String, Vec<String>)],
            query: &Query<'_>,
        ) -> Vec<(i64, f64)> {
            let mut index = TitleIndex::default();
            for (id, (t, a)) in books.iter().enumerate() {
                index.note(id as i64, Some(t), a);
            }
            index
                .matches(query)
                .into_iter()
                .map(|(id, v)| (id, v.score))
                .collect()
        }

        proptest! {
            #[test]
            fn the_index_finds_what_comparing_every_book_finds(
                q in "[a-e ]{1,16}",
                qa in proptest::collection::vec("[a-c ]{1,6}", 0..2),
                others in proptest::collection::vec(
                    ("[a-e ]{1,16}", proptest::collection::vec("[a-c ]{1,6}", 0..2)), 0..24),
                typos in proptest::collection::vec((0usize..16, "[a-e ]", "[a-c ]{0,6}"), 0..8),
            ) {
                let mut books = others;
                for (at, c, author) in typos {
                    let mut t: Vec<char> = q.chars().collect();
                    let at = at % t.len();
                    t[at] = c.chars().next().unwrap();
                    books.push((t.into_iter().collect(), vec![author]));
                }
                let query = Query::new(Some(&q), &qa);
                prop_assert_eq!(indexed(&books, &query), every_book(&books, &query));
            }

            #[test]
            fn a_title_matches_itself_exactly(t in title()) {
                let authors: Vec<String> = Vec::new();
                let q = Query::new(Some(&t), &authors);
                if let Some(p) = Prepared::new(&q) {
                    let v = p.compare(&book(&t, &[])).expect("a book is not a coincidence");
                    prop_assert!((v.score - 1.0).abs() < 1e-9, "{}", v.score);
                    prop_assert!(v.can_auto);
                }
            }

            #[test]
            fn the_score_is_always_a_fraction(a in title(), b in title()) {
                let authors: Vec<String> = Vec::new();
                let q = Query::new(Some(&a), &authors);
                if let Some(p) = Prepared::new(&q)
                    && let Some(v) = p.compare(&book(&b, &[])) {
                    prop_assert!(v.score.is_finite());
                    prop_assert!((0.0..=1.0).contains(&v.score), "{}", v.score);
                    prop_assert_eq!(v.can_auto, v.score >= AUTO_MATCH);
                }
            }

            #[test]
            fn prepared_and_raw_comparisons_agree(
                a in title(),
                b in title(),
                qa in proptest::collection::vec("[A-Za-z. ,]{0,16}", 0..3),
                ba in proptest::collection::vec("[A-Za-z. ,]{0,16}", 0..3),
            ) {
                let book = Book {
                    title: Some(b.clone()),
                    authors: ba.clone(),
                    ..Default::default()
                };
                let q = Prepared::new(&Query::new(Some(&a), &qa));
                let other = Prepared::new(&Query::new(Some(&b), &ba));
                let raw = q.as_ref().and_then(|p| p.compare(&book)).map(|v| (v.score, v.can_auto));
                let prepared = match (&q, &other) {
                    (Some(p), Some(o)) => p.compare_prepared(o).map(|v| (v.score, v.can_auto)),
                    _ => None,
                };
                prop_assert_eq!(raw, prepared);
            }

            #[test]
            fn different_volumes_never_match(
                t in "[a-zA-Z]{3,12}( [a-zA-Z]{3,12}){0,4}",
                n in 1u32..=40,
                m in 1u32..=40,
            ) {
                prop_assume!(crate::volumes::Volumes::of(&t) == Default::default());
                let a = format!("{t} Volume {n}");
                let b = format!("{t} Volume {m}");
                let authors: Vec<String> = Vec::new();
                let v = Prepared::new(&Query::new(Some(&a), &authors))
                    .and_then(|p| p.compare(&book(&b, &[])));
                if n == m {
                    prop_assert!(v.is_some_and(|v| v.can_auto), "{a} / {b}");
                } else {
                    prop_assert!(v.is_none(), "{a} / {b}");
                }
            }

            #[test]
            fn the_comparison_is_symmetric(a in title(), b in title()) {
                let authors: Vec<String> = Vec::new();
                let forward = Prepared::new(&Query::new(Some(&a), &authors))
                    .and_then(|p| p.compare(&book(&b, &[])).map(|v| v.score));
                let back = Prepared::new(&Query::new(Some(&b), &authors))
                    .and_then(|p| p.compare(&book(&a, &[])).map(|v| v.score));
                match (forward, back) {
                    (Some(x), Some(y)) => prop_assert!((x - y).abs() < 1e-9, "{x} vs {y}"),
                    (None, None) => {}
                    (x, y) => prop_assert!(false, "one side dropped it: {x:?} vs {y:?}"),
                }
            }
        }
    }
}
