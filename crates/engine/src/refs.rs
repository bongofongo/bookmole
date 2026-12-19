//! Permanent references: what names an item, a passage, a note or a list on every device and
//! for good, in text a note or another app can keep.
//!
//! A [`Ref`] is 16 bytes, written as 26 characters of lower-case Crockford base32. Reading is
//! case-blind and takes `i` and `l` as `1` and `o` as `0`; any other character, or another
//! length, is refused. Bytes are read big-endian; 26 characters carry 130 bits, so the first
//! holds only the top three and is one of `0` to `7`.
//!
//! An [`EntityUri`] is `bookmole://<kind>/<ref>`, optionally followed by `#Heading` or
//! `#^block-id`. The fragment is percent-decoded when read and percent-encoded where markdown
//! needs it when written. A URI of a kind this build does not know reads as
//! [`Uri::Other`], never as an error: a newer build may name more kinds.

use std::fmt;
use std::str::FromStr;

use crate::error::EngineError;

/// What a reference can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RefKind {
    Item,
    Passage,
    Note,
    List,
}

impl RefKind {
    pub const ALL: [RefKind; 4] = [
        RefKind::Item,
        RefKind::Passage,
        RefKind::Note,
        RefKind::List,
    ];

    /// The word in a URI.
    pub fn as_str(self) -> &'static str {
        match self {
            RefKind::Item => "item",
            RefKind::Passage => "passage",
            RefKind::Note => "note",
            RefKind::List => "list",
        }
    }

    /// The table that holds this kind's references.
    pub(crate) fn table(self) -> &'static str {
        match self {
            RefKind::Item => "item_refs",
            RefKind::Passage => "passage_refs",
            RefKind::Note => "note_refs",
            RefKind::List => "list_refs",
        }
    }

    /// The column of [`RefKind::table`] naming the row.
    pub(crate) fn owner_column(self) -> &'static str {
        match self {
            RefKind::Item => "book_id",
            RefKind::Passage => "highlight_id",
            RefKind::Note => "note_id",
            RefKind::List => "list_id",
        }
    }

    /// The table of the rows named, which is also its sync collection.
    pub(crate) fn owner_table(self) -> &'static str {
        match self {
            RefKind::Item => "books",
            RefKind::Passage => "highlights",
            RefKind::Note => "notes",
            RefKind::List => "book_lists",
        }
    }
}

impl fmt::Display for RefKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RefKind {
    type Err = EngineError;
    fn from_str(s: &str) -> Result<Self, EngineError> {
        RefKind::ALL
            .into_iter()
            .find(|k| k.as_str().eq_ignore_ascii_case(s))
            .ok_or_else(|| EngineError::InvalidInput(format!("unknown reference kind: {s:?}")))
    }
}

/// A permanent reference: 16 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ref(pub [u8; 16]);

/// Characters of a reference's text form.
pub const REF_LEN: usize = 26;

const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

fn digit(c: u8) -> Option<u8> {
    let c = c.to_ascii_lowercase();
    Some(match c {
        b'0'..=b'9' => c - b'0',
        b'o' => 0,
        b'i' | b'l' => 1,
        _ => ALPHABET.iter().position(|&a| a == c)? as u8,
    })
}

impl Ref {
    /// 16 random bytes from the system's source, or an error where it has none to give.
    pub fn random() -> crate::error::Result<Ref> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| {
            crate::error::EngineError::Other(format!("no random bytes for a reference: {e}"))
        })?;
        Ok(Ref(bytes))
    }

    pub fn bytes(&self) -> [u8; 16] {
        self.0
    }

    /// Reads the text form, case-blind, `i`/`l` as `1` and `o` as `0`.
    pub fn parse(text: &str) -> Option<Ref> {
        let text = text.as_bytes();
        if text.len() != REF_LEN {
            return None;
        }
        let mut value: u128 = 0;
        for (i, &c) in text.iter().enumerate() {
            let d = digit(c)?;
            // 26 characters carry 130 bits; the first may hold only the top three of 128.
            if i == 0 && d > 7 {
                return None;
            }
            value = (value << 5) | u128::from(d);
        }
        Some(Ref(value.to_be_bytes()))
    }
}

impl fmt::Display for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = u128::from_be_bytes(self.0);
        let mut out = [0u8; REF_LEN];
        for (i, slot) in out.iter_mut().enumerate() {
            let shift = 5 * (REF_LEN - 1 - i);
            *slot = ALPHABET[((value >> shift) & 0x1f) as usize];
        }
        f.write_str(std::str::from_utf8(&out).expect("ascii"))
    }
}

impl FromStr for Ref {
    type Err = EngineError;
    fn from_str(s: &str) -> Result<Self, EngineError> {
        Ref::parse(s).ok_or_else(|| EngineError::InvalidInput(format!("not a reference: {s:?}")))
    }
}

/// A place inside a note.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Fragment {
    /// `#Heading`: a heading's text.
    Heading(String),
    /// `#^block-id`: a block id, without the caret.
    Block(String),
}

