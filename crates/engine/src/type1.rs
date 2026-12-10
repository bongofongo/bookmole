//! The encoding a Type 1 font program gives its own codes. A font whose dictionary names no
//! encoding and no map to Unicode reads as its program says, and TeX's symbol fonts say
//! something quite unlike the standard encoding: `f` and `g` there are the two braces.

use lopdf::{Dictionary, Document};

use crate::preview::{Budget, MAX_FONT_BYTES, decode_charged, deref, number, take};

/// Tokens read after `/Encoding`; a table of 256 codes takes about a thousand.
const MAX_ENCODING_TOKENS: usize = 4096;
pub(crate) const MAX_GLYPH_NAME_BYTES: usize = 64;

/// What a font's own program says its codes are.
pub(crate) enum BuiltIn {
    Table(Box<[Option<char>; 256]>),
    /// The standard encoding, because the program says so.
    Standard,
    /// No program is in the file.
    Absent,
    /// A program is in the file and could not be read; its codes are not known.
    Unread,
}

/// The built-in encoding of the simple font `dict`, its program inflated under the file's budget.
pub(crate) fn built_in_encoding(doc: &Document, dict: &Dictionary, budget: &mut Budget) -> BuiltIn {
    let Some(descriptor) = dict
        .get(b"FontDescriptor")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_dict().ok())
    else {
        return BuiltIn::Absent;
    };
    // A TrueType or compact program keeps its encoding in tables this module does not read.
    if descriptor.has(b"FontFile2") || descriptor.has(b"FontFile3") {
        return BuiltIn::Unread;
    }
    let Some(file) = descriptor.get(b"FontFile").ok() else {
        return BuiltIn::Absent;
    };
    let Some(file) = deref(doc, file).and_then(|o| o.as_stream().ok()) else {
        return BuiltIn::Unread;
    };
    // The encoding is near the start of the program, so only that much is inflated: a whole
    // program may be megabytes of outlines.
    let Some(bytes) = start_of(doc, file, &mut budget.font_bytes) else {
        return BuiltIn::Unread;
    };
    // `/Length1` is the part written in the clear; the encoding is always in it.
    let clear = file
        .dict
        .get(b"Length1")
        .ok()
        .and_then(|o| number(doc, o))
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map_or(bytes.len(), |n| (n as usize).min(bytes.len()));
    parse(&bytes[..clear])
}

/// The first [`MAX_FONT_BYTES`] of a stream as written before its filter, or all of it when it
/// is shorter, each byte read or written charged to `left`, as
/// [`crate::preview::decode_charged`] charges a stream: a program that inflates to little still
/// takes its whole length to inflate. `None` where the filter is not one this module inflates
/// part of and the whole is over the cap, or `left` runs out.
fn start_of(doc: &Document, stream: &lopdf::Stream, left: &mut usize) -> Option<Vec<u8>> {
    let limit = MAX_FONT_BYTES.min(*left);
    if limit == 0 {
        return None;
    }
    let filter = stream.dict.get(b"Filter").ok().and_then(|o| deref(doc, o));
    let filter = match filter {
        Some(lopdf::Object::Array(a)) if a.len() == 1 => a.first().and_then(|f| deref(doc, f)),
        other => other,
    };
    let plain = !stream.dict.has(b"DecodeParms") && !stream.dict.has(b"DP");
    match filter {
        None => {
            let out = stream
                .content
                .get(..limit)
                .unwrap_or(&stream.content)
                .to_vec();
            take(left, out.len());
            Some(out)
        }
        Some(lopdf::Object::Name(n)) if n == b"FlateDecode" && plain => {
            use std::io::Read;
            let written = stream.content.get(..*left).unwrap_or(&stream.content);
            let mut inflate = flate2::read::ZlibDecoder::new(written);
            let mut out = Vec::new();
            // What inflates before a fault is still the start of the program.
            let _ = (&mut inflate).take(limit as u64).read_to_end(&mut out);
            let read = usize::try_from(inflate.total_in()).unwrap_or(usize::MAX);
            take(left, read.max(out.len()));
            (!out.is_empty()).then_some(out)
        }
        _ => match decode_charged(stream, MAX_FONT_BYTES, left) {
            Some(Ok(out)) => Some(out),
            _ => None,
        },
    }
}

/// One token of the program's clear text: a name (with its `/`) or a run of anything else.
fn tokens(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = 0;
    std::iter::from_fn(move || {
        while text.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let from = at;
        if from >= text.len() {
            return None;
        }
        at += 1;
        while text
            .get(at)
            .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'/')
        {
            at += 1;
        }
        Some(&text[from..at])
    })
}

