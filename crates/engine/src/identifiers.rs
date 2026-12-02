//! Identifiers of an item other than its ISBN, by scheme. Each scheme says how its identifiers are
//! written once normalised, so one identifier is one stored value however it was typed, and
//! whether two items holding the same one are one item. ISBNs are not here: they stay on the
//! book's own columns and go through [`crate::normalize_isbn`].

/// One scheme of identifiers.
#[derive(Debug, Clone, Copy)]
pub struct Scheme {
    pub name: &'static str,
    /// The identifier as stored, or `None` when the text is not one of this scheme.
    pub normalise: fn(&str) -> Option<String>,
    /// Whether two live items holding the same identifier of this scheme are made one.
    pub joins: bool,
}

pub const SCHEMES: &[Scheme] = &[
    Scheme {
        name: "doi",
        normalise: normalise_doi,
        joins: true,
    },
    Scheme {
        name: "arxiv",
        normalise: normalise_arxiv,
        joins: true,
    },
];

/// The longest DOI accepted, in bytes after normalising.
pub const MAX_DOI_LEN: usize = 256;

/// The longest text looked at as an arXiv id, in bytes, before normalising.
const MAX_ARXIV_INPUT: usize = 128;

/// The registrant of the DOIs arXiv assigns to its own papers.
const ARXIV_DOI_PREFIX: &str = "10.48550/arxiv.";

pub fn scheme(name: &str) -> Option<&'static Scheme> {
    SCHEMES.iter().find(|s| s.name == name)
}

/// The names of the schemes whose identifiers make two items one.
pub fn joining() -> impl Iterator<Item = &'static str> {
    SCHEMES.iter().filter(|s| s.joins).map(|s| s.name)
}

/// `value` normalised by the scheme `name`; `None` for an unknown scheme or a value that is not
/// one of it.
pub fn normalise(name: &str, value: &str) -> Option<String> {
    scheme(name).and_then(|s| (s.normalise)(value))
}

/// The other identifiers an identifier is, normalised: an arXiv DOI is also its arXiv id.
pub fn implied(name: &str, value: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if name == "doi"
        && let Some(doi) = normalise_doi(value)
        && let Some(id) = doi.strip_prefix(ARXIV_DOI_PREFIX)
        && let Some(arxiv) = normalise_arxiv(id)
    {
        out.push(("arxiv", arxiv));
    }
    out
}

/// The scheme and normalised value of free text that is exactly one identifier: a DOI, an arXiv
/// id or an ISBN (scheme `isbn`, through [`crate::normalize_isbn`]).
pub fn classify(text: &str) -> Option<(&'static str, String)> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return None;
    }
    SCHEMES
        .iter()
        .find_map(|s| (s.normalise)(text).map(|v| (s.name, v)))
        .or_else(|| crate::normalize_isbn(text).map(|v| ("isbn", v)))
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// A DOI, lowercase, without a resolver or `doi:` in front: `10.<registrant>/<suffix>`. The
/// suffix is printable ASCII, which every registered DOI in practice is; anything else (spaces,
/// controls, bidirectional marks) is refused rather than stored invisibly.
pub fn normalise_doi(raw: &str) -> Option<String> {
    let mut text = raw.trim().trim_start_matches(['"', '\'']).trim_start();
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi.org/",
        "doi:",
    ] {
        if let Some(rest) = strip_prefix_ignore_case(text, prefix) {
            text = rest.trim_start();
            break;
        }
    }
    let text = trim_trailing_punctuation(text.trim_end());
    if text.len() > MAX_DOI_LEN {
        return None;
    }
    let rest = text.strip_prefix("10.")?;
    let (registrant, suffix) = rest.split_once('/')?;
    if registrant.is_empty()
        || !registrant.chars().all(|c| c.is_ascii_digit() || c == '.')
        || registrant.starts_with('.')
        || registrant.ends_with('.')
        || suffix.is_empty()
        || !suffix.chars().all(|c| c.is_ascii_graphic())
    {
        return None;
    }
    Some(text.to_ascii_lowercase())
}

/// Punctuation that ends a sentence around a DOI rather than the DOI: a closing bracket counts
/// only when the DOI does not open one, since suffixes like `(SICI)` are part of it.
fn trim_trailing_punctuation(mut text: &str) -> &str {
    loop {
        let Some(last) = text.chars().last() else {
            return text;
        };
        let unbalanced = |open: char, close: char| {
            text.chars().filter(|&c| c == close).count()
                > text.chars().filter(|&c| c == open).count()
        };
        let strip = match last {
            '.' | ',' | ';' | ':' | '"' | '\'' => true,
            ')' => unbalanced('(', ')'),
            ']' => unbalanced('[', ']'),
            _ => false,
        };
        if !strip {
            return text;
        }
        text = &text[..text.len() - last.len_utf8()];
    }
}

