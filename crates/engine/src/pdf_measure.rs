//! What lopdf would build from a file, measured before it is asked to. lopdf parses every object
//! the cross-reference names, and every object of each object stream, before any cap of this
//! crate applies: at a hundred bytes and more a value, a few megabytes of empty arrays take
//! gigabytes, and an object named by a million entries is parsed a million times. This walks
//! what lopdf 0.44 walks when it loads a file, by its grammar, and counts; a file past a limit
//! here is refused before lopdf reads it. Where this cannot tell what lopdf would do, it counts
//! the more costly, or refuses.

use std::collections::{BTreeMap, HashMap, HashSet};

use lopdf::{Dictionary, Document, EncryptionState, Object, Stream};

/// Why a file is refused unread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unmeasured {
    /// lopdf would hold, parse or decode more for it than this crate allows, or follow lookups
    /// deeper than its stack is sure to allow.
    TooLarge,
    /// Encrypted, with objects inside object streams, and its encryption dictionary is not one
    /// this module can read: what lopdf would parse there cannot be measured.
    Encrypted,
}

type Measured<T> = Result<T, Unmeasured>;

/// What lopdf may hold of one file's objects, as this module reckons it. The reckoning is above
/// what lopdf 0.44 takes for every shape of object measured, at most about 0.8 of it (many empty
/// arrays; dictionaries of one key, nested or not, about 0.7), so a file of those shapes at this
/// cap peaks near 600 MB. A shape lopdf holds more of than is reckoned here peaks higher: this
/// reckons lopdf's memory and does not bound it. Raising it raises every peak.
const MAX_HELD_BYTES: usize = 768 << 20;
/// Values lopdf may parse for one file, an object's each time it is parsed again.
const MAX_PARSED_VALUES: usize = 20_000_000;
/// Bytes lopdf may look through for one file, an object's each time it is read again.
const MAX_SCANNED_BYTES: usize = 512 << 20;
/// Bytes of object and cross-reference streams lopdf may decode for one file.
const MAX_DECODED_BYTES: usize = 256 << 20;
/// Cross-reference entries lopdf may read for one file, in all its sections.
const MAX_XREF_ENTRIES: usize = 1_000_000;
/// Cross-reference sections followed through `/Prev`.
const MAX_SECTIONS: usize = 1024;
/// Objects lopdf parses inside one another to find a stream's length: it recurses for each.
const MAX_LOOKUP_DEPTH: usize = 6;
/// Arrays and dictionaries inside one another that lopdf parses (its `MAX_NESTING_DEPTH`).
const MAX_DEPTH: usize = 100;
/// Parentheses inside a string that lopdf parses (its `MAX_BRACKET`).
const MAX_BRACKETS: usize = 100;
/// Bytes of a dictionary value this module reads as a value, for the few entries that decide
/// how a stream is decoded or the file decrypted.
const MAX_SPAN_BYTES: usize = 64 << 10;
/// Widest field of a cross-reference stream: lopdf allocates each field's width.
const MAX_FIELD_WIDTH: usize = 8;
/// Bytes of one row of a PNG predictor. lopdf allocates two rows, zeroed, before it reads a
/// byte of the stream, at whatever width its parameters give.
const MAX_PREDICTOR_ROW: usize = 1 << 20;

/// One value held: lopdf's `Object` is about 112 bytes, and a list grown by doubling may hold
/// room for as many again.
const VALUE_BYTES: usize = 256;
/// An array lopdf parses starts with room for four values.
const ARRAY_BYTES: usize = 512;
/// The least a name or a string allocates, beside its bytes. lopdf grows its bytes a few at a
/// time, so they hold up to twice their length.
const TEXT_BYTES: usize = 32;
/// A dictionary entry beyond its value: its key, and its place in the map.
const ENTRY_BYTES: usize = 128;
/// A dictionary's first entry, beyond [`ENTRY_BYTES`]: lopdf's map then makes room for three
/// entries and their index, about 550 bytes, which a dictionary of one key never fills.
const DICT_BYTES: usize = 512;
/// An object's number and value, as lopdf lists the objects it loads.
const SLOT_BYTES: usize = std::mem::size_of::<((u32, u16), Object)>();
/// An object lopdf loads, beyond its value: lopdf collects one for each cross-reference entry
/// in a list grown by doubling, with room for up to three while it grows, then maps them.
const OBJECT_BYTES: usize = 4 * SLOT_BYTES;
/// An object of an object stream, beyond [`OBJECT_BYTES`]: lopdf lists the objects of every
/// object stream together before it adds them to the document.
const PACKED_BYTES: usize = 3 * SLOT_BYTES;
/// One cross-reference entry: lopdf lists a section's entries, maps them, then merges the maps.
const XREF_ENTRY_BYTES: usize = 128;
/// One entry of a cross-reference table, free or not, in the list lopdf reads before it maps the
/// entries in use: twelve bytes, in a list that may have doubled.
const LISTED_ENTRY_BYTES: usize = 24;
/// One number of an object stream's index: lopdf lists them, eight bytes each, in a list
/// grown by doubling.
const INDEX_NUMBER_BYTES: usize = 24;

fn is_white(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0 | 0x0C)
}

