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
    /// Whether text typed alone is read as one of these, to ask a provider about.
    pub typed: bool,
}

pub const SCHEMES: &[Scheme] = &[
    Scheme {
        name: "doi",
        normalise: normalise_doi,
        joins: true,
        typed: true,
    },
    Scheme {
        name: "arxiv",
        normalise: normalise_arxiv,
        joins: true,
        typed: true,
    },
    // Zotero's own name for an item, which only Zotero gives. Two items naming one Zotero item
    // join only where Zotero itself said so of an item of a library zotero.org numbers
    // (`zotero_joins`): the same item read on two computers. A reader's own link joins nothing,
    // and neither does `library/...`, which any unsynced Zotero's items share.
    Scheme {
        name: "zotero",
        normalise: normalise_zotero,
        joins: false,
        typed: false,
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

/// Whether a `zotero` identifier joins items: Zotero itself said it (`source`), of a library
/// zotero.org numbers, so two computers reading one synced Zotero name the item alike.
pub fn zotero_joins(source: &str, value: &str) -> bool {
    source == "zotero" && (value.starts_with("users/") || value.starts_with("groups/"))
}

/// `value` normalised by the scheme `name`; `None` for an unknown scheme or a value that is not
/// one of it.
pub fn normalise(name: &str, value: &str) -> Option<String> {
    scheme(name).and_then(|s| (s.normalise)(value))
}

/// The longest text looked at as a Zotero item, in bytes.
const MAX_ZOTERO_INPUT: usize = 256;

/// A Zotero item as Zotero's own links name it, without what comes before the library:
/// `users/<id>/items/<KEY>` in the library of the zotero.org user `id`, `groups/<id>/items/<KEY>`
/// in a group's, and `library/items/<KEY>` in a library no number names (a `zotero://select/`
/// link's, or `users/0`, Zotero's local name for its own). Read from such a link, a `zotero.org`
/// address, or a path of Zotero's API. The key is eight letters and digits, stored upper case. A
/// key alone is not read: it names no library.
pub fn normalise_zotero(raw: &str) -> Option<String> {
    let mut text = raw.trim();
    if text.len() > MAX_ZOTERO_INPUT {
        return None;
    }
    for prefix in [
        "zotero://select/",
        "https://www.zotero.org/",
        "http://www.zotero.org/",
        "https://zotero.org/",
        "http://zotero.org/",
        "https://api.zotero.org/",
        "/api/",
    ] {
        if let Some(rest) = strip_prefix_ignore_case(text, prefix) {
            text = rest;
            break;
        }
    }
    let parts: Vec<&str> = text.trim_end_matches('/').split('/').collect();
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.chars().all(|c| c.is_ascii_digit());
    let (library, key) = match parts.as_slice() {
        [library, items, key]
            if library.eq_ignore_ascii_case("library") && items.eq_ignore_ascii_case("items") =>
        {
            ("library".to_string(), key)
        }
        [users, id, items, key]
            if users.eq_ignore_ascii_case("users")
                && digits(id)
                && items.eq_ignore_ascii_case("items") =>
        {
            match id.trim_start_matches('0') {
                "" => ("library".to_string(), key),
                id => (format!("users/{id}"), key),
            }
        }
        [groups, id, items, key]
            if groups.eq_ignore_ascii_case("groups")
                && digits(id)
                && items.eq_ignore_ascii_case("items") =>
        {
            (
                format!("groups/{}", id.trim_start_matches('0').max("0")),
                key,
            )
        }
        _ => return None,
    };
    if key.len() != 8 || !key.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!("{library}/items/{}", key.to_ascii_uppercase()))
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
        .filter(|s| s.typed)
        .find_map(|s| (s.normalise)(text).map(|v| (s.name, v)))
        .or_else(|| crate::normalize_isbn(text).map(|v| ("isbn", v)))
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// The longest text looked at as a DOI, in bytes, before normalising: room for a resolver,
/// quotes and percent-escapes around the longest DOI accepted.
const MAX_DOI_INPUT: usize = 4 * MAX_DOI_LEN;

/// A DOI, lowercase, percent-escapes decoded, without a resolver, `doi:` or `info:doi/` in
/// front: `10.<registrant>/<suffix>`. The suffix is printable ASCII, which every registered DOI
/// in practice is; anything else (spaces, controls, bidirectional marks) is refused rather than
/// stored invisibly. A `%` that starts no escape is kept as written, so `%25` and a stray `%`
/// are one value.
pub fn normalise_doi(raw: &str) -> Option<String> {
    if raw.len() > MAX_DOI_INPUT {
        return None;
    }
    let text = raw.trim().trim_start_matches(['"', '\'', '<']).trim_start();
    let decoded = percent_decode(without_resolver(text))?;
    let text = trim_trailing_punctuation(decoded.trim_end());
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

/// `text` without `doi:`, `info:doi/` or a `doi.org` resolver (`https://`, `www.` and `dx.`
/// optional) in front; unchanged where it has none.
fn without_resolver(text: &str) -> &str {
    for prefix in ["info:doi/", "doi:"] {
        if let Some(rest) = strip_prefix_ignore_case(text, prefix) {
            return rest.trim_start();
        }
    }
    let host = ["https://", "http://"]
        .iter()
        .find_map(|p| strip_prefix_ignore_case(text, p))
        .unwrap_or(text);
    let host = ["www.", "dx."]
        .iter()
        .find_map(|p| strip_prefix_ignore_case(host, p))
        .unwrap_or(host);
    strip_prefix_ignore_case(host, "doi.org/").unwrap_or(text)
}

/// The byte a `%XX` escape at the start of `bytes` stands for: two hex digits exactly.
fn escape_at(bytes: &[u8]) -> Option<u8> {
    let hex = |b: u8| char::from(b).to_digit(16);
    match bytes {
        [b'%', hi, lo, ..] => u8::try_from(hex(*hi)? * 16 + hex(*lo)?).ok(),
        _ => None,
    }
}

/// `%XX` escapes decoded; a `%` that starts none is kept. A `%` the decoding leaves in front of
/// two hex digits is written `%25` again, so decoding what this returns changes nothing.
/// `None` where the bytes decoded are not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match escape_at(&bytes[i..]) {
            Some(byte) => {
                decoded.push(byte);
                i += 3;
            }
            None => {
                decoded.push(bytes[i]);
                i += 1;
            }
        }
    }
    let mut out = Vec::with_capacity(decoded.len());
    for (i, &b) in decoded.iter().enumerate() {
        out.push(b);
        if b == b'%' && escape_at(&decoded[i..]).is_some() {
            out.extend_from_slice(b"25");
        }
    }
    String::from_utf8(out).ok()
}