/// An arXiv id without `arXiv:` and without its version: `2401.00001`, or `hep-th/9901001` for
/// an id from before 2007.
pub fn normalise_arxiv(raw: &str) -> Option<String> {
    let mut text = raw.trim();
    if text.len() > MAX_ARXIV_INPUT {
        return None;
    }
    for prefix in [
        "https://arxiv.org/abs/",
        "http://arxiv.org/abs/",
        "arxiv.org/abs/",
        "arxiv:",
    ] {
        if let Some(rest) = strip_prefix_ignore_case(text, prefix) {
            text = rest.trim_start();
            break;
        }
    }
    let text = strip_version(text);
    new_style(text).or_else(|| old_style(text))
}

/// `text` without a trailing `v<digits>`.
fn strip_version(text: &str) -> &str {
    let Some(at) = text.rfind(['v', 'V']) else {
        return text;
    };
    let digits = &text[at + 1..];
    if at > 0 && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        &text[..at]
    } else {
        text
    }
}

/// `YYMM.NNNN` (to 2014) or `YYMM.NNNNN` (from 2015).
fn new_style(text: &str) -> Option<String> {
    let (yymm, number) = text.split_once('.')?;
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if yymm.len() != 4 || !digits(yymm) || !(4..=5).contains(&number.len()) || !digits(number) {
        return None;
    }
    let month: u32 = yymm[2..].parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    Some(text.to_string())
}