fn is_regular(b: u8) -> bool {
    !is_white(b)
        && !matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

/// Past white space and comments, as lopdf skips them.
fn skip_space(buf: &[u8], mut at: usize) -> usize {
    loop {
        match buf.get(at) {
            Some(b) if is_white(*b) => at += 1,
            Some(b'%') => {
                while buf.get(at).is_some_and(|b| *b != b'\r' && *b != b'\n') {
                    at += 1;
                }
            }
            _ => return at,
        }
    }
}

fn digits(buf: &[u8], mut at: usize) -> usize {
    while buf.get(at).is_some_and(u8::is_ascii_digit) {
        at += 1;
    }
    at
}

/// The unsigned number of type `T` at `at`, and where it ends.
fn unsigned<T: std::str::FromStr>(buf: &[u8], at: usize) -> Option<(T, usize)> {
    let end = digits(buf, at);
    if end == at {
        return None;
    }
    let n = std::str::from_utf8(buf.get(at..end)?).ok()?.parse().ok()?;
    Some((n, end))
}

/// Where lopdf's number starting at `at` ends: `[+-]`, then digits with a point among or before
/// them.
fn number_end(buf: &[u8], at: usize) -> Option<usize> {
    let mut p = at;
    if matches!(buf.get(p), Some(b'+' | b'-')) {
        p += 1;
    }
    let whole = digits(buf, p);
    if buf.get(whole) == Some(&b'.') {
        let fraction = digits(buf, whole + 1);
        return (whole > p || fraction > whole + 1).then_some(fraction);
    }
    (whole > p).then_some(whole)
}

/// lopdf's integer at `at`: a number with no point, as an `i64`.
fn integer(buf: &[u8], at: usize) -> Option<(i64, usize)> {
    let mut p = at;
    if matches!(buf.get(p), Some(b'+' | b'-')) {
        p += 1;
    }
    let end = digits(buf, p);
    if end == p || buf.get(end) == Some(&b'.') {
        return None;
    }
    let n = std::str::from_utf8(buf.get(at..end)?).ok()?.parse().ok()?;
    Some((n, end))
}

/// The reference `N G R` at `at`, and where it ends.
fn reference(buf: &[u8], at: usize) -> Option<((u32, u16), usize)> {
    let (number, p) = unsigned::<u32>(buf, at)?;
    let (generation, p) = unsigned::<u16>(buf, skip_space(buf, p))?;
    let p = skip_space(buf, p);
    (buf.get(p) == Some(&b'R')).then_some(((number, generation), p + 1))
}

/// Where a name starting at its `/` ends.
fn name_end(buf: &[u8], at: usize) -> usize {
    let mut p = at + 1;
    loop {
        match buf.get(p) {
            Some(b'#')
                if buf.get(p + 1).is_some_and(u8::is_ascii_hexdigit)
                    && buf.get(p + 2).is_some_and(u8::is_ascii_hexdigit) =>
            {
                p += 3;
            }
            Some(b) if *b != b'#' && is_regular(*b) => p += 1,
            _ => return p,
        }
    }
}

/// A name's bytes as lopdf reads them, each `#xx` the byte it stands for; `None` past `limit`
/// bytes as written.
fn name_bytes(buf: &[u8], at: usize, end: usize, limit: usize) -> Option<Vec<u8>> {
    let written = buf.get(at + 1..end)?;
    if written.len() > limit {
        return None;
    }
    let mut out = Vec::with_capacity(written.len());
    let mut p = 0;
    while let Some(&b) = written.get(p) {
        let escaped = (b == b'#')
            .then(|| written.get(p + 1..p + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match escaped {
            Some(byte) => {
                out.push(byte);
                p += 3;
            }
            None => {
                out.push(b);
                p += 1;
            }
        }
    }
    Some(out)
}

/// Where a string in parentheses starting at its `(` ends, as lopdf reads one.
fn literal_end(buf: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut p = at;
    loop {
        match buf.get(p)? {
            b'(' => {
                depth += 1;
                if depth > MAX_BRACKETS + 1 {
                    return None;
                }
                p += 1;
            }
            b')' => {
                depth -= 1;
                p += 1;
                if depth == 0 {
                    return Some(p);
                }
            }
            b'\\' => p += 2,
            _ => p += 1,
        }
    }
}

/// Where a string in angle brackets starting at its `<` ends.
fn hex_end(buf: &[u8], at: usize) -> Option<usize> {
    let mut p = at + 1;
    loop {
        match buf.get(p)? {
            b'>' => return Some(p + 1),
            b if b.is_ascii_hexdigit() || is_white(*b) => p += 1,
            _ => return None,
        }
    }
}

/// What an object is, for a stream's length looked up in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Loose {
    Int(i64),
    Ref,
    #[default]
    Other,
}

fn loose(buf: &[u8], at: usize) -> Loose {
    if reference(buf, at).is_some() {
        Loose::Ref
    } else if let Some((n, _)) = integer(buf, at) {
        Loose::Int(n)
    } else {
        Loose::Other
    }
}

/// What parsing one object costs, and where it ends.
#[derive(Debug, Clone, Copy, Default)]
struct Counted {
    values: usize,
    held: usize,
    end: usize,
    /// lopdf parses it whole; otherwise it fails where this stopped.
    whole: bool,
}

/// The longest of [`KEYS`].
const MAX_KEY_BYTES: usize = 11;

/// The entries of an object's own dictionary that say how lopdf reads its stream, and of a
/// trailer, where lopdf finds the rest.
const KEYS: [&[u8]; 12] = [
    b"Length",
    b"Type",
    b"Filter",
    b"DecodeParms",
    b"First",
    b"W",
    b"Index",
    b"Size",
    b"Prev",
    b"XRefStm",
    b"Encrypt",
    b"ID",
];

/// The [`KEYS`] of one dictionary: by name, where each value starts and ends.
#[derive(Debug, Default)]
struct Keys {
    found: Vec<(&'static [u8], usize, usize)>,
}

impl Keys {
    fn span<'b>(&self, buf: &'b [u8], key: &[u8]) -> Option<&'b [u8]> {
        let (_, from, to) = self.found.iter().rev().find(|(k, _, _)| *k == key)?;
        buf.get(*from..*to)
    }

    /// The value as lopdf reads it; an error where it is there and this module cannot read it.
    fn value(&self, buf: &[u8], key: &[u8]) -> Measured<Option<Object>> {
        match self.span(buf, key) {
            None => Ok(None),
            Some(span) => operand(span).map(Some).ok_or(Unmeasured::TooLarge),
        }
    }

    fn integer(&self, buf: &[u8], key: &[u8]) -> Option<i64> {
        let span = self.span(buf, key)?;
        integer(span, 0)
            .filter(|(_, end)| *end == span.len())
            .map(|(n, _)| n)
    }

    fn reference(&self, buf: &[u8], key: &[u8]) -> Option<(u32, u16)> {
        let span = self.span(buf, key)?;
        reference(span, 0)
            .filter(|(_, end)| *end == span.len())
            .map(|(id, _)| id)
    }

    fn names(&self, buf: &[u8], key: &[u8], name: &[u8]) -> bool {
        let Some(span) = self.span(buf, key) else {
            return false;
        };
        span.first() == Some(&b'/')
            && name_end(span, 0) == span.len()
            && name_bytes(span, 0, span.len(), 3 * name.len()).as_deref() == Some(name)
    }

    fn integers(&self, buf: &[u8], key: &[u8]) -> Measured<Option<Vec<i64>>> {
        Ok(match self.value(buf, key)? {
            Some(Object::Array(items)) => items.iter().map(|o| o.as_i64().ok()).collect(),
            _ => None,
        })
    }
}

/// A value of a dictionary read with lopdf's own parser. Its content parser takes no
/// references, and lopdf reads a reference where these entries want something else as nothing,
/// so each becomes `null`.
fn operand(span: &[u8]) -> Option<Object> {
    if span.len() > MAX_SPAN_BYTES {
        return None;
    }
    let mut text = Vec::with_capacity(span.len() + 2);
    let mut p = 0;
    while let Some(&b) = span.get(p) {
        let end = match b {
            b'(' => literal_end(span, p)?,
            b'<' if span.get(p + 1) == Some(&b'<') => p + 2,
            b'<' => hex_end(span, p)?,
            b'/' => name_end(span, p),
            b'%' => {
                while span.get(p).is_some_and(|b| *b != b'\r' && *b != b'\n') {
                    p += 1;
                }
                text.push(b' ');
                continue;
            }
            b'0'..=b'9' => match reference(span, p) {
                Some((_, end)) => {
                    text.extend_from_slice(b"null");
                    p = end;
                    continue;
                }
                None => number_end(span, p).unwrap_or(p + 1),
            },
            _ => p + 1,
        };
        text.extend_from_slice(span.get(p..end)?);
        p = end;
    }
    text.extend_from_slice(b" x");
    let content = lopdf::content::Content::decode(&text).ok()?;
    let [op] = content.operations.as_slice() else {
        return None;
    };
    let [value] = op.operands.as_slice() else {
        return None;
    };
    Some(value.clone())
}

enum Frame {
    Array,
    Dict(Option<&'static [u8]>),
}

/// Counts the one value lopdf would parse at `at`, inside at most `depth` arrays and
/// dictionaries below it, recording the entries of its own dictionary that [`KEYS`] names.
fn count_object(buf: &[u8], at: usize, depth: usize, mut keys: Option<&mut Keys>) -> Counted {
    let mut c = Counted {
        end: at,
        ..Counted::default()
    };
    let mut stack: Vec<(Frame, usize)> = Vec::new();
    let mut pos = at;
    let mut want_key = false;
    loop {
        if !stack.is_empty() {
            pos = skip_space(buf, pos);
        }
        c.end = pos;
        let Some(&b) = buf.get(pos) else {
            return c;
        };
        let from;
        if want_key && buf.get(pos..pos + 2) == Some(b">>".as_slice()) {
            let Some((Frame::Dict(_), start)) = stack.pop() else {
                return c;
            };
            pos += 2;
            from = start;
        } else if want_key {
            if b != b'/' || stack.len() > depth {
                return c;
            }
            let end = name_end(buf, pos);
            c.held += ENTRY_BYTES + TEXT_BYTES + 2 * (end - pos);
            if let Some((Frame::Dict(_), start)) = stack.last()
                && skip_space(buf, start + 2) == pos
            {
                c.held += DICT_BYTES;
            }
            let wanted = name_bytes(buf, pos, end, 3 * MAX_KEY_BYTES)
                .and_then(|name| KEYS.iter().find(|k| **k == name.as_slice()).copied());
            if let Some((Frame::Dict(key), _)) = stack.last_mut() {
                *key = wanted;
            }
            pos = end;
            want_key = false;
            continue;
        } else if b == b']' {
            let Some((Frame::Array, start)) = stack.pop() else {
                return c;
            };
            pos += 1;
            from = start;
        } else {
            if stack.len() > depth {
                return c;
            }
            from = pos;
            if b == b'[' {
                c.values += 1;
                c.held += VALUE_BYTES + ARRAY_BYTES;
                stack.push((Frame::Array, pos));
                pos += 1;
                continue;
            }
            if buf.get(pos..pos + 2) == Some(b"<<".as_slice()) {
                c.values += 1;
                c.held += VALUE_BYTES;
                stack.push((Frame::Dict(None), pos));
                pos += 2;
                want_key = true;
                continue;
            }
            let end = match b {
                b'<' => hex_end(buf, pos),
                b'(' => literal_end(buf, pos),
                b'/' => Some(name_end(buf, pos)),
                b'0'..=b'9' => reference(buf, pos)
                    .map(|(_, end)| end)
                    .or_else(|| number_end(buf, pos)),
                b'+' | b'-' | b'.' => number_end(buf, pos),
                _ => [b"null".as_slice(), b"true", b"false"]
                    .iter()
                    .find(|k| buf.get(pos..pos + k.len()) == Some(**k))
                    .map(|k| pos + k.len()),
            };
            let Some(end) = end else {
                return c;
            };
            c.values += 1;
            c.held += VALUE_BYTES;
            if matches!(b, b'<' | b'(' | b'/') {
                c.held += TEXT_BYTES + 2 * (end - pos);
            }
            pos = end;
        }
        match stack.last_mut() {
            None => {
                c.end = pos;
                c.whole = true;
                return c;
            }
            Some((Frame::Dict(key), _)) => {
                let named = key.take();
                if let (1, Some(name), Some(keys)) = (stack.len(), named, keys.as_deref_mut()) {
                    keys.found.push((name, from, pos));
                }
                want_key = true;
            }
            Some((Frame::Array, _)) => want_key = false,
        }
    }
}

/// `N G obj` at `at` (after white space), as lopdf reads an object's header: the object's
/// number and generation, and where its value starts.
fn header(buf: &[u8], at: usize) -> Option<((u32, u16), usize)> {
    let (number, p) = unsigned::<u32>(buf, skip_space(buf, at))?;
    let (generation, p) = unsigned::<u16>(buf, skip_space(buf, p))?;
    let p = skip_space(buf, p);
    if buf.get(p..p + 3) != Some(b"obj".as_slice()) {
        return None;
    }
    Some(((number, generation), skip_space(buf, p + 3)))
}

/// Where the data of a stream whose dictionary ends at `end` starts, as lopdf finds it.
fn data_start(buf: &[u8], end: usize) -> Option<usize> {
    let p = skip_space(buf, end);
    if buf.get(p..p + 6) != Some(b"stream".as_slice()) {
        return None;
    }
    let mut p = p + 6;
    while matches!(buf.get(p), Some(b' ' | b'\t')) {
        p += 1;
    }
    line_break(buf, p)
}

/// Past the line break at `p`, as lopdf reads one: `\r\n`, `\n` or `\r`.
fn line_break(buf: &[u8], p: usize) -> Option<usize> {
    match (buf.get(p), buf.get(p + 1)) {
        (Some(b'\r'), Some(b'\n')) => Some(p + 2),
        (Some(b'\r' | b'\n'), _) => Some(p + 1),
        _ => None,
    }
}

/// How long the data of a stream of `length` bytes from `start` is, where lopdf takes it, and
/// where the `endstream` that must follow it ends.
fn data(buf: &[u8], start: usize, length: i64) -> Option<(usize, usize)> {
    let length = usize::try_from(length).ok()?;
    let mut p = start.checked_add(length)?;
    if p > buf.len() {
        return None;
    }
    if buf.get(p) == Some(&b'\r') {
        p += 1;
    }
    if buf.get(p) == Some(&b'\n') {
        p += 1;
    }
    (buf.get(p..p + 9) == Some(b"endstream".as_slice())).then_some((length, p + 9))
}

/// Bytes lopdf looks through after an object's value ends at `at`: white space and comments,
/// an `endobj`, and white space and comments again.
fn tail(buf: &[u8], at: usize) -> usize {
    let mut p = skip_space(buf, at);
    if buf.get(p..p + 6) == Some(b"endobj".as_slice()) {
        p = skip_space(buf, p + 6);
    }
    p - at
}

/// An object stream's objects as lopdf parses them: one for each pair of its index, a pair
/// parsed apart though several point at one object. Values, bytes scanned (as `end`) and held,
/// and what the object numbered `want` is, the last pair for it winning.
fn pairs(content: &[u8], first: usize, want: Option<u32>) -> Measured<(Counted, Loose)> {
    let mut total = Counted::default();
    let mut found = Loose::Other;
    let Some(index) = content
        .get(..first)
        .and_then(|b| std::str::from_utf8(b).ok())
    else {
        return Ok((total, found));
    };
    total.end = first;
    let mut numbers = index.split_whitespace().map(|n| n.parse::<u32>().ok());
    while let (Some(id), Some(offset)) = (numbers.next(), numbers.next()) {
        total.held += 2 * INDEX_NUMBER_BYTES;
        let (Some(id), Some(offset)) = (id, offset) else {
            continue;
        };
        let Some(at) = usize::try_from(offset)
            .ok()
            .and_then(|o| first.checked_add(o))
            .filter(|at| *at < content.len())
        else {
            continue;
        };
        let mut start = at;
        while content.get(start).is_some_and(u8::is_ascii_whitespace) {
            start += 1;
        }
        total.end += start - at;
        if start < content.len() {
            let counted = count_object(content, start, MAX_DEPTH - 1, None);
            total.values += counted.values;
            total.end += skip_space(content, counted.end) - start;
            total.held += counted.held + OBJECT_BYTES + PACKED_BYTES;
            if want == Some(id) {
                found = loose(content, start);
            }
        }
        if total.values > MAX_PARSED_VALUES
            || total.end > MAX_SCANNED_BYTES
            || total.held > MAX_HELD_BYTES
        {
            return Err(Unmeasured::TooLarge);
        }
    }
    Ok((total, found))
}

/// One entry of a cross-reference section.
#[derive(Debug, Clone, Copy)]
enum Entry {
    Normal { offset: usize, generation: u16 },
    Compressed { container: u32 },
}

/// A stream's length, as lopdf finds it while it parses the stream.
enum Length {
    Known(i64),
    /// None to find: the stream stays empty.
    Unknown,
    /// Looked up and not found while parsing; lopdf looks again once every object is loaded.
    Later((u32, u16)),
}

/// An object parsed where an entry points, as lopdf parses it there.
#[derive(Debug, Clone, Copy, Default)]
struct AtOffset {
    id: Option<(u32, u16)>,
    /// Values each parse of it parses, and bytes it looks through and decodes, with what it
    /// looks up to find its stream's length.
    values: usize,
    scanned: usize,
    decoded: usize,
    /// Bytes its value and stream data hold while it is loaded.
    held: usize,
    /// Bytes held for a while as it is parsed.
    transient: usize,
    /// Objects parsed one inside another to parse it.
    depth: usize,
    value: Loose,
    /// Where its stream's data starts, and how long it is.
    stream: Option<(usize, usize)>,
    objstm: bool,
    /// A stream whose length lopdf looks for again once every object is loaded: the
    /// reference, and where the data would start.
    later: Option<((u32, u16), usize)>,
}

/// What lopdf parses of one object stream while it loads: values, bytes scanned, bytes
/// decoded, and bytes held.
type Contents = (usize, usize, usize, usize);

struct Measure<'b> {
    buf: &'b [u8],
    max_stream: usize,
    held: usize,
    transient: usize,
    parsed: usize,
    scanned: usize,
    decoded: usize,
    xref_entries: usize,
    entries: BTreeMap<u32, Entry>,
    at_offset: HashMap<(usize, usize), AtOffset>,
    in_progress: Vec<u32>,
    encrypted: bool,
    state: Option<EncryptionState>,
    /// The object stream last looked in for a length: its number, decoded content, `/First`
    /// and what decoding it cost.
    container: Option<(u32, Vec<u8>, Option<usize>, usize)>,
}

impl Measure<'_> {
    fn check(&self) -> Measured<()> {
        if self.held.saturating_add(self.transient) > MAX_HELD_BYTES
            || self.parsed > MAX_PARSED_VALUES
            || self.scanned > MAX_SCANNED_BYTES
            || self.decoded > MAX_DECODED_BYTES
        {
            return Err(Unmeasured::TooLarge);
        }
        Ok(())
    }

    fn hold(&mut self, n: usize) -> Measured<()> {
        self.held = self.held.saturating_add(n);
        self.check()
    }

    /// One parse of what `cost` describes.
    fn charge(&mut self, cost: &AtOffset) -> Measured<()> {
        self.parsed = self.parsed.saturating_add(cost.values);
        self.scanned = self.scanned.saturating_add(cost.scanned);
        self.decoded = self.decoded.saturating_add(cost.decoded);
        self.transient = self.transient.max(cost.transient);
        self.check()
    }

    fn charge_contents(&mut self, (values, scanned, decoded, held): Contents) -> Measured<()> {
        self.charge(&AtOffset {
            values,
            scanned,
            decoded,
            ..AtOffset::default()
        })?;
        self.hold(held)
    }

    fn count_entry(&mut self) -> Measured<()> {
        self.xref_entries += 1;
        if self.xref_entries > MAX_XREF_ENTRIES {
            return Err(Unmeasured::TooLarge);
        }
        Ok(())
    }

    /// Where lopdf finds the first cross-reference section: `startxref` in the 25 bytes before
    /// the last `%%EOF` of the file's last 512 bytes, then a line break, a signed number between
    /// spaces, a line break and `%%EOF`. `None` where lopdf finds none, and so reads nothing.
    fn xref_start(&self) -> Option<usize> {
        let buf = self.buf;
        let tail = buf.len().saturating_sub(512);
        let eof = tail + buf.get(tail..)?.windows(5).rposition(|w| w == b"%%EOF")?;
        if eof <= 25 {
            return None;
        }
        let from = eof - 25;
        let at = from
            + buf
                .get(from..eof)?
                .windows(9)
                .rposition(|w| w == b"startxref")?;
        let spaces = |mut p: usize| {
            while buf.get(p) == Some(&b' ') {
                p += 1;
            }
            p
        };
        let mut p = at + 9;
        if buf.get(p) == Some(&b' ') {
            p += 1;
        }
        let (n, p) = integer(buf, spaces(line_break(buf, p)?))?;
        let p = line_break(buf, spaces(p))?;
        if buf.get(p..p + 5) != Some(b"%%EOF".as_slice()) {
            return None;
        }
        usize::try_from(n).ok().filter(|n| *n <= buf.len())
    }

    /// The sections lopdf reads, in its order: the one `startxref` names, then each `/Prev`,
    /// and after the first of those the first trailer's `/XRefStm`. An entry read first is
    /// kept. The first trailer's keys.
    fn sections(&mut self, first: usize) -> Measured<Option<Keys>> {
        let Some((trailer, mut entries)) = self.section(first)? else {
            return Ok(None);
        };
        let len = self.buf.len();
        let at = |n: Option<i64>| {
            n.and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n <= len)
        };
        let mut stream = at(trailer.integer(self.buf, b"XRefStm"));
        let mut prev = trailer.integer(self.buf, b"Prev");
        let mut seen = HashSet::new();
        while let Some(n) = prev {
            if !seen.insert(n) {
                break;
            }
            if seen.len() > MAX_SECTIONS {
                return Err(Unmeasured::TooLarge);
            }
            let Some((keys, more)) = at(Some(n)).map_or(Ok(None), |p| self.section(p))? else {
                break;
            };
            for (id, entry) in more {
                entries.entry(id).or_insert(entry);
            }
            if let Some((_, more)) = stream.take().map_or(Ok(None), |p| self.section(p))? {
                for (id, entry) in more {
                    entries.entry(id).or_insert(entry);
                }
            }
            prev = keys.integer(self.buf, b"Prev");
        }
        self.hold(entries.len().saturating_mul(XREF_ENTRY_BYTES))?;
        self.entries = entries;
        Ok(Some(trailer))
    }

    fn section(&mut self, at: usize) -> Measured<Option<(Keys, BTreeMap<u32, Entry>)>> {
        match self.table(at)? {
            Some(found) => Ok(Some(found)),
            None => self.xref_stream(at),
        }
    }

    /// A cross-reference table at `at` and its trailer. This reads a little more loosely than
    /// lopdf, which then reads nothing at all.
    fn table(&mut self, at: usize) -> Measured<Option<(Keys, BTreeMap<u32, Entry>)>> {
        let buf = self.buf;
        if buf.get(at..at + 4) != Some(b"xref".as_slice()) {
            return Ok(None);
        }
        let mut entries = BTreeMap::new();
        let mut p = at + 4;
        loop {
            p = skip_space(buf, p);
            let Some((start, q)) = unsigned::<usize>(buf, p) else {
                break;
            };
            let Some((_, q)) = (buf.get(q) == Some(&b' '))
                .then(|| unsigned::<u64>(buf, q + 1))
                .flatten()
            else {
                break;
            };
            p = skip_space(buf, q);
            let mut id = start;
            while let Some((offset, generation, kind, next)) = table_entry(buf, p) {
                self.count_entry()?;
                self.hold(LISTED_ENTRY_BYTES)?;
                if kind == b'n'
                    && let Ok(generation) = u16::try_from(generation)
                {
                    #[allow(clippy::cast_possible_truncation)]
                    let number = id as u32;
                    let offset = offset as usize;
                    entries.insert(number, Entry::Normal { offset, generation });
                }
                id = id.wrapping_add(1);
                p = next;
            }
        }
        let p = skip_space(buf, p);
        if buf.get(p..p + 7) != Some(b"trailer".as_slice()) {
            return Ok(None);
        }
        let from = skip_space(buf, p + 7);
        let mut keys = Keys::default();
        let trailer = count_object(buf, from, MAX_DEPTH, Some(&mut keys));
        self.held = self.held.saturating_add(trailer.held);
        self.parsed = self.parsed.saturating_add(trailer.values);
        self.check()?;
        if !trailer.whole || keys.integer(buf, b"Size").is_none() {
            return Ok(None);
        }
        Ok(Some((keys, entries)))
    }

    /// A cross-reference stream at `at`, read as lopdf reads one, and its dictionary's keys.
    fn xref_stream(&mut self, at: usize) -> Measured<Option<(Keys, BTreeMap<u32, Entry>)>> {
        let buf = self.buf;
        let Some((_, from)) = header(buf, at) else {
            return Ok(None);
        };
        let mut keys = Keys::default();
        let counted = count_object(buf, from, MAX_DEPTH, Some(&mut keys));
        self.held = self.held.saturating_add(counted.held);
        self.parsed = self.parsed.saturating_add(2 * counted.values);
        self.check()?;
        if !counted.whole || buf.get(from..from + 2) != Some(b"<<".as_slice()) {
            return Ok(None);
        }
        let Some(start) = data_start(buf, counted.end) else {
            return Ok(None);
        };
        // lopdf knows no other object here: a length not written out as an integer leaves the
        // stream empty, and lopdf reads its rows from nothing.
        let raw = match keys.integer(buf, b"Length") {
            Some(n) => match data(buf, start, n) {
                Some((len, _)) => buf.get(start..start + len).unwrap_or_default(),
                None => return Ok(None),
            },
            None => &[][..],
        };
        let rows = if keys.span(buf, b"Filter").is_some() {
            let (rows, decoded) = self.decoded_data(&keys, raw, None)?;
            self.decoded = self.decoded.saturating_add(decoded);
            self.check()?;
            rows
        } else {
            Some(raw.to_vec())
        };
        let (Some(rows), Some(size)) = (rows, keys.integer(buf, b"Size")) else {
            return Ok(None);
        };
        let Some(widths) = keys.integers(buf, b"W")? else {
            return Ok(None);
        };
        let [w0, w1, w2, ..] = widths.as_slice() else {
            return Ok(None);
        };
        let widths: Option<Vec<usize>> = [w0, w1, w2]
            .iter()
            .map(|w| usize::try_from(**w).ok())
            .collect();
        let Some(widths) = widths else {
            return Ok(None);
        };
        if widths.iter().any(|w| *w > MAX_FIELD_WIDTH) {
            return Err(Unmeasured::TooLarge);
        }
        let index = keys
            .integers(buf, b"Index")?
            .unwrap_or_else(|| vec![0, size]);
        let entries = self.xref_rows(&rows, &widths, &index)?;
        Ok(Some((keys, entries)))
    }

    /// The entries of a cross-reference stream's decoded `rows`, read field by field as lopdf
    /// reads them: an entry of unknown type is only its first field.
    fn xref_rows(
        &mut self,
        rows: &[u8],
        widths: &[usize],
        index: &[i64],
    ) -> Measured<BTreeMap<u32, Entry>> {
        let [w0, w1, w2] = *widths else {
            return Ok(BTreeMap::new());
        };
        let mut entries = BTreeMap::new();
        let mut cursor = 0usize;
        let mut read = |w: usize| -> Option<u32> {
            let bytes = rows.get(cursor..cursor.checked_add(w)?)?;
            cursor += w;
            Some(bytes.iter().fold(0u32, |v, b| (v << 8) + u32::from(*b)))
        };
        for pair in index.chunks_exact(2) {
            let [start, count] = *pair else {
                continue;
            };
            for j in 0..count {
                self.count_entry()?;
                #[allow(clippy::cast_possible_truncation)]
                let id = start.wrapping_add(j) as u32;
                let kind = if w0 > 0 { read(w0) } else { Some(1) };
                let entry = match kind {
                    Some(0) => read(w1).and(read(w2)).map(|_| None),
                    Some(1) => read(w1).and_then(|offset| {
                        let generation = if w2 > 0 { read(w2)? } else { 0 };
                        #[allow(clippy::cast_possible_truncation)]
                        let generation = generation as u16;
                        Some(Some(Entry::Normal {
                            offset: offset as usize,
                            generation,
                        }))
                    }),
                    Some(2) => read(w1).and_then(|container| {
                        read(w2)?;
                        Some(Some(Entry::Compressed { container }))
                    }),
                    Some(_) => Some(None),
                    None => None,
                };
                match entry {
                    Some(Some(entry)) => {
                        entries.insert(id, entry);
                    }
                    Some(None) => {}
                    // lopdf fails the whole section here, and reads nothing at all.
                    None => return Ok(entries),
                }
            }
        }
        Ok(entries)
    }

    /// A stream's data decoded as lopdf decodes it while loading, decrypted first for object
    /// `decrypt`. `None` where lopdf cannot decode it either; beside it, the bytes decoding
    /// costs, every filter's output counted. Refused where lopdf's predictor would allocate
    /// rows past [`MAX_PREDICTOR_ROW`].
    fn decoded_data(
        &self,
        keys: &Keys,
        raw: &[u8],
        decrypt: Option<(u32, u16)>,
    ) -> Measured<(Option<Vec<u8>>, usize)> {
        let mut dict = Dictionary::new();
        for key in [b"Type".as_slice(), b"Filter", b"DecodeParms"] {
            if let Some(value) = keys.value(self.buf, key)? {
                dict.set(key, value);
            }
        }
        let mut object = Object::Stream(Stream::new(dict, raw.to_vec()));
        if let (Some(id), Some(state)) = (decrypt, &self.state) {
            let _ = lopdf::encryption::decrypt_object(state, id, &mut object);
        }
        let Object::Stream(stream) = object else {
            return Ok((None, raw.len()));
        };
        let room = MAX_DECODED_BYTES.saturating_sub(self.decoded);
        let (out, cost) =
            decode_layers(&stream, self.max_stream, room).ok_or(Unmeasured::TooLarge)?;
        Ok((out.ok(), raw.len().max(cost)))
    }

    /// The keys of the dictionary of the object at `offset`.
    fn keys_at(&self, offset: usize, end: usize) -> Keys {
        let buf = self.buf.get(..end).unwrap_or(self.buf);
        let mut keys = Keys::default();
        if let Some((_, from)) = header(buf, offset) {
            count_object(buf, from, MAX_DEPTH, Some(&mut keys));
        }
        keys
    }

    /// What lopdf costs to parse the object at `offset`, reading no further than `end`.
    fn object(&mut self, offset: usize, end: usize) -> Measured<AtOffset> {
        if let Some(known) = self.at_offset.get(&(offset, end)) {
            return Ok(*known);
        }
        let buf = self.buf.get(..end).unwrap_or(self.buf);
        let Some((id, from)) = header(buf, offset) else {
            self.at_offset.insert((offset, end), AtOffset::default());
            return Ok(AtOffset::default());
        };
        // A length found by parsing the stream it is the length of: lopdf comes out of it, but
        // no file needs it, and this module refuses it rather than follow.
        if self.in_progress.contains(&id.0) {
            return Err(Unmeasured::TooLarge);
        }
        self.in_progress.push(id.0);
        let cost = self.parse_object(buf, offset, id, from);
        self.in_progress.pop();
        let cost = cost?;
        self.at_offset.insert((offset, end), cost);
        Ok(cost)
    }

    fn parse_object(
        &mut self,
        buf: &[u8],
        offset: usize,
        id: (u32, u16),
        from: usize,
    ) -> Measured<AtOffset> {
        let mut keys = Keys::default();
        let counted = count_object(buf, from, MAX_DEPTH, Some(&mut keys));
        let mut cost = AtOffset {
            id: Some(id),
            values: counted.values,
            scanned: counted.end.saturating_sub(offset),
            held: counted.held + OBJECT_BYTES,
            depth: 1,
            value: loose(buf, from),
            ..AtOffset::default()
        };
        // Not a stream: lopdf parses a dictionary, and the white space after it, once as a
        // stream's and again as a dictionary.
        let again = |cost: &mut AtOffset| {
            cost.values = cost.values.saturating_mul(2);
            cost.scanned = cost
                .scanned
                .saturating_add(tail(buf, counted.end))
                .saturating_mul(2);
        };
        if buf.get(from..from + 2) != Some(b"<<".as_slice()) {
            cost.scanned += tail(buf, counted.end);
            return Ok(cost);
        }
        let Some(start) = data_start(buf, counted.end).filter(|_| counted.whole) else {
            again(&mut cost);
            return Ok(cost);
        };
        cost.scanned = start - offset;
        match self.length(&keys, &mut cost)? {
            Length::Known(n) => match data(buf, start, n) {
                Some((len, end)) => {
                    cost.held += len;
                    cost.scanned += tail(buf, end);
                    cost.stream = Some((start, len));
                    cost.objstm = keys.names(self.buf, b"Type", b"ObjStm");
                }
                None => again(&mut cost),
            },
            // lopdf leaves the stream empty, and reads on from where its data starts.
            Length::Unknown => cost.scanned += tail(buf, start),
            Length::Later(r) => {
                cost.scanned += tail(buf, start);
                if !self.encrypted {
                    cost.later = Some((r, start));
                }
            }
        }
        Ok(cost)
    }

    fn length(&mut self, keys: &Keys, cost: &mut AtOffset) -> Measured<Length> {
        if let Some(r) = keys.reference(self.buf, b"Length") {
            return self.lookup(r, cost);
        }
        Ok(keys
            .integer(self.buf, b"Length")
            .map_or(Length::Unknown, Length::Known))
    }

    /// Adds to `cost` what parsing `target` to read a length from it costs.
    fn looked_up(cost: &mut AtOffset, target: &AtOffset) -> Measured<()> {
        cost.values = cost.values.saturating_add(target.values);
        cost.scanned = cost.scanned.saturating_add(target.scanned);
        cost.decoded = cost.decoded.saturating_add(target.decoded);
        let held = target.held.saturating_add(target.transient);
        cost.transient = cost.transient.max(held);
        cost.depth = cost.depth.max(target.depth + 1);
        if cost.depth > MAX_LOOKUP_DEPTH {
            return Err(Unmeasured::TooLarge);
        }
        Ok(())
    }

    /// The length the object `(n, g)` gives, looked up as lopdf looks it up while it parses a
    /// stream, with what that costs.
    fn lookup(&mut self, (n, g): (u32, u16), cost: &mut AtOffset) -> Measured<Length> {
        let later = Length::Later((n, g));
        let value = match self.entries.get(&n).copied() {
            Some(Entry::Normal { offset, generation }) if generation == g => {
                let target = self.object(offset, self.buf.len())?;
                Self::looked_up(cost, &target)?;
                if target.id != Some((n, g)) {
                    return Ok(later);
                }
                target.value
            }
            Some(Entry::Compressed { container }) => {
                let value = self.in_container(container, n, cost)?;
                if g != 0 {
                    return Ok(later);
                }
                value
            }
            _ => return Ok(later),
        };
        Ok(match value {
            Loose::Int(len) => Length::Known(len),
            _ => later,
        })
    }

    /// The object numbered `n` in object stream `c`, as lopdf finds it while it parses: the
    /// object stream parsed, decoded and every object in it parsed, each time.
    fn in_container(&mut self, c: u32, n: u32, cost: &mut AtOffset) -> Measured<Loose> {
        let Some(Entry::Normal {
            offset,
            generation: 0,
        }) = self.entries.get(&c).copied()
        else {
            return Ok(Loose::Other);
        };
        let full = self.buf.len();
        let container = self.object(offset, full)?;
        Self::looked_up(cost, &container)?;
        let (Some(id), Some((start, len))) = (container.id, container.stream) else {
            return Ok(Loose::Other);
        };
        if id != (c, 0) {
            return Ok(Loose::Other);
        }
        let (content, first, decoded) = match self.container.take() {
            Some((cached, content, first, decoded)) if cached == c => (content, first, decoded),
            _ => {
                if self.encrypted && self.state.is_none() {
                    return Err(Unmeasured::Encrypted);
                }
                let keys = self.keys_at(offset, full);
                let raw = self.buf.get(start..start + len).unwrap_or_default();
                let decrypt = self.encrypted.then_some((c, 0));
                let (out, decoded) = self.decoded_data(&keys, raw, decrypt)?;
                let first = keys
                    .integer(self.buf, b"First")
                    .and_then(|f| usize::try_from(f).ok());
                (out.unwrap_or_default(), first, decoded)
            }
        };
        let found = first.map_or(Ok((Counted::default(), Loose::Other)), |first| {
            pairs(&content, first, Some(n))
        });
        let parsed = match &found {
            Ok((total, _)) => AtOffset {
                values: total.values,
                scanned: total.end,
                decoded,
                transient: total.held + content.len() + 2 * len,
                ..AtOffset::default()
            },
            Err(_) => AtOffset::default(),
        };
        self.container = Some((c, content, first, decoded));
        let (_, value) = found?;
        Self::looked_up(cost, &parsed)?;
        Ok(value)
    }

    /// An object stream's objects as lopdf parses them while loading.
    fn object_stream(
        &mut self,
        offset: usize,
        end: usize,
        decrypt: Option<(u32, u16)>,
    ) -> Measured<Contents> {
        let at = self.object(offset, end)?;
        let Some((start, len)) = at.stream else {
            return Ok((0, 0, 0, 0));
        };
        let keys = self.keys_at(offset, end);
        let raw = self.buf.get(start..start + len).unwrap_or_default();
        let (out, decoded) = self.decoded_data(&keys, raw, decrypt)?;
        let Some(content) = out else {
            return Ok((0, 0, decoded, 0));
        };
        let Some(first) = keys
            .integer(self.buf, b"First")
            .and_then(|f| usize::try_from(f).ok())
        else {
            return Ok((0, 0, decoded, content.len()));
        };
        let (total, _) = pairs(&content, first, None)?;
        Ok((total.values, total.end, decoded, total.held + content.len()))
    }

    /// What lopdf parses and holds loading a file that is not encrypted: each object an entry
    /// points at, held for each entry until lopdf drops the copies, the objects of each object
    /// stream, and the streams it reads once all are in.
    fn plain_objects(&mut self) -> Measured<()> {
        let full = self.buf.len();
        let mut contents: HashMap<usize, Contents> = HashMap::new();
        let mut lengths: HashSet<(u32, u16)> = HashSet::new();
        let mut later = Vec::new();
        for offset in self.normal_offsets() {
            let cost = self.object(offset, full)?;
            self.charge(&cost)?;
            self.hold(cost.held)?;
            if let (Some(id), Loose::Int(_) | Loose::Ref) = (cost.id, cost.value) {
                lengths.insert(id);
            }
            if let Some(r) = cost.later {
                later.push((offset, r));
            }
            if cost.objstm {
                let parsed = match contents.get(&offset) {
                    Some(known) => *known,
                    None => {
                        let parsed = self.object_stream(offset, full, None)?;
                        contents.insert(offset, parsed);
                        parsed
                    }
                };
                self.charge_contents(parsed)?;
            }
        }
        // lopdf reads each stream whose length it could not find while parsing once every
        // object is in, from where its data starts, as long as the object it names says: for
        // each entry, each read replacing the one before.
        let objstms = !contents.is_empty();
        let mut held_once = HashSet::new();
        for (offset, (r, start)) in later {
            if lengths.contains(&r) || (r.1 == 0 && objstms) {
                let len = full.saturating_sub(start);
                self.scanned = self.scanned.saturating_add(len);
                if held_once.insert(offset) {
                    self.hold(len)?;
                }
                self.check()?;
            }
        }
        Ok(())
    }

    fn normal_offsets(&self) -> Vec<usize> {
        self.entries
            .values()
            .filter_map(|e| match e {
                Entry::Normal { offset, .. } => Some(*offset),
                Entry::Compressed { .. } => None,
            })
            .collect()
    }

    /// How many bytes lopdf copies out of the file at each offset when it is encrypted: up to
    /// the first `endobj` after it, or to the end. Sorted by offset.
    fn raw_lengths(&self, offsets: &[usize]) -> Vec<(usize, usize)> {
        let mut sorted: Vec<usize> = offsets.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let len = self.buf.len();
        let mut next: Option<usize> = None;
        let mut out = Vec::with_capacity(sorted.len());
        for offset in sorted {
            if offset > len {
                continue;
            }
            if next.is_none_or(|n| n < offset) {
                next = self
                    .buf
                    .get(offset..)
                    .and_then(|rest| rest.windows(6).position(|w| w == b"endobj"))
                    .map(|p| offset + p);
                if next.is_none() {
                    next = Some(usize::MAX);
                }
            }
            let end = next.map_or(len, |n| n.saturating_add(6).min(len));
            out.push((offset, end - offset));
        }
        out
    }

    /// What lopdf parses and holds loading an encrypted file: each object's bytes copied out,
    /// then, once the empty password opens it, each parsed and decrypted, and the object
    /// streams entries point into.
    fn encrypted_objects(&mut self, trailer: &Keys) -> Measured<()> {
        let offsets = self.normal_offsets();
        let raw = self.raw_lengths(&offsets);
        let raw_len = |offset: usize| {
            raw.binary_search_by_key(&offset, |(o, _)| *o)
                .ok()
                .and_then(|i| raw.get(i))
                .map_or(0, |(_, l)| *l)
        };
        let mut by_id: BTreeMap<(u32, u16), usize> = BTreeMap::new();
        for offset in offsets {
            self.scanned = self.scanned.saturating_add(raw_len(offset));
            self.check()?;
            if let Some((id, _)) = header(self.buf, offset) {
                by_id.insert(id, offset);
            }
        }
        for offset in by_id.values() {
            self.hold(raw_len(*offset))?;
        }
        let compressed = self
            .entries
            .values()
            .any(|e| matches!(e, Entry::Compressed { .. }));
        let encrypt = trailer.reference(self.buf, b"Encrypt");
        match self.open(trailer, encrypt, &by_id, &raw_len) {
            Open::Shut => return Ok(()),
            Open::Unknown if compressed => return Err(Unmeasured::Encrypted),
            Open::Unknown => {}
            Open::Opened(state) => self.state = Some(*state),
        }
        for (id, offset) in &by_id {
            if Some(*id) == encrypt {
                continue;
            }
            let end = offset + raw_len(*offset);
            let cost = self.object(*offset, end)?;
            self.charge(&cost)?;
            self.hold(cost.held)?;
        }
        let containers: HashSet<u32> = self
            .entries
            .values()
            .filter_map(|e| match e {
                Entry::Compressed { container } => Some(*container),
                Entry::Normal { .. } => None,
            })
            .collect();
        for c in containers {
            let Some(&offset) = by_id.get(&(c, 0)) else {
                continue;
            };
            let end = offset + raw_len(offset);
            let parsed = self.object_stream(offset, end, Some((c, 0)))?;
            self.transient = self.transient.max(parsed.3);
            self.charge_contents(parsed)?;
        }
        Ok(())
    }

    /// Whether lopdf opens the file with the empty password, its document built as lopdf has
    /// it then: the first trailer's `/ID`, and the encryption dictionary.
    fn open(
        &self,
        trailer: &Keys,
        encrypt: Option<(u32, u16)>,
        by_id: &BTreeMap<(u32, u16), usize>,
        raw_len: &dyn Fn(usize) -> usize,
    ) -> Open {
        let Some(e) = encrypt else {
            return Open::Shut;
        };
        let Some(&offset) = by_id.get(&e) else {
            return Open::Shut;
        };
        let buf = self.buf.get(..offset + raw_len(offset)).unwrap_or(self.buf);
        let Some((_, from)) = header(buf, offset) else {
            return Open::Unknown;
        };
        let counted = count_object(buf, from, MAX_DEPTH, None);
        let Some(value) = buf.get(from..counted.end).and_then(operand) else {
            return Open::Unknown;
        };
        let Object::Dictionary(dict) = value else {
            return Open::Shut;
        };
        let mut doc = Document::new();
        doc.trailer.set("Encrypt", Object::Reference(e));
        match trailer.value(self.buf, b"ID") {
            Ok(Some(id)) => doc.trailer.set("ID", id),
            Ok(None) => {}
            Err(_) => return Open::Unknown,
        }
        doc.objects.insert(e, Object::Dictionary(dict));
        if doc.authenticate_password("").is_err() {
            return Open::Shut;
        }
        match EncryptionState::decode(&doc, "") {
            Ok(state) => Open::Opened(Box::new(state)),
            Err(_) => Open::Unknown,
        }
    }
}