/// Reads `/Encoding 256 array ... dup 102 /braceleft put ... def` from a program's clear text.
fn parse(clear: &[u8]) -> BuiltIn {
    let Some(at) = clear.windows(9).position(|w| w == b"/Encoding") else {
        return BuiltIn::Unread;
    };
    let mut table: Box<[Option<char>; 256]> = Box::new([None; 256]);
    let mut named = 0usize;
    let mut window: [&[u8]; 4] = [b""; 4];
    for (i, token) in tokens(&clear[at + 9..])
        .take(MAX_ENCODING_TOKENS)
        .enumerate()
    {
        if i == 0 && token == b"StandardEncoding" {
            return BuiltIn::Standard;
        }
        window = [window[1], window[2], window[3], token];
        if let [b"dup", code, name, b"put"] = window
            && let Some(code) = std::str::from_utf8(code)
                .ok()
                .and_then(|c| c.parse::<usize>().ok())
                .filter(|c| *c < 256)
            && let Some(name) = name.strip_prefix(b"/")
        {
            table[code] = glyph_char(name);
            named += 1;
        }
        // The array's own `def`; one inside it would follow a `put` only as `put def`.
        if token == b"def" && i > 0 {
            return if named > 0 {
                BuiltIn::Table(table)
            } else {
                BuiltIn::Unread
            };
        }
    }
    BuiltIn::Unread
}

/// The character a glyph name stands for; `None` where this module does not know the name, so
/// its line is refused rather than read wrongly.
pub(crate) fn glyph_char(name: &[u8]) -> Option<char> {
    if name.len() > MAX_GLYPH_NAME_BYTES {
        return None;
    }
    let name = std::str::from_utf8(name).ok()?;
    // `a.alt`, `one.oldstyle`: a variant reads as its base.
    let name = match name.split_once('.') {
        Some(("", _)) => return None,
        Some((base, _)) => base,
        None => name,
    };
    if let [letter] = name.as_bytes()
        && letter.is_ascii_alphabetic()
    {
        return Some(char::from(*letter));
    }
    if let Some(hex) = name.strip_prefix("uni").filter(|h| h.len() == 4)
        && let Some(ch) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
    {
        return Some(ch);
    }
    if let Some(hex) = name
        .strip_prefix('u')
        .filter(|h| (4..=6).contains(&h.len()))
        && let Some(ch) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
    {
        return Some(ch);
    }
    NAMES
        .binary_search_by(|(n, _)| (*n).cmp(name))
        .ok()
        .map(|i| NAMES[i].1)
}