/// `archive/YYMMNNN` or `archive.CL/YYMMNNN`: the archive lowercase, a subject class upper.
fn old_style(text: &str) -> Option<String> {
    let (archive, number) = text.split_once('/')?;
    if number.len() != 7 || !number.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let month: u32 = number[2..4].parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let (name, class) = match archive.split_once('.') {
        Some((name, class)) => (name, Some(class)),
        None => (archive, None),
    };
    let first_is_letter = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
    if !first_is_letter || !name.chars().all(|c| c.is_ascii_alphabetic() || c == '-') {
        return None;
    }
    let mut out = name.to_ascii_lowercase();
    if let Some(class) = class {
        if class.len() != 2 || !class.chars().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        out.push('.');
        out.push_str(&class.to_ascii_uppercase());
    }
    out.push('/');
    out.push_str(number);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_doi_is_one_value_however_it_is_written() {
        for raw in [
            "10.5555/MIDDLEMARCH.1871",
            "  10.5555/middlemarch.1871  ",
            "doi:10.5555/middlemarch.1871",
            "DOI: 10.5555/middlemarch.1871",
            "https://doi.org/10.5555/middlemarch.1871",
            "http://dx.doi.org/10.5555/Middlemarch.1871",
            "https://DOI.org/10.5555/middlemarch.1871.",
            "10.5555/middlemarch.1871;",
            "\"10.5555/middlemarch.1871\",",
        ] {
            assert_eq!(
                normalise_doi(raw).as_deref(),
                Some("10.5555/middlemarch.1871"),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn brackets_that_are_part_of_a_doi_are_kept() {
        assert_eq!(
            normalise_doi("10.5555/(SICI)1871-0001(1871)1:1<1::AID>3.0.CO;2-X").as_deref(),
            Some("10.5555/(sici)1871-0001(1871)1:1<1::aid>3.0.co;2-x")
        );
        assert_eq!(
            normalise_doi("(see 10.5555/abc(1))").as_deref(),
            None,
            "text around a DOI is not a DOI"
        );
        assert_eq!(
            normalise_doi("10.5555/abc(1))").as_deref(),
            Some("10.5555/abc(1)")
        );
        assert_eq!(
            normalise_doi("10.5555/abc]").as_deref(),
            Some("10.5555/abc")
        );
    }

    #[test]
    fn text_that_is_not_a_doi_is_refused() {
        for raw in [
            "",
            "   ",
            "doi:",
            "https://doi.org/",
            "10.",
            "10./abc",
            "10.5555",
            "10.5555/",
            "11.5555/abc",
            "10.55a5/abc",
            "10..5555/abc",
            "10.5555./abc",
            "10.5555/a b",
            "10.5555/a\u{0}b",
            "10.5555/a\tb",
            "x10.5555/abc",
            "9780141439549",
            "2401.00001",
            "\u{202e}10.5555/abc",
            "10.5555/a\u{202e}b",
            "10.5555/caf\u{e9}",
        ] {
            assert_eq!(normalise_doi(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn a_doi_longer_than_the_cap_is_refused() {
        let at_cap = format!("10.5555/{}", "a".repeat(MAX_DOI_LEN - 8));
        assert_eq!(at_cap.len(), MAX_DOI_LEN);
        assert!(normalise_doi(&at_cap).is_some());
        assert_eq!(normalise_doi(&format!("{at_cap}a")), None);
        assert_eq!(normalise_doi(&"1".repeat(1 << 20)), None);
    }

    #[test]
    fn an_arxiv_id_is_one_value_however_it_is_written() {
        for raw in [
            "2401.00001",
            "arXiv:2401.00001",
            "ARXIV:2401.00001v3",
            " 2401.00001v12 ",
            "https://arxiv.org/abs/2401.00001v2",
        ] {
            assert_eq!(
                normalise_arxiv(raw).as_deref(),
                Some("2401.00001"),
                "{raw:?}"
            );
        }
        assert_eq!(normalise_arxiv("0704.0001").as_deref(), Some("0704.0001"));
        for raw in ["hep-th/9901001", "arXiv:hep-th/9901001v2", "HEP-TH/9901001"] {
            assert_eq!(
                normalise_arxiv(raw).as_deref(),
                Some("hep-th/9901001"),
                "{raw:?}"
            );
        }
        assert_eq!(
            normalise_arxiv("math.gt/0309136v1").as_deref(),
            Some("math.GT/0309136")
        );
    }

    #[test]
    fn text_that_is_not_an_arxiv_id_is_refused() {
        for raw in [
            "",
            "arXiv:",
            "2401.001",
            "2401.000001",
            "2413.00001",
            "2400.00001",
            "240.00001",
            "2401-00001",
            "2401.0000a",
            "2401.00001v",
            "2401.00001vx",
            "v2",
            "hep-th/990100",
            "hep-th/99010011",
            "hep-th/9913001",
            "/9901001",
            "-th/9901001",
            "hep th/9901001",
            "math.G/0309136",
            "math.GTX/0309136",
            "10.5555/abc",
            "9780141439549",
        ] {
            assert_eq!(normalise_arxiv(raw), None, "{raw:?}");
        }
        assert_eq!(normalise_arxiv(&"9".repeat(1 << 20)), None);
    }

    #[test]
    fn an_arxiv_doi_is_also_its_arxiv_id() {
        assert_eq!(
            implied("doi", "https://doi.org/10.48550/arXiv.2401.00001"),
            [("arxiv", "2401.00001".to_string())]
        );
        assert!(implied("doi", "10.48550/arxiv.not-an-id").is_empty());
        assert!(implied("doi", "10.5555/2401.00001").is_empty());
        assert!(implied("arxiv", "2401.00001").is_empty());
    }

    #[test]
    fn free_text_is_classified_only_when_it_is_exactly_one_identifier() {
        assert_eq!(
            classify(" doi:10.5555/Middlemarch "),
            Some(("doi", "10.5555/middlemarch".into()))
        );
        assert_eq!(
            classify("arXiv:2401.00001v1"),
            Some(("arxiv", "2401.00001".into()))
        );
        assert_eq!(
            classify("978-0-14-143954-9"),
            Some(("isbn", "9780141439549".into()))
        );
        for text in [
            "",
            "Middlemarch",
            "10.5555/a 10.5555/b",
            "see 10.5555/abc",
            "2401.00001 2401.00002",
            "978-0-14-143954-0",
        ] {
            assert_eq!(classify(text), None, "{text:?}");
        }
    }

    #[test]
    fn every_scheme_is_named_once_and_known_by_name() {
        for s in SCHEMES {
            assert_eq!(SCHEMES.iter().filter(|o| o.name == s.name).count(), 1);
            assert_eq!(scheme(s.name).map(|f| f.name), Some(s.name));
        }
        assert!(scheme("isbn").is_none(), "ISBNs stay on the book's columns");
        assert_eq!(joining().collect::<Vec<_>>(), ["doi", "arxiv"]);
        assert_eq!(normalise("unknown", "x"), None);
    }
}