impl Fragment {
    /// The text after `#`, percent-decoded; `^` begins a block id.
    pub fn parse(text: &str) -> Option<Fragment> {
        let decoded = percent_decode(text)?;
        match decoded.strip_prefix('^') {
            Some(block) if !block.is_empty() => Some(Fragment::Block(block.to_string())),
            Some(_) => None,
            None if decoded.is_empty() => None,
            None => Some(Fragment::Heading(decoded)),
        }
    }
}

impl fmt::Display for Fragment {
    /// The text after `#`, encoded so a markdown link target holds it whole.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fragment::Heading(h) => f.write_str(&percent_encode(h)),
            Fragment::Block(b) => write!(f, "^{}", percent_encode(b)),
        }
    }
}

/// `bookmole://<kind>/<ref>[#fragment]` for a kind this build knows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityUri {
    pub kind: RefKind,
    pub reference: Ref,
    pub fragment: Option<Fragment>,
}

pub const SCHEME: &str = "bookmole://";

impl EntityUri {
    pub fn new(kind: RefKind, reference: Ref) -> EntityUri {
        EntityUri {
            kind,
            reference,
            fragment: None,
        }
    }
}

impl fmt::Display for EntityUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SCHEME}{}/{}", self.kind, self.reference)?;
        if let Some(fragment) = &self.fragment {
            write!(f, "#{fragment}")?;
        }
        Ok(())
    }
}

/// What a `bookmole://` URI names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Uri {
    Entity(EntityUri),
    /// A kind this build does not know, as written: a newer build's. Never an error.
    Other {
        kind: String,
        rest: String,
    },
}

impl Uri {
    /// Reads a `bookmole://` URI. `None` for text that is not one, or names a known kind with a
    /// malformed reference or fragment.
    pub fn parse(text: &str) -> Option<Uri> {
        let text = text.trim();
        let head = text.get(..SCHEME.len())?;
        if !head.eq_ignore_ascii_case(SCHEME) {
            return None;
        }
        let body = &text[SCHEME.len()..];
        let (path, fragment) = match body.split_once('#') {
            Some((p, f)) => (p, Some(f)),
            None => (body, None),
        };
        let (kind, rest) = path.split_once('/').unwrap_or((path, ""));
        if kind.is_empty() {
            return None;
        }
        let Ok(known) = kind.parse::<RefKind>() else {
            let rest = match fragment {
                Some(f) => format!("{rest}#{f}"),
                None => rest.to_string(),
            };
            return Some(Uri::Other {
                kind: kind.to_ascii_lowercase(),
                rest,
            });
        };
        let reference = Ref::parse(rest.trim_end_matches('/'))?;
        let fragment = match fragment {
            Some(f) => Some(Fragment::parse(f)?),
            None => None,
        };
        Some(Uri::Entity(EntityUri {
            kind: known,
            reference,
            fragment,
        }))
    }
}

/// What a reader typed to name something: a bare reference, or a URI.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RefText {
    Bare(Ref),
    Uri(Uri),
}

impl RefText {
    pub fn parse(text: &str) -> Option<RefText> {
        let text = text.trim();
        match Ref::parse(text) {
            Some(r) => Some(RefText::Bare(r)),
            None => Uri::parse(text).map(RefText::Uri),
        }
    }
}

/// What a reference or URI names, as far as this library can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRef {
    /// The kind the text named, or the kind found for a bare reference; `None` for a bare
    /// reference found nowhere. A kind a newer build names is [`ResolvedKind::Other`].
    pub kind: Option<ResolvedKind>,
    /// The row it names here; `None` when this library holds no such row (yet).
    pub id: Option<i64>,
    pub fragment: Option<Fragment>,
}