/// Whether lopdf would open an encrypted file.
enum Open {
    Opened(Box<EncryptionState>),
    Shut,
    Unknown,
}

/// One entry of a cross-reference table at `p`: offset, generation, `n` or `f`, and where the
/// next starts. Looser than lopdf about the white space after it.
fn table_entry(buf: &[u8], p: usize) -> Option<(u32, u64, u8, usize)> {
    let (offset, q) = unsigned::<u32>(buf, p)?;
    let (generation, q) = (buf.get(q) == Some(&b' '))
        .then(|| unsigned::<u64>(buf, q + 1))
        .flatten()?;
    let kind = (buf.get(q) == Some(&b' '))
        .then(|| buf.get(q + 1))
        .flatten()
        .copied()
        .filter(|k| *k == b'n' || *k == b'f')?;
    let mut next = q + 2;
    while buf
        .get(next)
        .is_some_and(|b| matches!(b, b' ' | b'\r' | b'\n'))
    {
        next += 1;
    }
    Some((offset, generation, kind, next))
}

/// Measures what lopdf would parse and hold to load `file`, decoding no stream past
/// `max_stream` bytes; an error where that is more than this crate allows, or cannot be told.
pub(crate) fn measure(file: &[u8], max_stream: usize) -> Result<(), Unmeasured> {
    Measure::new(file, max_stream).run()
}

