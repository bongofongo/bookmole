//! What an item is: a book, a paper, a chapter. Each kind this build knows has a profile here; a
//! kind it does not know is still valid data, kept as written and shown as a generic item, since
//! a newer build or a reader may name kinds this one has never heard of.

use crate::error::{EngineError, Result};

/// The longest kind accepted, in bytes after normalising.
pub const MAX_KIND_LEN: usize = 64;

/// What this build knows about one kind of item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindProfile {
    pub name: &'static str,
    /// The CSL item type a citation of it uses.
    pub csl_type: &'static str,
    /// The detail fields shown for it, by CSL variable name, in order.
    pub fields: &'static [&'static str],
}

pub const KINDS: &[KindProfile] = &[
    KindProfile {
        name: "book",
        csl_type: "book",
        fields: &["edition", "collection-title", "number-of-volumes", "editor"],
    },
    KindProfile {
        name: "paper",
        csl_type: "article-journal",
        fields: &["container-title", "volume", "issue", "page", "issued"],
    },
    KindProfile {
        name: "article",
        csl_type: "article-magazine",
        fields: &["container-title", "issue", "page", "issued"],
    },
    KindProfile {
        name: "essay",
        csl_type: "article",
        fields: &["container-title", "page", "issued"],
    },
    KindProfile {
        name: "poem",
        csl_type: "article",
        fields: &["container-title", "page"],
    },
    KindProfile {
        name: "chapter",
        csl_type: "chapter",
        fields: &["container-title", "editor", "page", "chapter-number"],
    },
    KindProfile {
        name: "thesis",
        csl_type: "thesis",
        fields: &["genre", "publisher", "issued"],
    },
    KindProfile {
        name: "report",
        csl_type: "report",
        fields: &["number", "publisher", "collection-title", "issued"],
    },
];

/// The profile of a kind this build knows; `None` for an unknown kind, which is a generic item.
pub fn profile(kind: &str) -> Option<&'static KindProfile> {
    let kind = kind.trim();
    KINDS.iter().find(|k| k.name.eq_ignore_ascii_case(kind))
}

/// The kind a CSL or Crossref type names, where it names one this build has a profile for.
pub fn from_type(csl_or_crossref: &str) -> Option<&'static str> {
    let name = match csl_or_crossref.trim().to_ascii_lowercase().as_str() {
        "journal-article"
        | "article-journal"
        | "proceedings-article"
        | "paper-conference"
        | "posted-content" => "paper",
        "book" | "monograph" | "edited-book" | "reference-book" => "book",
        "book-chapter" | "chapter" => "chapter",
        "dissertation" | "thesis" => "thesis",
        "report" => "report",
        "article-magazine" | "article-newspaper" => "article",
        _ => return None,
    };
    Some(name)
}

/// The CSL item type a Crossref or CSL type names, where this build knows it. A preprint (posted
/// content) is CSL's `article`, the type for an article not published in a periodical.
pub fn csl_type(csl_or_crossref: &str) -> Option<&'static str> {
    let csl = match csl_or_crossref.trim().to_ascii_lowercase().as_str() {
        "journal-article" | "article-journal" => "article-journal",
        "proceedings-article" | "paper-conference" => "paper-conference",
        "posted-content" | "preprint" | "article" => "article",
        "book" | "monograph" | "edited-book" | "reference-book" => "book",
        "book-chapter" | "book-section" | "book-part" | "chapter" => "chapter",
        "dissertation" | "thesis" => "thesis",
        "report" => "report",
        "standard" => "standard",
        "reference-entry" | "entry" => "entry",
        "peer-review" | "review" => "review",
        "article-magazine" => "article-magazine",
        "article-newspaper" => "article-newspaper",
        "dataset" | "database" => "dataset",
        _ => return None,
    };
    Some(csl)
}

/// A kind as stored: trimmed and lowercased. Refuses empty text, control characters and text
/// longer than [`MAX_KIND_LEN`]; any other word is accepted, known or not.
pub fn normalise(kind: &str) -> Result<String> {
    let kind = kind.trim().to_lowercase();
    if kind.is_empty() {
        return Err(EngineError::InvalidInput("a kind cannot be empty".into()));
    }
    if kind.chars().any(char::is_control) {
        return Err(EngineError::InvalidInput(
            "a kind holds no control characters".into(),
        ));
    }
    if kind.len() > MAX_KIND_LEN {
        return Err(EngineError::InvalidInput(format!(
            "a kind is at most {MAX_KIND_LEN} bytes"
        )));
    }
    Ok(kind)
}