impl ResolvedRef {
    pub fn exists(&self) -> bool {
        self.id.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedKind {
    Known(RefKind),
    Other(String),
}

impl ResolvedKind {
    pub fn as_str(&self) -> &str {
        match self {
            ResolvedKind::Known(k) => k.as_str(),
            ResolvedKind::Other(word) => word,
        }
    }
}

/// Characters kept as they are in a fragment: unreserved and the sub-delimiters markdown takes
/// in a link target. Space, `#`, `%`, brackets and parentheses are encoded.
fn kept(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-._~!$&'*+,;=:@/?^".contains(c)
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if kept(c) {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// `%XX` as bytes, then UTF-8; a `%` not followed by two hex digits is kept as written.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn the_text_form_is_pinned() {
        assert_eq!(Ref([0; 16]).to_string(), "0".repeat(26));
        assert_eq!(Ref([0xff; 16]).to_string(), format!("7{}", "z".repeat(25)));
        let mut one = [0u8; 16];
        one[15] = 1;
        assert_eq!(Ref(one).to_string(), format!("{}1", "0".repeat(25)));
        let r = Ref::parse("01arz3ndektsv4rrffq69g5fav").unwrap();
        assert_eq!(r.to_string(), "01arz3ndektsv4rrffq69g5fav");
    }

    #[test]
    fn reading_is_case_blind_and_forgives_the_look_alikes() {
        let r = Ref::parse("01arz3ndektsv4rrffq69g5fav").unwrap();
        assert_eq!(Ref::parse("01ARZ3NDEKTSV4RRFFQ69G5FAV"), Some(r));
        assert_eq!(
            Ref::parse("0iarz3ndektsv4rrffq69g5fav"),
            Some(Ref::parse("01arz3ndektsv4rrffq69g5fav").unwrap())
        );
        assert_eq!(
            Ref::parse("oLarz3ndektsv4rrffq69g5fav"),
            Ref::parse("01arz3ndektsv4rrffq69g5fav")
        );
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "",
            "01arz3ndektsv4rrffq69g5fa",
            "01arz3ndektsv4rrffq69g5favv",
            "01arz3ndektsv4rrffq69g5fau",
            "01arz3ndektsv4rrffq69g5fa-",
            "81arz3ndektsv4rrffq69g5fav",
            "01arz3ndektsv4rrffq69g5fé",
        ] {
            assert_eq!(Ref::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn uris_read_and_print() {
        let r = Ref::parse("01arz3ndektsv4rrffq69g5fav").unwrap();
        let text = "bookmole://passage/01arz3ndektsv4rrffq69g5fav";
        assert_eq!(
            Uri::parse(text),
            Some(Uri::Entity(EntityUri::new(RefKind::Passage, r)))
        );
        assert_eq!(EntityUri::new(RefKind::Passage, r).to_string(), text);
        let heading = Uri::parse("BOOKMOLE://Note/01ARZ3NDEKTSV4RRFFQ69G5FAV#Dorothea%27s%20error");
        assert_eq!(
            heading,
            Some(Uri::Entity(EntityUri {
                kind: RefKind::Note,
                reference: r,
                fragment: Some(Fragment::Heading("Dorothea's error".into())),
            }))
        );
        let Some(Uri::Entity(e)) = heading else {
            unreachable!()
        };
        assert_eq!(
            e.to_string(),
            "bookmole://note/01arz3ndektsv4rrffq69g5fav#Dorothea's%20error"
        );
        assert_eq!(
            Uri::parse("bookmole://note/01arz3ndektsv4rrffq69g5fav#^p-12ab"),
            Some(Uri::Entity(EntityUri {
                kind: RefKind::Note,
                reference: r,
                fragment: Some(Fragment::Block("p-12ab".into())),
            }))
        );
    }

    #[test]
    fn a_kind_this_build_does_not_know_is_kept_not_refused() {
        assert_eq!(
            Uri::parse("bookmole://canvas/7?x=1#^a"),
            Some(Uri::Other {
                kind: "canvas".into(),
                rest: "7?x=1#^a".into()
            })
        );
        assert_eq!(Uri::parse("https://example.org/passage/x"), None);
        assert_eq!(Uri::parse("bookmole://passage/not-a-ref"), None);
        assert_eq!(Uri::parse("bookmole://"), None);
        assert_eq!(
            Uri::parse("bookmole://note/01arz3ndektsv4rrffq69g5fav#^"),
            None
        );
    }

    #[test]
    fn a_bare_reference_or_a_uri_names_something() {
        let r = Ref::parse("01arz3ndektsv4rrffq69g5fav").unwrap();
        assert_eq!(
            RefText::parse(" 01ARZ3NDEKTSV4RRFFQ69G5FAV "),
            Some(RefText::Bare(r))
        );
        assert!(matches!(
            RefText::parse("bookmole://list/01arz3ndektsv4rrffq69g5fav"),
            Some(RefText::Uri(Uri::Entity(_)))
        ));
        assert_eq!(RefText::parse("middlemarch"), None);
    }

    fn fragment() -> impl Strategy<Value = Option<Fragment>> {
        prop_oneof![
            Just(None),
            "\\PC{1,24}".prop_map(|h| Some(Fragment::Heading(h))),
            "[A-Za-z0-9-]{1,16}".prop_map(|b| Some(Fragment::Block(b))),
        ]
        .prop_filter(
            "a heading that begins with ^ reads as a block",
            |f| !matches!(f, Some(Fragment::Heading(h)) if h.starts_with('^')),
        )
    }

    proptest! {
        #[test]
        fn a_reference_round_trips(bytes in any::<[u8; 16]>()) {
            let r = Ref(bytes);
            let text = r.to_string();
            prop_assert_eq!(text.len(), REF_LEN);
            prop_assert_eq!(Ref::parse(&text), Some(r));
            prop_assert_eq!(Ref::parse(&text.to_ascii_uppercase()), Some(r));
        }

        #[test]
        fn a_uri_round_trips(bytes in any::<[u8; 16]>(), k in 0usize..4, f in fragment()) {
            let uri = EntityUri { kind: RefKind::ALL[k], reference: Ref(bytes), fragment: f };
            let text = uri.to_string();
            prop_assert!(!text.contains(' ') && !text.contains('(') && !text.contains(')'));
            prop_assert_eq!(Uri::parse(&text), Some(Uri::Entity(uri)));
        }

        #[test]
        fn no_text_panics(text in "\\PC{0,64}") {
            let _ = RefText::parse(&text);
            let _ = Uri::parse(&format!("bookmole://{text}"));
        }
    }
}