/// Punctuation that ends a sentence around a DOI rather than the DOI: a closing bracket counts
/// only when the DOI does not open one, since suffixes like `(SICI)` are part of it. Linear:
/// the brackets are counted once.
fn trim_trailing_punctuation(text: &str) -> &str {
    let count = |c: char| text.chars().filter(|&x| x == c).count();
    let open = [count('('), count('['), count('<')];
    let mut close = [count(')'), count(']'), count('>')];
    let mut end = text.len();
    for last in text.chars().rev() {
        let pair = match last {
            ')' => Some(0),
            ']' => Some(1),
            '>' => Some(2),
            _ => None,
        };
        let strip = match pair {
            Some(k) if close[k] > open[k] => {
                close[k] -= 1;
                true
            }
            Some(_) => false,
            None => matches!(last, '.' | ',' | ';' | ':' | '"' | '\''),
        };
        if !strip {
            break;
        }
        end -= last.len_utf8();
    }
    &text[..end]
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
    fn a_zotero_item_is_one_value_however_zotero_names_it() {
        for raw in [
            "library/items/ABCD2345",
            "zotero://select/library/items/ABCD2345",
            "zotero://select/library/items/abcd2345",
            "/api/users/0/items/ABCD2345",
            "users/0/items/ABCD2345/",
        ] {
            assert_eq!(
                normalise_zotero(raw).as_deref(),
                Some("library/items/ABCD2345"),
                "{raw:?}"
            );
        }
        for raw in [
            "https://www.zotero.org/users/475425/items/ABCD2345",
            "https://api.zotero.org/users/0475425/items/abcd2345",
            "users/475425/items/ABCD2345",
        ] {
            assert_eq!(
                normalise_zotero(raw).as_deref(),
                Some("users/475425/items/ABCD2345"),
                "{raw:?}"
            );
        }
        for raw in [
            "zotero://select/groups/12345/items/ABCD2345",
            "https://www.zotero.org/groups/12345/items/ABCD2345",
            "groups/0012345/items/abcd2345",
        ] {
            assert_eq!(
                normalise_zotero(raw).as_deref(),
                Some("groups/12345/items/ABCD2345"),
                "{raw:?}"
            );
        }
        for raw in [
            "ABCD2345",
            "library/items/ABCD234",
            "library/items/ABCD23456",
            "library/items/ABCD-345",
            "groups/x/items/ABCD2345",
            "groups//items/ABCD2345",
            "library/collections/ABCD2345",
            "",
        ] {
            assert_eq!(normalise_zotero(raw), None, "{raw:?}");
        }
        assert_eq!(
            normalise("zotero", "zotero://select/library/items/ABCD2345").as_deref(),
            Some("library/items/ABCD2345")
        );
    }

    /// A Zotero link typed alone is not something a provider can be asked about, and one Zotero
    /// item on two items does not make them one.
    #[test]
    fn a_zotero_item_is_neither_typed_nor_joining() {
        assert_eq!(classify("zotero://select/library/items/ABCD2345"), None);
        assert_eq!(classify("library/items/ABCD2345"), None);
        assert!(!joining().any(|s| s == "zotero"));
        assert!(zotero_joins("zotero", "users/475425/items/ABCD2345"));
        assert!(zotero_joins("zotero", "groups/12345/items/ABCD2345"));
        assert!(!zotero_joins("zotero", "library/items/ABCD2345"));
        assert!(!zotero_joins("user", "users/475425/items/ABCD2345"));
        assert_eq!(
            classify("10.5555/middlemarch.1871"),
            Some(("doi", "10.5555/middlemarch.1871".into()))
        );
    }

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
    fn a_doi_written_percent_escaped_or_behind_any_resolver_is_one_value() {
        let plain = normalise_doi("10.1002/(SICI)1097-4571(199806)49:8<693::AID-ASI4>3.0.CO;2-0");
        assert_eq!(
            plain.as_deref(),
            Some("10.1002/(sici)1097-4571(199806)49:8<693::aid-asi4>3.0.co;2-0")
        );
        for raw in [
            "10.1002/%28SICI%291097-4571%28199806%2949%3A8%3C693%3A%3AAID-ASI4%3E3.0.CO%3B2-0",
            "https://doi.org/10.1002/%28sici%291097-4571%28199806%2949%3a8%3c693%3a%3aaid-asi4%3e3.0.co%3b2-0",
            "<https://doi.org/10.1002/(SICI)1097-4571(199806)49:8<693::AID-ASI4>3.0.CO;2-0>",
            "info:doi/10.1002/(SICI)1097-4571(199806)49:8<693::AID-ASI4>3.0.CO;2-0",
        ] {
            assert_eq!(normalise_doi(raw), plain, "{raw:?}");
        }
        for raw in [
            "https://www.doi.org/10.5555/x",
            "http://www.doi.org/10.5555/x",
            "www.doi.org/10.5555/x",
            "dx.doi.org/10.5555/x",
            "https://dx.doi.org/10.5555/X",
            "<https://doi.org/10.5555/x>",
            "<doi:10.5555/x>.",
            "INFO:DOI/10.5555/x",
            "10.5555/%78",
        ] {
            assert_eq!(normalise_doi(raw).as_deref(), Some("10.5555/x"), "{raw:?}");
        }
        assert_eq!(normalise_doi("https://example.org/10.5555/x"), None);
    }

    #[test]
    fn a_stray_percent_is_kept_and_an_escape_that_decodes_badly_is_refused() {
        for raw in ["10.5555/100%", "10.5555/100%25"] {
            assert_eq!(
                normalise_doi(raw).as_deref(),
                Some("10.5555/100%"),
                "{raw:?}"
            );
        }
        assert_eq!(
            normalise_doi("10.5555/a%zz").as_deref(),
            Some("10.5555/a%zz")
        );
        assert_eq!(normalise_doi("10.5555/a%4").as_deref(), Some("10.5555/a%4"));
        assert_eq!(
            normalise_doi("10.5555/a%2541").as_deref(),
            Some("10.5555/a%2541"),
            "an escaped percent stays escaped where it would read as an escape"
        );
        assert_eq!(
            normalise_doi("10.5555/a%+A").as_deref(),
            Some("10.5555/a%+a")
        );
        assert_eq!(
            normalise_doi("10.5555/a%-1").as_deref(),
            Some("10.5555/a%-1")
        );
        for raw in [
            "10.5555/%FF",
            "10.5555/a%20b",
            "10.5555/a%00",
            "10.5555/x%0Ay",
        ] {
            assert_eq!(normalise_doi(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn trailing_brackets_are_trimmed_in_linear_time_and_long_input_is_refused_first() {
        let within = format!("10.5555/a{}", ")".repeat(MAX_DOI_INPUT - 9));
        assert_eq!(within.len(), MAX_DOI_INPUT);
        let started = std::time::Instant::now();
        assert_eq!(normalise_doi(&within).as_deref(), Some("10.5555/a"));
        assert_eq!(
            normalise_doi(&format!("10.1/a{}", ")".repeat(40_000))),
            None
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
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

#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_normalised_doi_normalises_to_itself(
            prefix in "(|doi:|DOI: |https://doi.org/|<https://dx.doi.org/|info:doi/|\")",
            registrant in "[0-9]{1,6}(\\.[0-9]{1,3})?",
            suffix in "([ -~]|%[0-9A-Fa-f+-]{2}|%25[0-9A-Fa-f]{2}){1,40}",
            tail in "(|\\.|\\)|>|,)",
        ) {
            let raw = format!("{prefix}10.{registrant}/{suffix}{tail}");
            if let Some(once) = normalise_doi(&raw) {
                prop_assert_eq!(normalise_doi(&once), Some(once.clone()), "{:?}", raw);
                prop_assert_eq!(classify(&once), Some(("doi", once.clone())));
            }
        }

        #[test]
        fn a_normalised_arxiv_id_normalises_to_itself(
            raw in "(arXiv:)?([0-9]{4}\\.[0-9]{4,5}|[a-zA-Z-]{1,8}(\\.[A-Za-z]{2})?/[0-9]{7})(v[0-9]{1,2})?",
        ) {
            if let Some(once) = normalise_arxiv(&raw) {
                prop_assert_eq!(normalise_arxiv(&once), Some(once.clone()));
            }
        }
    }
}