/// Glyph names of the Adobe Glyph List that text and TeX's math fonts use, sorted by name.
const NAMES: &[(&str, char)] = &[
    ("AE", 'Æ'),
    ("Delta", 'Δ'),
    ("Euro", '€'),
    ("Gamma", 'Γ'),
    ("Ifractur", 'ℑ'),
    ("Lambda", 'Λ'),
    ("Lslash", 'Ł'),
    ("OE", 'Œ'),
    ("Omega", 'Ω'),
    ("Oslash", 'Ø'),
    ("Phi", 'Φ'),
    ("Pi", 'Π'),
    ("Psi", 'Ψ'),
    ("Rfractur", 'ℜ'),
    ("Sigma", 'Σ'),
    ("Theta", 'Θ'),
    ("Upsilon", 'Υ'),
    ("Xi", 'Ξ'),
    ("acute", '´'),
    ("ae", 'æ'),
    ("aleph", 'ℵ'),
    ("alpha", 'α'),
    ("ampersand", '&'),
    ("angbracketleft", '⟨'),
    ("angbracketright", '⟩'),
    ("approxequal", '≈'),
    ("arrowboth", '↔'),
    ("arrowbothv", '↕'),
    ("arrowdblboth", '⇔'),
    ("arrowdblbothv", '⇕'),
    ("arrowdbldown", '⇓'),
    ("arrowdblleft", '⇐'),
    ("arrowdblright", '⇒'),
    ("arrowdblup", '⇑'),
    ("arrowdown", '↓'),
    ("arrowleft", '←'),
    ("arrownortheast", '↗'),
    ("arrownorthwest", '↖'),
    ("arrowright", '→'),
    ("arrowsoutheast", '↘'),
    ("arrowsouthwest", '↙'),
    ("arrowup", '↑'),
    ("asciicircum", '^'),
    ("asciitilde", '~'),
    ("asterisk", '*'),
    ("asteriskmath", '∗'),
    ("at", '@'),
    ("backslash", '\\'),
    ("bar", '|'),
    ("bardbl", '∥'),
    ("beta", 'β'),
    ("braceleft", '{'),
    ("braceright", '}'),
    ("bracketleft", '['),
    ("bracketright", ']'),
    ("breve", '˘'),
    ("bullet", '•'),
    ("caron", 'ˇ'),
    ("cedilla", '¸'),
    ("ceilingleft", '⌈'),
    ("ceilingright", '⌉'),
    ("cent", '¢'),
    ("chi", 'χ'),
    ("circledivide", '⊘'),
    ("circledot", '⊙'),
    ("circleminus", '⊖'),
    ("circlemultiply", '⊗'),
    ("circleplus", '⊕'),
    ("circumflex", 'ˆ'),
    ("club", '♣'),
    ("colon", ':'),
    ("comma", ','),
    ("copyright", '©'),
    ("dagger", '†'),
    ("daggerdbl", '‡'),
    ("degree", '°'),
    ("delta", 'δ'),
    ("diamond", '♢'),
    ("diamondmath", '⋄'),
    ("dieresis", '¨'),
    ("divide", '÷'),
    ("dollar", '$'),
    ("dotaccent", '˙'),
    ("dotlessi", 'ı'),
    ("dotlessj", 'ȷ'),
    ("eight", '8'),
    ("element", '∈'),
    ("ellipsis", '…'),
    ("emdash", '—'),
    ("emptyset", '∅'),
    ("endash", '–'),
    ("epsilon", 'ε'),
    ("epsilon1", 'ϵ'),
    ("equal", '='),
    ("equivalence", '≡'),
    ("equivasymptotic", '≍'),
    ("eta", 'η'),
    ("exclam", '!'),
    ("exclamdown", '¡'),
    ("existential", '∃'),
    ("ff", '\u{FB00}'),
    ("ffi", '\u{FB03}'),
    ("ffl", '\u{FB04}'),
    ("fi", '\u{FB01}'),
    ("five", '5'),
    ("fl", '\u{FB02}'),
    ("flat", '♭'),
    ("floorleft", '⌊'),
    ("floorright", '⌋'),
    ("follows", '≻'),
    ("followsequal", '⪰'),
    ("four", '4'),
    ("fraction", '⁄'),
    ("gamma", 'γ'),
    ("germandbls", 'ß'),
    ("grave", '`'),
    ("greater", '>'),
    ("greaterequal", '≥'),
    ("greatermuch", '≫'),
    ("guillemotleft", '«'),
    ("guillemotright", '»'),
    ("guilsinglleft", '‹'),
    ("guilsinglright", '›'),
    ("heart", '♡'),
    ("hungarumlaut", '˝'),
    ("hyphen", '-'),
    ("infinity", '∞'),
    ("integral", '∫'),
    ("intersection", '∩'),
    ("intersectionsq", '⊓'),
    ("iota", 'ι'),
    ("kappa", 'κ'),
    ("lambda", 'λ'),
    ("latticetop", '⊤'),
    ("less", '<'),
    ("lessequal", '≤'),
    ("lessmuch", '≪'),
    ("logicaland", '∧'),
    ("logicalnot", '¬'),
    ("logicalor", '∨'),
    ("lscript", 'ℓ'),
    ("lslash", 'ł'),
    ("macron", '¯'),
    ("minus", '−'),
    ("minusplus", '∓'),
    ("mu", 'μ'),
    ("multiply", '×'),
    ("nabla", '∇'),
    ("natural", '♮'),
    ("nine", '9'),
    ("notequal", '≠'),
    ("nu", 'ν'),
    ("numbersign", '#'),
    ("oe", 'œ'),
    ("ogonek", '˛'),
    ("omega", 'ω'),
    ("omega1", 'ϖ'),
    ("omicron", 'ο'),
    ("one", '1'),
    ("openbullet", '◦'),
    ("ordfeminine", 'ª'),
    ("ordmasculine", 'º'),
    ("oslash", 'ø'),
    ("owner", '∋'),
    ("paragraph", '¶'),
    ("parenleft", '('),
    ("parenright", ')'),
    ("partialdiff", '∂'),
    ("percent", '%'),
    ("period", '.'),
    ("periodcentered", '·'),
    ("perpendicular", '⊥'),
    ("perthousand", '‰'),
    ("phi", 'φ'),
    ("phi1", 'ϕ'),
    ("pi", 'π'),
    ("pi1", 'ϖ'),
    ("plus", '+'),
    ("plusminus", '±'),
    ("precedes", '≺'),
    ("precedesequal", '⪯'),
    ("prime", '′'),
    ("product", '∏'),
    ("propersubset", '⊂'),
    ("propersuperset", '⊃'),
    ("proportional", '∝'),
    ("psi", 'ψ'),
    ("question", '?'),
    ("questiondown", '¿'),
    ("quotedbl", '"'),
    ("quotedblbase", '„'),
    ("quotedblleft", '“'),
    ("quotedblright", '”'),
    ("quoteleft", '‘'),
    ("quoteright", '’'),
    ("quotesinglbase", '‚'),
    ("quotesingle", '\''),
    ("radical", '√'),
    ("reflexsubset", '⊆'),
    ("reflexsuperset", '⊇'),
    ("registered", '®'),
    ("rho", 'ρ'),
    ("rho1", 'ϱ'),
    ("ring", '˚'),
    ("section", '§'),
    ("semicolon", ';'),
    ("seven", '7'),
    ("sharp", '♯'),
    ("sigma", 'σ'),
    ("sigma1", 'ς'),
    ("similar", '∼'),
    ("similarequal", '≃'),
    ("six", '6'),
    ("slash", '/'),
    ("space", ' '),
    ("spade", '♠'),
    ("star", '⋆'),
    ("sterling", '£'),
    ("subsetsqequal", '⊑'),
    ("summation", '∑'),
    ("supersetsqequal", '⊒'),
    ("tau", 'τ'),
    ("theta", 'θ'),
    ("theta1", 'ϑ'),
    ("three", '3'),
    ("tilde", '˜'),
    ("trademark", '™'),
    ("triangle", '△'),
    ("triangleinv", '▽'),
    ("triangleleft", '◁'),
    ("triangleright", '▷'),
    ("turnstileleft", '⊢'),
    ("turnstileright", '⊣'),
    ("two", '2'),
    ("underscore", '_'),
    ("union", '∪'),
    ("unionmulti", '⊎'),
    ("unionsq", '⊔'),
    ("universal", '∀'),
    ("upsilon", 'υ'),
    ("weierstrass", '℘'),
    ("wreathproduct", '≀'),
    ("xi", 'ξ'),
    ("yen", '¥'),
    ("zero", '0'),
    ("zeta", 'ζ'),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn table(clear: &str) -> Option<Box<[Option<char>; 256]>> {
        match parse(clear.as_bytes()) {
            BuiltIn::Table(t) => Some(t),
            _ => None,
        }
    }

    /// The names are searched by halving, which only a sorted list answers.
    #[test]
    fn the_glyph_names_are_sorted_and_each_is_found() {
        assert!(NAMES.windows(2).all(|w| w[0].0 < w[1].0));
        for (name, ch) in NAMES {
            assert_eq!(glyph_char(name.as_bytes()), Some(*ch), "{name}");
        }
    }

    #[test]
    fn a_program_s_table_is_read_as_written() {
        let t = table(
            "%!PS-AdobeFont-1.0: CMSY10\n/FontName /CMSY10 def\n\
             /Encoding 256 array\n0 1 255 {1 index exch /.notdef put} for\n\
             dup 102 /braceleft put\ndup 103/braceright put\ndup 33 /arrowright put\n\
             dup 65 /A put\ndup 12 /fi put\ndup 200 /uni2032 put\ndup 201 /a.alt put\n\
             dup 202 /summationdisplay put\ndup 203 /.notdef put\n\
             readonly def\n/FontBBox{-29 -960 1116 775}readonly def\ncurrentfile eexec",
        )
        .unwrap();
        assert_eq!(t[102], Some('{'));
        assert_eq!(t[103], Some('}'), "a name set against its code");
        assert_eq!(t[33], Some('→'));
        assert_eq!(t[65], Some('A'));
        assert_eq!(t[12], Some('\u{FB01}'));
        assert_eq!(t[200], Some('′'));
        assert_eq!(t[201], Some('a'));
        assert_eq!(t[202], None, "a name this module does not know");
        assert_eq!(t[203], None);
        assert_eq!(t[104], None, "a code the program does not name");
    }

    #[test]
    fn a_program_that_names_the_standard_encoding_says_so() {
        assert!(matches!(
            parse(b"/FontName /Body def /Encoding StandardEncoding def currentfile eexec"),
            BuiltIn::Standard
        ));
    }

    /// No encoding, one that never ends, one with no entry, and one past the cap: none is read,
    /// and none takes more than the cap's tokens to refuse.
    #[test]
    fn a_program_that_cannot_be_read_gives_no_table() {
        assert!(matches!(parse(b"/FontName /Body def"), BuiltIn::Unread));
        assert!(matches!(
            parse(b"/Encoding 256 array dup 65 /A put"),
            BuiltIn::Unread
        ));
        assert!(matches!(
            parse(b"/Encoding 256 array readonly def"),
            BuiltIn::Unread
        ));
        let mut long = String::from("/Encoding 256 array ");
        for _ in 0..MAX_ENCODING_TOKENS {
            long.push_str("dup 65 /A put ");
        }
        long.push_str("def");
        assert!(matches!(parse(long.as_bytes()), BuiltIn::Unread));
        assert!(table("/Encoding 256 array dup 999 /A put dup 66 /B put def").is_some());
    }
}