/// Bytes of the row lopdf's PNG predictor allocates for a stream with these parameters, read as
/// lopdf reads them; `Some(0)` where it applies none, `None` past what a `usize` holds.
fn predictor_row(params: &Dictionary) -> Option<usize> {
    let int = |key: &[u8], least: i64| {
        params
            .get(key)
            .and_then(Object::as_i64)
            .map_or(least, |n| n.max(least))
    };
    let predictor = params
        .get(b"Predictor")
        .and_then(Object::as_i64)
        .unwrap_or(1);
    if !(10..=15).contains(&predictor) {
        return Some(0);
    }
    let columns = usize::try_from(int(b"Columns", 1)).ok()?;
    let colors = usize::try_from(int(b"Colors", 1)).ok()?;
    let bits = usize::try_from(int(b"BitsPerComponent", 8)).ok()?;
    (colors.checked_mul(bits)? / 8).checked_mul(columns)
}

/// A stream decoded as lopdf decodes it, one filter at a time, no layer longer than `limit`:
/// what lopdf gives, and the bytes every layer wrote, a layer that failed counted at `limit`
/// (an unknown filter fails before it writes). Decoding stops, failed, once the layers have
/// written more than `room`. `None`, decoding nothing, where lopdf's predictor would allocate a
/// row past [`MAX_PREDICTOR_ROW`].
pub(crate) fn decode_layers(
    s: &Stream,
    limit: usize,
    room: usize,
) -> Option<(lopdf::Result<Vec<u8>>, usize)> {
    let params = s.dict.get(b"DecodeParms").and_then(Object::as_dict).ok();
    let Ok(filters) = s.filters() else {
        return Some((s.decompressed_content_with_limit(limit), 0));
    };
    let known = |f: &[u8]| matches!(f, b"FlateDecode" | b"LZWDecode" | b"ASCII85Decode");
    if filters
        .iter()
        .any(|f| matches!(*f, b"FlateDecode" | b"LZWDecode"))
        && params.is_some_and(|p| predictor_row(p).is_none_or(|row| row > MAX_PREDICTOR_ROW))
    {
        return None;
    }
    if let [filter] = filters.as_slice() {
        let out = s.decompressed_content_with_limit(limit);
        let wrote = match &out {
            Ok(out) => out.len(),
            Err(_) if known(filter) => limit,
            Err(_) => 0,
        };
        return Some((out, wrote));
    }
    let mut wrote = 0usize;
    let mut input: Option<Vec<u8>> = None;
    for filter in filters {
        let mut dict = Dictionary::new();
        dict.set("Filter", Object::Name(filter.to_vec()));
        if let Some(p) = params {
            dict.set("DecodeParms", Object::Dictionary(p.clone()));
        }
        let layer = Stream::new(dict, input.take().unwrap_or_else(|| s.content.clone()));
        match layer.decompressed_content_with_limit(limit) {
            Ok(out) => {
                wrote = wrote.saturating_add(out.len());
                input = Some(out);
            }
            Err(e) => {
                if known(filter) {
                    wrote = wrote.saturating_add(limit);
                }
                return Some((Err(e), wrote));
            }
        }
        if wrote > room {
            let past = lopdf::DecompressError::MemoryLimitExceeded { limit: room };
            return Some((Err(past.into()), wrote));
        }
    }
    Some((Ok(input.unwrap_or_default()), wrote))
}