/// [`normalise`] for a write that cannot refuse, such as a provider's record: text it would
/// refuse is treated as the record saying nothing.
pub(crate) fn stored(kind: &str) -> Option<String> {
    normalise(kind).ok()
}

/// Normalises the kind of `book` in place, refusing one [`normalise`] refuses.
pub(crate) fn normalise_in(book: &mut crate::book::Book) -> Result<()> {
    if let Some(kind) = &book.kind {
        book.kind = Some(normalise(kind)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crossref_type_maps_to_a_csl_type() {
        for (crossref, csl) in [
            ("journal-article", "article-journal"),
            ("posted-content", "article"),
            ("proceedings-article", "paper-conference"),
            ("book-chapter", "chapter"),
            ("dissertation", "thesis"),
            ("reference-entry", "entry"),
            ("standard", "standard"),
        ] {
            assert_eq!(csl_type(crossref), Some(csl), "{crossref}");
        }
        assert_eq!(csl_type("journal-issue"), None);
        for k in KINDS {
            assert_eq!(csl_type(k.csl_type), Some(k.csl_type), "{}", k.name);
        }
    }

    #[test]
    fn every_built_in_kind_has_one_profile_named_as_stored() {
        for k in KINDS {
            assert_eq!(normalise(k.name).unwrap(), k.name);
            assert_eq!(KINDS.iter().filter(|o| o.name == k.name).count(), 1);
            assert!(!k.csl_type.is_empty());
        }
        let names: Vec<&str> = KINDS.iter().map(|k| k.name).collect();
        assert_eq!(
            names,
            [
                "book", "paper", "article", "essay", "poem", "chapter", "thesis", "report"
            ]
        );
    }

    #[test]
    fn a_profile_is_found_by_name_whatever_its_case() {
        assert_eq!(profile("paper").unwrap().csl_type, "article-journal");
        assert_eq!(profile(" Book ").unwrap().csl_type, "book");
        assert_eq!(profile("chapter").unwrap().csl_type, "chapter");
        assert_eq!(profile("thesis").unwrap().csl_type, "thesis");
        assert_eq!(profile("report").unwrap().csl_type, "report");
        assert_eq!(profile("article").unwrap().csl_type, "article-magazine");
        assert!(
            profile("paper")
                .unwrap()
                .fields
                .contains(&"container-title")
        );
    }

    #[test]
    fn an_unknown_kind_is_kept_and_has_no_profile() {
        assert_eq!(normalise("Zine").unwrap(), "zine");
        assert_eq!(profile("zine"), None);
    }

    #[test]
    fn types_map_to_built_in_kinds() {
        for (t, k) in [
            ("journal-article", "paper"),
            ("proceedings-article", "paper"),
            ("posted-content", "paper"),
            ("article-journal", "paper"),
            ("book", "book"),
            ("monograph", "book"),
            ("edited-book", "book"),
            ("reference-book", "book"),
            ("book-chapter", "chapter"),
            ("dissertation", "thesis"),
            ("report", "report"),
            ("Journal-Article", "paper"),
        ] {
            assert_eq!(from_type(t), Some(k), "{t}");
        }
        for t in ["", "dataset", "peer-review", "component", "  "] {
            assert_eq!(from_type(t), None, "{t}");
        }
    }

    #[test]
    fn normalising_trims_lowercases_and_refuses_empty_or_long_text() {
        assert_eq!(normalise("  PAPER\n").unwrap(), "paper");
        for bad in ["", "   ", "\t\n"] {
            assert!(matches!(normalise(bad), Err(EngineError::InvalidInput(_))));
        }
        let long = "k".repeat(MAX_KIND_LEN + 1);
        assert!(matches!(
            normalise(&long),
            Err(EngineError::InvalidInput(_))
        ));
        assert_eq!(
            normalise(&"k".repeat(MAX_KIND_LEN)).unwrap().len(),
            MAX_KIND_LEN
        );
        assert_eq!(stored(""), None);
        assert_eq!(stored(" Essay").as_deref(), Some("essay"));
    }
}
