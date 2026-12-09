//! Citation keys: the short name a piece of writing cites an item by (`[@eliot1871]` in Pandoc
//! Markdown, `\cite{eliot1871}` in LaTeX). An item's key is its detail named [`FIELD`].

/// The detail that holds an item's citation key: the CSL variable of that name.
pub const FIELD: &str = "citation-key";

/// Whether `field` is another spelling of [`FIELD`] (`Citation-Key`, `citation_key`,
/// `citationkey`): a detail under such a name would hold a key nothing checks or finds.
pub fn is_near_field_name(field: &str) -> bool {
    let letters: String = field
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    field != FIELD && letters == "citationkey"
}

/// The longest citation key accepted, in bytes.
pub const MAX_LEN: usize = 128;

/// A citation key as stored, or `None` when the text cannot be one. A leading `@` is dropped.
/// A key is letters, digits and `_`, with `:`, `.`, `+`, `-` and `/` allowed inside it: what
/// both Pandoc and BibLaTeX read as one key without quoting. Case is kept, since Pandoc tells
/// `Eliot1871` from `eliot1871`; whether two keys clash is asked without it, since BibTeX does
/// not.
pub fn normalise(raw: &str) -> Option<String> {
    let text = raw.trim();
    let text = text.strip_prefix('@').unwrap_or(text);
    if text.is_empty() || text.len() > MAX_LEN {
        return None;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let inside = |c: char| word(c) || matches!(c, ':' | '.' | '+' | '-' | '/');
    let first = text.chars().next()?;
    let last = text.chars().next_back()?;
    (word(first) && word(last) && text.chars().all(inside)).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_kept_as_written_without_its_at_sign() {
        for (raw, key) in [
            ("eliot1871", "eliot1871"),
            ("  @eliot1871 ", "eliot1871"),
            ("Eliot1871", "Eliot1871"),
            ("eliot:1871-middlemarch", "eliot:1871-middlemarch"),
            ("eliot_middlemarch_1871", "eliot_middlemarch_1871"),
            (
                "DBLP:journals/corr/abs-1706-03762",
                "DBLP:journals/corr/abs-1706-03762",
            ),
            ("müller2020", "müller2020"),
            ("_1871", "_1871"),
        ] {
            assert_eq!(normalise(raw).as_deref(), Some(key), "{raw:?}");
        }
    }

    #[test]
    fn text_a_citation_would_not_read_as_one_key_is_refused() {
        for raw in [
            "",
            "@",
            "eliot 1871",
            "eliot1871.",
            "-eliot1871",
            "eliot,1871",
            "eliot{1871}",
            "eliot;1871",
            "[@eliot1871]",
            "eliot\n1871",
            "eliot#1871",
        ] {
            assert_eq!(normalise(raw), None, "{raw:?}");
        }
        assert_eq!(
            normalise(&"a".repeat(MAX_LEN)).map(|k| k.len()),
            Some(MAX_LEN)
        );
        assert_eq!(normalise(&"a".repeat(MAX_LEN + 1)), None);
    }
}