impl<'b> Measure<'b> {
    fn new(file: &'b [u8], max_stream: usize) -> Measure<'b> {
        let start = file
            .windows(5)
            .position(|w| w == b"%PDF-")
            .unwrap_or_default();
        Measure {
            buf: file.get(start..).unwrap_or_default(),
            max_stream,
            held: 0,
            transient: 0,
            parsed: 0,
            scanned: 0,
            decoded: 0,
            xref_entries: 0,
            entries: BTreeMap::new(),
            at_offset: HashMap::new(),
            in_progress: Vec::new(),
            encrypted: false,
            state: None,
            container: None,
        }
    }

    fn run(&mut self) -> Measured<()> {
        // Where lopdf finds no cross-reference, or cannot read the first it finds, it reads no
        // object: each is read here at least as loosely as lopdf reads it.
        let Some(first) = self.xref_start() else {
            return Ok(());
        };
        let Some(trailer) = self.sections(first)? else {
            return Ok(());
        };
        if trailer.span(self.buf, b"Encrypt").is_some() {
            self.encrypted = true;
            self.encrypted_objects(&trailer)
        } else {
            self.plain_objects()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use lopdf::{EncryptionVersion, Permissions};

    use super::*;

    const STREAM_LIMIT: usize = 64 << 20;

    fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        out.extend_from_slice(data);
        out.extend_from_slice(b"\nendstream");
        out
    }

    fn page_objects() -> Vec<(u32, Vec<u8>)> {
        vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".to_vec(),
            ),
            (4, stream("", b"BT /F1 12 Tf 72 700 Td (Middlemarch) Tj ET")),
        ]
    }

    /// Writes `objects` out, then a cross-reference table naming each, and each of `aliases`
    /// as a further number for the object it names.
    fn file(objects: &[(u32, Vec<u8>)], aliases: &[(u32, u32)]) -> Vec<u8> {
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut offsets = BTreeMap::new();
        for (n, body) in objects {
            offsets.insert(*n, out.len());
            out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        for (n, same) in aliases {
            offsets.insert(*n, offsets[same]);
        }
        let size = offsets.keys().max().map_or(1, |m| m + 1);
        let xref = out.len();
        let mut table = format!("xref\n0 {size}\n0000000000 65535 f \n");
        for n in 1..size {
            match offsets.get(&n) {
                Some(o) => writeln!(table, "{o:010} 00000 n ").unwrap(),
                None => table.push_str("0000000000 65535 f \n"),
            }
        }
        out.extend_from_slice(table.as_bytes());
        let trailer =
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
        out.extend_from_slice(trailer.as_bytes());
        out
    }

    /// Writes `objects` out, then a cross-reference stream naming each, and `packed` as
    /// objects inside object streams: by number, the object stream and the index there.
    fn packed_file(
        objects: &[(u32, Vec<u8>)],
        packed: &[(u32, u32, u16)],
        trailer: &str,
    ) -> Vec<u8> {
        xref_stream_file(objects, packed, trailer, false)
    }

    /// [`packed_file`], its rows deflated and each led by a PNG predictor byte when `predicted`.
    fn xref_stream_file(
        objects: &[(u32, Vec<u8>)],
        packed: &[(u32, u32, u16)],
        trailer: &str,
        predicted: bool,
    ) -> Vec<u8> {
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut rows: BTreeMap<u32, [u8; 7]> = BTreeMap::new();
        for (n, body) in objects {
            let offset = u32::try_from(out.len()).unwrap().to_be_bytes();
            rows.insert(*n, [1, offset[0], offset[1], offset[2], offset[3], 0, 0]);
            out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        for (n, container, index) in packed {
            let c = container.to_be_bytes();
            let i = index.to_be_bytes();
            rows.insert(*n, [2, c[0], c[1], c[2], c[3], i[0], i[1]]);
        }
        let own = rows.keys().max().map_or(1, |m| m + 1);
        let xref = out.len();
        let at = u32::try_from(xref).unwrap().to_be_bytes();
        rows.insert(own, [1, at[0], at[1], at[2], at[3], 0, 0]);
        let mut data = Vec::new();
        for n in 0..=own {
            if predicted {
                data.push(0);
            }
            data.extend_from_slice(&rows.get(&n).copied().unwrap_or([0; 7]));
        }
        let mut dict = format!(
            "/Type /XRef /W [1 4 2] /Size {} /Root 1 0 R {trailer}",
            own + 1
        );
        if predicted {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            std::io::Write::write_all(&mut z, &data).unwrap();
            data = z.finish().unwrap();
            dict.push_str("/Filter/FlateDecode/DecodeParms<</Columns 7/Predictor 12>>");
        }
        out.extend_from_slice(format!("{own} 0 obj\n").as_bytes());
        out.extend_from_slice(&stream(&dict, &data));
        out.extend_from_slice(format!("\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        out
    }

    /// The content of an object stream holding `objects`, and its `/First`.
    fn packed(objects: &[(u32, Vec<u8>)]) -> (Vec<u8>, usize) {
        let mut index = String::new();
        let mut body = Vec::new();
        for (n, object) in objects {
            write!(index, "{n} {} ", body.len()).unwrap();
            body.extend_from_slice(object);
            body.push(b' ');
        }
        let first = index.len();
        let mut content = index.into_bytes();
        content.extend_from_slice(&body);
        (content, first)
    }

    fn numbers(n: usize) -> Vec<u8> {
        let mut out = b"[".to_vec();
        out.extend(std::iter::repeat_n(*b"1 ", n).flatten());
        out.push(b']');
        out
    }

    fn measured(file: &[u8]) -> (Measured<()>, usize, usize) {
        let mut m = Measure::new(file, STREAM_LIMIT);
        let result = m.run();
        (result, m.held, m.parsed)
    }

    #[test]
    fn every_value_of_an_array_is_counted_past_a_dictionary_in_it() {
        let one = count_object(b"[<</A 1>>]", 0, MAX_DEPTH, None);
        let two = count_object(b"[<</A 1>> <<>> [<</B 2>>] 3]", 0, MAX_DEPTH, None);
        assert!(one.whole && two.whole);
        assert_eq!((one.values, two.values), (3, 8));
        assert!(two.held > one.held * 2, "{} {}", one.held, two.held);
    }

    #[test]
    fn a_small_file_is_measured_whole() {
        let (result, held, parsed) = measured(&file(&page_objects(), &[]));
        assert_eq!(result, Ok(()));
        assert!(parsed > 10 && held > 1000, "{parsed} values, {held} bytes");
    }

    #[test]
    fn a_cross_reference_stream_read_through_a_predictor_is_measured() {
        let mut objects = page_objects();
        objects.push((5, b"<</Kids[]/Count 0>>".to_vec()));
        let bytes = xref_stream_file(&objects, &[], "", true);
        assert_eq!(measured(&bytes).0, Ok(()));
        let doc = Document::load_mem(&bytes).unwrap();
        assert!(doc.get_object((5, 0)).is_ok());
    }

    #[test]
    fn values_lopdf_would_hold_past_the_cap_are_refused_unread() {
        let mut empties = page_objects();
        let mut arrays = b"[".to_vec();
        arrays.extend(std::iter::repeat_n(*b"[]", 1_100_000).flatten());
        arrays.push(b']');
        empties.push((5, arrays));
        assert_eq!(measured(&file(&empties, &[])).0, Err(Unmeasured::TooLarge));

        let mut ones = page_objects();
        ones.push((5, numbers(3_200_000)));
        assert_eq!(measured(&file(&ones, &[])).0, Err(Unmeasured::TooLarge));

        let mut keys = page_objects();
        let mut dict = b"<<".to_vec();
        for k in 0..2_000_000 {
            dict.extend_from_slice(format!("/k{k} 0 ").as_bytes());
        }
        dict.extend_from_slice(b">>");
        keys.push((5, dict));
        assert_eq!(measured(&file(&keys, &[])).0, Err(Unmeasured::TooLarge));

        let mut one_key = page_objects();
        let mut dicts = b"[".to_vec();
        dicts.extend(std::iter::repeat_n(*b"<</A 1>>", 1_050_000).flatten());
        dicts.push(b']');
        one_key.push((5, dicts));
        assert_eq!(measured(&file(&one_key, &[])).0, Err(Unmeasured::TooLarge));

        let mut empty = page_objects();
        let mut dicts = b"[".to_vec();
        dicts.extend(std::iter::repeat_n(*b"<<>>", 3_300_000).flatten());
        dicts.push(b']');
        empty.push((5, dicts));
        assert_eq!(measured(&file(&empty, &[])).0, Err(Unmeasured::TooLarge));

        let mut fewer = page_objects();
        fewer.push((5, numbers(100_000)));
        assert_eq!(measured(&file(&fewer, &[])).0, Ok(()));
    }

    #[test]
    fn an_object_is_parsed_and_held_for_each_entry_that_names_it() {
        let mut objects = page_objects();
        objects.push((5, numbers(2_000)));
        let aliases: Vec<(u32, u32)> = (6..2_006).map(|n| (n, 5)).collect();
        let (result, held, parsed) = measured(&file(&objects, &aliases));
        assert_eq!(result, Err(Unmeasured::TooLarge));
        assert!(
            held > MAX_HELD_BYTES && parsed < MAX_PARSED_VALUES,
            "held for each: {held} bytes, {parsed} values"
        );
        assert_eq!(measured(&file(&objects, &aliases[..100])).0, Ok(()));

        let mut streams = page_objects();
        streams.push((5, stream("", &vec![b'x'; 8 << 20])));
        let aliases: Vec<(u32, u32)> = (6..106).map(|n| (n, 5)).collect();
        assert_eq!(
            measured(&file(&streams, &aliases)).0,
            Err(Unmeasured::TooLarge)
        );
        assert_eq!(measured(&file(&streams, &aliases[..10])).0, Ok(()));
    }

    #[test]
    fn a_length_looked_up_is_parsed_for_each_stream_that_looks() {
        let mut objects = page_objects();
        objects.push((5, numbers(1_000)));
        for n in 6..25_006 {
            objects.push((n, b"<< /Length 5 0 R >>\nstream\nx\nendstream".to_vec()));
        }
        assert_eq!(measured(&file(&objects, &[])).0, Err(Unmeasured::TooLarge));
        objects.truncate(1_000);
        assert_eq!(measured(&file(&objects, &[])).0, Ok(()));
    }

    #[test]
    fn a_length_that_needs_its_own_stream_is_refused() {
        let mut objects = page_objects();
        objects.push((5, b"<< /Length 6 0 R >>\nstream\nx\nendstream".to_vec()));
        objects.push((6, b"<< /Length 5 0 R >>\nstream\nx\nendstream".to_vec()));
        assert_eq!(measured(&file(&objects, &[])).0, Err(Unmeasured::TooLarge));
    }

    #[test]
    fn an_object_stream_is_parsed_once_for_each_entry_that_names_it() {
        let inside: Vec<(u32, Vec<u8>)> = (100..1_100).map(|n| (n, numbers(10))).collect();
        let (content, first) = packed(&inside);
        let mut objects = page_objects();
        objects.push((
            5,
            stream(&format!("/Type /ObjStm /N 1000 /First {first}"), &content),
        ));
        let aliases: Vec<(u32, u32)> = (6..3_006).map(|n| (n, 5)).collect();
        assert_eq!(
            measured(&file(&objects, &aliases)).0,
            Err(Unmeasured::TooLarge)
        );
        assert_eq!(measured(&file(&objects, &aliases[..10])).0, Ok(()));
    }

    #[test]
    fn a_length_inside_an_object_stream_is_found_there() {
        let object = |len: usize| {
            let (content, first) = packed(&[(100, numbers(len))]);
            let (lengths, at) = packed(&[(9, content.len().to_string().into_bytes())]);
            let mut objects = page_objects();
            objects.push((
                8,
                stream(&format!("/Type /ObjStm /N 1 /First {at}"), &lengths),
            ));
            let mut big =
                format!("<< /Type /ObjStm /N 1 /First {first} /Length 9 0 R >>\nstream\n")
                    .into_bytes();
            big.extend_from_slice(&content);
            big.extend_from_slice(b"\nendstream");
            objects.push((5, big));
            packed_file(&objects, &[(9, 8, 0)], "")
        };
        assert_eq!(measured(&object(3_200_000)).0, Err(Unmeasured::TooLarge));
        assert_eq!(measured(&object(1_000)).0, Ok(()));
    }

    #[test]
    fn rows_of_no_width_are_counted_as_entries() {
        let mut out = b"%PDF-1.5\n".to_vec();
        let xref = out.len();
        out.extend_from_slice(b"1 0 obj\n");
        out.extend_from_slice(&stream(
            "/Type /XRef /W [0 0 0] /Index [0 2000000] /Size 2000000",
            b"",
        ));
        out.extend_from_slice(format!("\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        assert_eq!(measured(&out).0, Err(Unmeasured::TooLarge));

        // With no length, lopdf reads the rows from nothing, and each entry points at the
        // first object of the file.
        let mut out = b"%PDF-1.5\n".to_vec();
        let xref = out.len();
        out.extend_from_slice(
            b"1 0 obj\n<< /Type /XRef /W [0 0 0] /Index [0 1000000] /Size 1000000 >>\nstream\n\nendstream\nendobj\n",
        );
        out.extend_from_slice(format!("startxref\n{xref}\n%%EOF\n").as_bytes());
        assert_eq!(measured(&out).0, Err(Unmeasured::TooLarge));
    }

    #[test]
    fn free_entries_of_a_table_are_held_as_lopdf_lists_them() {
        const FREE: u32 = 100_000;
        let with = |number: u32| {
            let mut objects = page_objects();
            objects.push((number, b"<< >>".to_vec()));
            let (result, held, _) = measured(&file(&objects, &[]));
            assert_eq!(result, Ok(()));
            held
        };
        let (few, many) = (with(20), with(20 + FREE));
        assert!(
            many - few >= FREE as usize * LISTED_ENTRY_BYTES,
            "{few} bytes, then {many}"
        );
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        std::io::Write::write_all(&mut z, data).unwrap();
        z.finish().unwrap()
    }

    /// A file of a page and of more empty arrays than lopdf may hold.
    fn empty_arrays() -> Vec<u8> {
        let mut objects = page_objects();
        let mut arrays = b"[".to_vec();
        arrays.extend(std::iter::repeat_n(*b"[]", 1_100_000).flatten());
        arrays.push(b']');
        objects.push((5, arrays));
        file(&objects, &[])
    }

    /// `file` with a newer cross-reference stream after it, of no entries and the dictionary
    /// entries `keys`, whose `/Prev` is the section before.
    fn newer_stream(file: &[u8], keys: &str) -> Vec<u8> {
        let at = file.windows(9).rposition(|w| w == b"startxref").unwrap();
        let prev: usize = std::str::from_utf8(&file[at + 9..])
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let mut out = file[..at].to_vec();
        let offset = out.len();
        out.extend_from_slice(
            format!(
                "99 0 obj\n<< /Type /XRef /Size 8 /W [0 0 0] /Index [0 0] /Root 1 0 R /Prev {prev} {keys} >>\nstream\n\nendstream\nendobj\nstartxref\n{offset}\n%%EOF\n"
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn the_first_cross_reference_is_found_as_lopdf_finds_it() {
        let body = file(&page_objects(), &[]);
        let at = body.windows(9).rposition(|w| w == b"startxref").unwrap();
        let xref = std::str::from_utf8(&body[at + 9..])
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_string();
        for tail in [
            format!("startxref\n{xref}\n%%EOF\n"),
            format!("startxref\n+{xref}\n%%EOF\n"),
            format!("startxref \r\n  {xref}  \r%%EOF"),
            format!("startxref\n00{xref}\n%%EOF\n"),
            format!("startxref\n-{xref}\n%%EOF\n"),
            format!("startxref {xref}\n%%EOF\n"),
            format!("startxref\n\n{xref}\n%%EOF\n"),
            format!("startxref\n{xref} %%EOF\n"),
            format!("startxref\n\t{xref}\n%%EOF\n"),
            format!("startxref\n{xref}.0\n%%EOF\n"),
        ] {
            let mut bytes = body[..at].to_vec();
            bytes.extend_from_slice(tail.as_bytes());
            let ours = Measure::new(&bytes, STREAM_LIMIT).xref_start();
            let lopdf = Document::load_mem(&bytes).ok().map(|d| d.xref_start);
            assert_eq!(ours, lopdf, "{tail:?}");
        }

        let mut plus = empty_arrays();
        let at = plus.windows(10).rposition(|w| w == b"startxref\n").unwrap();
        plus.insert(at + 10, b'+');
        assert_eq!(measured(&plus).0, Err(Unmeasured::TooLarge));
    }

    #[test]
    fn a_cross_reference_stream_lopdf_reads_as_empty_leads_on_to_the_one_before() {
        let refused = empty_arrays();
        for keys in ["", "/Length 0.0", "/Length 7 0 R", "/Filter /FlateDecode"] {
            let bytes = newer_stream(&refused, keys);
            assert_eq!(measured(&bytes).0, Err(Unmeasured::TooLarge), "{keys:?}");
        }
        let small = newer_stream(&file(&page_objects(), &[]), "");
        assert_eq!(measured(&small).0, Ok(()));
        let doc = Document::load_mem(&small).unwrap();
        assert!(doc.get_object((4, 0)).is_ok());
    }

    #[test]
    fn a_predictor_row_past_the_cap_is_refused_before_anything_is_decoded() {
        let one = zlib(b"\x02");
        let wide = "/Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 600000000 >>";
        let mut out = b"%PDF-1.5\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec();
        let xref = out.len();
        out.extend_from_slice(b"2 0 obj\n");
        out.extend_from_slice(&stream(
            &format!("/Type /XRef /Size 3 /W [1 4 2] {wide}"),
            &one,
        ));
        out.extend_from_slice(format!("\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        assert_eq!(measured(&out).0, Err(Unmeasured::TooLarge));

        let objstm = |parms: &str| {
            let mut objects = page_objects();
            objects.push((
                5,
                stream(&format!("/Type /ObjStm /N 1 /First 4 {parms}"), &one),
            ));
            file(&objects, &[])
        };
        assert_eq!(measured(&objstm(wide)).0, Err(Unmeasured::TooLarge));
        let narrow = "/Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 4 >>";
        assert_eq!(measured(&objstm(narrow)).0, Ok(()));

        let decoded = |parms: Dictionary| {
            let mut dict = Dictionary::new();
            dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
            dict.set("DecodeParms", Object::Dictionary(parms));
            decode_layers(&Stream::new(dict, one.clone()), STREAM_LIMIT, STREAM_LIMIT)
        };
        let mut parms = Dictionary::new();
        parms.set("Predictor", Object::Integer(12));
        parms.set("Columns", Object::Integer(600_000_000));
        assert!(decoded(parms.clone()).is_none());
        parms.set("Columns", Object::Integer(2));
        parms.set("Colors", Object::Integer(1 << 62));
        assert!(decoded(parms.clone()).is_none());
        parms.set("Colors", Object::Integer(1));
        assert!(decoded(parms).is_some());
    }

    #[test]
    fn every_filter_of_a_chain_is_charged_what_it_writes() {
        let chain = zlib(&zlib(&zlib(&vec![0; 4 << 20])));
        let filters = "/Filter [/FlateDecode /FlateDecode /FlateDecode /FlateDecode]";
        let mut dict = Dictionary::new();
        dict.set(
            "Filter",
            Object::Array(vec![Object::Name(b"FlateDecode".to_vec()); 4]),
        );
        let s = Stream::new(dict, chain.clone());
        let (out, wrote) = decode_layers(&s, STREAM_LIMIT, usize::MAX).unwrap();
        assert!(out.unwrap().is_empty());
        assert!(wrote > 4 << 20, "{wrote}");
        let (out, _) = decode_layers(&s, STREAM_LIMIT, 1 << 20).unwrap();
        assert!(out.is_err());

        let mut objects = page_objects();
        objects.push((
            5,
            stream(&format!("/Type /ObjStm /N 1 /First 4 {filters}"), &chain),
        ));
        let aliases: Vec<(u32, u32)> = (6..106).map(|n| (n, 5)).collect();
        assert_eq!(
            measured(&file(&objects, &aliases)).0,
            Err(Unmeasured::TooLarge)
        );
        assert_eq!(measured(&file(&objects, &aliases[..10])).0, Ok(()));
    }

    #[test]
    fn data_lopdf_reads_on_into_for_a_length_it_cannot_find_is_charged_for_each_entry() {
        let mut objects = page_objects();
        let mut late = b"<< /Length 5 1 R >>\nstream\n".to_vec();
        late.extend(std::iter::repeat_n(0u8, 4 << 20));
        late.extend_from_slice(b"\nendstream");
        objects.push((6, late));
        let aliases: Vec<(u32, u32)> = (7..207).map(|n| (n, 6)).collect();
        assert_eq!(
            measured(&file(&objects, &aliases)).0,
            Err(Unmeasured::TooLarge)
        );
        assert_eq!(measured(&file(&objects, &aliases[..10])).0, Ok(()));
    }

    #[test]
    fn a_dictionary_with_no_stream_is_read_twice_with_the_white_space_after_it() {
        let spaced = |value: &[u8]| {
            let mut object = value.to_vec();
            object.extend(std::iter::repeat_n(b' ', 1 << 20));
            let mut objects = page_objects();
            objects.push((5, object));
            let aliases: Vec<(u32, u32)> = (6..306).map(|n| (n, 5)).collect();
            measured(&file(&objects, &aliases)).0
        };
        assert_eq!(spaced(b"<< /A 1 >>"), Err(Unmeasured::TooLarge));
        assert_eq!(spaced(b"1"), Ok(()));
    }

    #[test]
    fn names_in_an_object_stream_are_held_as_lopdf_grows_them() {
        let objstm = |pairs: u32| {
            let mut index = String::new();
            for n in 0..pairs {
                write!(index, "{} 0 ", 1_000 + n).unwrap();
            }
            let first = index.len();
            let mut content = index.into_bytes();
            content.push(b'/');
            content.extend(std::iter::repeat_n(b'a', 1_025));
            let mut objects = page_objects();
            objects.push((
                5,
                stream(
                    &format!("/Type /ObjStm /N {pairs} /First {first}"),
                    &content,
                ),
            ));
            measured(&file(&objects, &[])).0
        };
        assert_eq!(objstm(300_000), Err(Unmeasured::TooLarge));
        assert_eq!(objstm(50_000), Ok(()));
    }

    fn written(o: &Object) -> String {
        match o {
            Object::Integer(n) => n.to_string(),
            Object::Boolean(b) => b.to_string(),
            Object::Name(n) => format!("/{}", String::from_utf8_lossy(n)),
            Object::String(s, _) => {
                let hex: String = s.iter().map(|b| format!("{b:02x}")).collect();
                format!("<{hex}>")
            }
            Object::Array(items) => {
                let items: Vec<String> = items.iter().map(written).collect();
                format!("[{}]", items.join(" "))
            }
            Object::Dictionary(d) => {
                let entries: Vec<String> = d
                    .iter()
                    .map(|(k, v)| format!("/{} {}", String::from_utf8_lossy(k), written(v)))
                    .collect();
                format!("<< {} >>", entries.join(" "))
            }
            other => panic!("not written here: {other:?}"),
        }
    }

    /// An encrypted file holding one object stream of `len` numbers, opened by `user`.
    fn encrypted(len: usize, user: &str) -> Vec<u8> {
        let id = Object::Array(vec![
            Object::String(
                b"0123456789abcdef".to_vec(),
                lopdf::StringFormat::Hexadecimal,
            ),
            Object::String(
                b"0123456789abcdef".to_vec(),
                lopdf::StringFormat::Hexadecimal,
            ),
        ]);
        let mut doc = Document::with_version("1.5");
        doc.trailer.set("ID", id.clone());
        let state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &doc,
            owner_password: "owner",
            user_password: user,
            key_length: 128,
            permissions: Permissions::default(),
        })
        .unwrap();
        let (content, first) = packed(&[(100, numbers(len))]);
        let mut dict = Dictionary::new();
        dict.set("Type", Object::Name(b"ObjStm".to_vec()));
        dict.set("N", Object::Integer(1));
        dict.set("First", Object::Integer(i64::try_from(first).unwrap()));
        let mut objstm = Object::Stream(Stream::new(dict, content));
        lopdf::encryption::encrypt_object(&state, (5, 0), &mut objstm).unwrap();
        let Object::Stream(objstm) = objstm else {
            unreachable!()
        };
        let mut objects = page_objects();
        objects.push((
            5,
            stream(
                &format!("/Type /ObjStm /N 1 /First {first}"),
                &objstm.content,
            ),
        ));
        objects.push((
            9,
            written(&Object::Dictionary(state.encode().unwrap())).into_bytes(),
        ));
        packed_file(
            &objects,
            &[(100, 5, 0)],
            &format!("/Encrypt 9 0 R /ID {}", written(&id)),
        )
    }

    #[test]
    fn an_encrypted_object_stream_is_measured_as_lopdf_decrypts_it() {
        assert_eq!(
            measured(&encrypted(2_000_000, "")).0,
            Err(Unmeasured::TooLarge)
        );
        let small = encrypted(1_000, "");
        assert_eq!(measured(&small).0, Ok(()));
        let options = lopdf::LoadOptions {
            max_decompressed_size: Some(STREAM_LIMIT),
            ..Default::default()
        };
        let doc = Document::load_mem_with_options(&small, options).unwrap();
        assert!(doc.was_encrypted());
        assert!(
            doc.get_object((100, 0))
                .is_ok_and(|o| o.as_array().is_ok_and(|a| a.len() == 1_000))
        );
        // Not opened by the empty password, lopdf parses none of it.
        assert_eq!(measured(&encrypted(2_000_000, "secret")).0, Ok(()));
    }

    #[test]
    fn the_real_papers_are_measured_within_every_limit() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/real");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
            .collect();
        files.sort();
        if files.is_empty() {
            println!(
                "SKIPPED: the_real_papers_are_measured_within_every_limit — no .pdf in {}",
                dir.display()
            );
            assert!(
                std::env::var_os("BOOKMOLE_REQUIRE_FIXTURES").is_none(),
                "BOOKMOLE_REQUIRE_FIXTURES is set and the real PDFs are missing"
            );
            return;
        }
        for path in files {
            let bytes = std::fs::read(&path).unwrap();
            let mut m = Measure::new(&bytes, STREAM_LIMIT);
            let result = m.run();
            println!(
                "{}: {result:?}, {} bytes held, {} values parsed, {} bytes scanned, {} decoded, {} entries",
                path.file_name().unwrap_or_default().to_string_lossy(),
                m.held,
                m.parsed,
                m.scanned,
                m.decoded,
                m.entries.len()
            );
            assert_eq!(result, Ok(()), "{}", path.display());
        }
    }
}
