//! Links in a note's body, as Bookmole reads them; `docs/links.md` describes the forms.
//!
//! Read: `[[Title]]`, `[[Title|alias]]`, `[[Title#Heading]]`, `[[Title#^block]]`, each also as
//! an embed (`![[...]]`); `[text](bookmole://...)` and `![text](bookmole://...)`; and block ids,
//! a `^id` ending a paragraph or list item. Nothing in code is read: fenced or indented code
//! blocks and inline code spans, found as CommonMark finds them. `[[Title#^p-<ref>]]` and
//! `bookmole://note/<note>#^p-<ref>` are links to the note and also to the passage `<ref>`
//! names. Any text scans: malformed links are skipped or kept as written, never an error.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use crate::refs::{Fragment, Ref, RefKind, SCHEME, Uri};

/// How a link is written.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LinkForm {
    /// `[[...]]`.
    Wikilink,
    /// `![[...]]` or `![...](bookmole://...)`.
    Embed,
    /// `[...](bookmole://...)`.
    Uri,
    /// A word a newer build stored.
    Other(String),
}

impl LinkForm {
    pub fn as_str(&self) -> &str {
        match self {
            LinkForm::Wikilink => "wikilink",
            LinkForm::Embed => "embed",
            LinkForm::Uri => "uri",
            LinkForm::Other(word) => word,
        }
    }

    pub fn from_stored(word: &str) -> LinkForm {
        match word {
            "wikilink" => LinkForm::Wikilink,
            "embed" => LinkForm::Embed,
            "uri" => LinkForm::Uri,
            other => LinkForm::Other(other.to_string()),
        }
    }
}

/// What a link names by reference: the kind's word and the reference. Both are canonical when
/// the kind is one this build knows and the reference reads; otherwise as written.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LinkRef {
    pub kind: String,
    pub reference: String,
}

impl LinkRef {
    fn known(kind: RefKind, reference: Ref) -> LinkRef {
        LinkRef {
            kind: kind.as_str().to_string(),
            reference: reference.to_string(),
        }
    }

    /// The kind and reference, when both are ones this build reads.
    pub fn parsed(&self) -> Option<(RefKind, Ref)> {
        Some((self.kind.parse().ok()?, Ref::parse(&self.reference)?))
    }
}

/// One link as written in a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedLink {
    pub form: LinkForm,
    /// Bytes of the whole link, `!` included.
    pub span: Range<usize>,
    /// The note title a wikilink or `![[...]]` names, trimmed; `None` for a URI, and for
    /// `[[#Heading]]`, which names a place in the note it is written in.
    pub title: Option<String>,
    /// Whether it names a place in the note it is written in: `[[#Heading]]`, `[[#^block]]`.
    pub here: bool,
    /// What a URI names; for `[[Title#^p-<ref>]]` and `bookmole://note/<note>#^p-<ref>`, the
    /// passage.
    pub target: Option<LinkRef>,
    /// For `bookmole://note/<note>#^p-<ref>`, the note's reference; the passage is `target`.
    pub note_ref: Option<Ref>,
    pub fragment: Option<Fragment>,
}

/// A block id, `^id`, ending a paragraph or a list item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockId {
    /// Without the caret.
    pub id: String,
    /// Bytes of `^id`.
    pub span: Range<usize>,
}

/// Everything read from one body, in body order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    pub links: Vec<ScannedLink>,
    pub blocks: Vec<BlockId>,
}

/// The block id that makes `[[Title#^p-<ref>]]` a passage link: `p-` and the reference.
pub const PASSAGE_BLOCK_PREFIX: &str = "p-";

/// The passage a block id names, when it is `p-<ref>`.
pub fn passage_of_block(id: &str) -> Option<Ref> {
    let rest = id
        .get(..PASSAGE_BLOCK_PREFIX.len())
        .filter(|p| p.eq_ignore_ascii_case(PASSAGE_BLOCK_PREFIX))
        .map(|p| &id[p.len()..])?;
    Ref::parse(rest)
}

fn wikilink_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(!?)\[\[([^\[\]\|#\n]*)(#[^\[\]\|\n]*)?(\|[^\[\]\n]*)?\]\]")
            .expect("static regex")
    })
}

/// Any inline markdown link; only those to `bookmole://` are kept. Text may hold one level of
/// brackets and backslash escapes; the destination is `<...>` or has no space, and an optional
/// title follows.
fn md_link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(!?)\[(?:[^\[\]\n\\]|\\.|\[(?:[^\[\]\n\\]|\\.)*\])*\]\([ \t]*(?:<([^<>\n]*)>|([^\s()<>]+))(?:[ \t]+(?:"[^"\n]*"|'[^'\n]*'))?[ \t]*\)"#,
        )
        .expect("static regex")
    })
}

/// What a leaf block is, as far as links need: a block id ends a paragraph or a list item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeafKind {
    Paragraph,
    Item,
    Heading,
}

/// A block holding inline text: the content of each of its lines, without container markers or
/// line ending.
#[derive(Debug)]
struct Leaf {
    kind: LeafKind,
    lines: Vec<Range<usize>>,
}

/// A fenced code block being read: its fence, and the quote depth and list column it opened in.
struct Fence {
    ch: u8,
    n: usize,
    depth: usize,
    base: usize,
    start: usize,
}

/// The blocks of a body: code blocks (fenced, or indented four columns) and leaf blocks.
struct Blocks {
    code: Vec<Range<usize>>,
    leaves: Vec<Leaf>,
}

/// The blockquote markers opening a line: how many, and the bytes they take.
fn quotes(line: &str) -> (usize, usize) {
    let b = line.as_bytes();
    let (mut depth, mut at) = (0, 0);
    loop {
        let spaces = b[at..].iter().take(3).take_while(|&&c| c == b' ').count();
        if b.get(at + spaces) != Some(&b'>') {
            return (depth, at);
        }
        at += spaces + 1;
        if matches!(b.get(at), Some(b' ' | b'\t')) {
            at += 1;
        }
        depth += 1;
    }
}

/// The columns of indentation `text` opens with, a tab reaching the next multiple of four, and
/// the bytes they take.
fn leading(text: &str) -> (usize, usize) {
    let mut cols = 0;
    for (i, c) in text.bytes().enumerate() {
        match c {
            b' ' => cols += 1,
            b'\t' => cols += 4 - cols % 4,
            _ => return (cols, i),
        }
    }
    (cols, text.len())
}

fn fence_opens(text: &str) -> Option<(u8, usize)> {
    let c = *text.as_bytes().first()?;
    if c != b'`' && c != b'~' {
        return None;
    }
    let n = text.bytes().take_while(|&b| b == c).count();
    // A backtick in a backtick fence's info string makes the line inline code instead.
    (n >= 3 && !(c == b'`' && text[n..].contains('`'))).then_some((c, n))
}

fn heading(text: &str) -> bool {
    let n = text.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&n) && matches!(text.as_bytes().get(n), None | Some(b' ' | b'\t'))
}

/// A thematic break (`***`, `- - -`, `___`), or a setext underline (`===`, `---`) when it can be
/// one: `Some(true)` for an underline that makes the paragraph above a heading.
fn rule(text: &str, under_paragraph: bool) -> Option<bool> {
    let marks: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let c = *marks.first()?;
    if !marks.iter().all(|&m| m == c) {
        return None;
    }
    let packed = !text.trim_end().contains([' ', '\t']);
    match c {
        b'=' if under_paragraph && packed => Some(true),
        b'-' if under_paragraph && packed => Some(true),
        b'-' | b'*' | b'_' if marks.len() >= 3 => Some(false),
        _ => None,
    }
}

/// A list item's marker: the bytes it and the spaces after it take, and the columns they make.
fn list_marker(text: &str) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let width = match b.first()? {
        b'-' | b'*' | b'+' => 1,
        b'0'..=b'9' => {
            let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
            if digits > 9 || !matches!(b.get(digits), Some(b'.' | b')')) {
                return None;
            }
            digits + 1
        }
        _ => return None,
    };
    match b.get(width) {
        None => Some((width, width + 1)),
        Some(b' ' | b'\t') => {
            let (cols, bytes) = leading(&text[width..]);
            // Five columns or more after the marker are one space and an indented code line.
            if cols > 4 || width + bytes == text.len() {
                Some((width + 1, width + 1))
            } else {
                Some((width + bytes, width + cols))
            }
        }
        _ => None,
    }
}

fn starts_block(text: &str) -> bool {
    fence_opens(text).is_some()
        || heading(text)
        || rule(text, false).is_some()
        || list_marker(text).is_some()
}

fn close(leaf: &mut Option<Leaf>, leaves: &mut Vec<Leaf>) {
    if let Some(l) = leaf.take().filter(|l| !l.lines.is_empty()) {
        leaves.push(l);
    }
}

/// Reads the blocks of `body` from byte `start`, line by line: blockquotes, list items (their
/// content column), fenced and indented code, headings, rules and paragraphs, with lazy
/// continuation lines. Enough of CommonMark to say what is code and where blocks end.
fn blocks(body: &str, start: usize) -> Blocks {
    let mut code = Vec::new();
    let mut leaves = Vec::new();
    let mut leaf: Option<Leaf> = None;
    let mut fence: Option<Fence> = None;
    let mut lists: Vec<usize> = Vec::new();
    let mut depth_now = 0;
    let mut after_blank = true;
    let mut at = start;
    while at < body.len() {
        let next = body[at..].find('\n').map_or(body.len(), |i| at + i + 1);
        let line = body[at..next].trim_end_matches(['\n', '\r']);
        let end = at + line.len();
        let (depth, marks) = quotes(line);
        let rest = &line[marks..];
        let (cols, lead) = leading(rest);
        let text = &rest[lead..];
        let content = at + marks + lead..end;
        let blank = text.trim_end().is_empty();
        let line_starts = at;
        at = next;

        if let Some(f) = &fence {
            if depth >= f.depth && (blank || cols >= f.base) {
                let m = text.bytes().take_while(|&b| b == f.ch).count();
                if cols.saturating_sub(f.base) <= 3 && m >= f.n && text[m..].trim().is_empty() {
                    code.push(f.start..next);
                    fence = None;
                }
                continue;
            }
            code.push(f.start..line_starts);
            fence = None;
        }
        if blank {
            close(&mut leaf, &mut leaves);
            after_blank = true;
            continue;
        }
        let paragraph_open = leaf.as_ref().is_some_and(|l| l.kind != LeafKind::Heading);
        if depth != depth_now {
            if depth < depth_now && paragraph_open && !starts_block(text) {
                leaf.as_mut().expect("open").lines.push(content);
                continue;
            }
            close(&mut leaf, &mut leaves);
            lists.clear();
            depth_now = depth;
        }
        let kept = lists.iter().take_while(|&&c| cols >= c).count();
        if kept < lists.len() {
            if paragraph_open && !after_blank && !starts_block(text) {
                leaf.as_mut().expect("open").lines.push(content);
                continue;
            }
            lists.truncate(kept);
            close(&mut leaf, &mut leaves);
        }
        after_blank = false;
        let base = lists.last().copied().unwrap_or(0);
        let paragraph_open = leaf.as_ref().is_some_and(|l| l.kind != LeafKind::Heading);
        if cols >= base + 4 {
            match leaf.as_mut() {
                Some(l) if paragraph_open => l.lines.push(content),
                _ => code.push(line_starts..next),
            }
            continue;
        }
        if let Some((ch, n)) = fence_opens(text) {
            close(&mut leaf, &mut leaves);
            fence = Some(Fence {
                ch,
                n,
                depth,
                base,
                start: line_starts,
            });
            continue;
        }
        if heading(text) {
            close(&mut leaf, &mut leaves);
            leaves.push(Leaf {
                kind: LeafKind::Heading,
                lines: vec![content],
            });
            continue;
        }
        if let Some(underline) = rule(text, paragraph_open) {
            if let Some(l) = leaf.as_mut().filter(|_| underline) {
                l.kind = LeafKind::Heading;
            }
            close(&mut leaf, &mut leaves);
            continue;
        }
        if let Some((bytes, width)) = list_marker(text) {
            close(&mut leaf, &mut leaves);
            lists.truncate(lists.iter().take_while(|&&c| cols >= c).count());
            lists.push(cols + width);
            let first = (content.start + bytes).min(end)..end;
            leaf = Some(Leaf {
                kind: LeafKind::Item,
                lines: Some(first).filter(|r| !r.is_empty()).into_iter().collect(),
            });
            continue;
        }
        match leaf.as_mut() {
            Some(l) if paragraph_open => l.lines.push(content),
            _ => {
                close(&mut leaf, &mut leaves);
                leaf = Some(Leaf {
                    kind: LeafKind::Paragraph,
                    lines: vec![content],
                });
            }
        }
    }
    if let Some(f) = fence {
        code.push(f.start..body.len());
    }
    close(&mut leaf, &mut leaves);
    Blocks { code, leaves }
}

/// Whether the byte at `at` is escaped: an odd run of backslashes right before it, from `from`.
fn escaped(body: &str, from: usize, at: usize) -> bool {
    body.as_bytes()[from..at]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 1
}

/// The code spans of one leaf block, in order: a run of backticks, unless escaped, up to the next
/// run of the same length in the same block. Backslashes inside a span are text.
fn code_spans(body: &str, lines: &[Range<usize>], out: &mut Vec<Range<usize>>) {
    // (start, length, whether its first backtick is escaped)
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    for line in lines {
        let bytes = body.as_bytes();
        let mut i = line.start;
        while i < line.end {
            if bytes[i] == b'`' {
                let n = bytes[i..line.end]
                    .iter()
                    .take_while(|&&b| b == b'`')
                    .count();
                runs.push((i, n, escaped(body, line.start, i)));
                i += n;
            } else {
                i += 1;
            }
        }
    }
    let mut by_length: std::collections::HashMap<usize, Vec<usize>> =
        std::collections::HashMap::new();
    for (k, &(_, n, _)) in runs.iter().enumerate() {
        by_length.entry(n).or_default().push(k);
    }
    let mut k = 0;
    while k < runs.len() {
        let (at, n, esc) = runs[k];
        let (open, n) = if esc { (at + 1, n - 1) } else { (at, n) };
        let close = by_length.get(&n).and_then(|ks| {
            let i = ks.partition_point(|&j| j <= k);
            ks.get(i).copied()
        });
        match close {
            Some(j) if n > 0 => {
                out.push(open..runs[j].0 + n);
                k = j + 1;
            }
            _ => k += 1,
        }
    }
}

fn is_block_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

/// The block id ending a paragraph or list item: `^id` closing its last line, after a space or
/// alone on it, unless in the code span `last_code`, the last of the block's.
fn block_id(body: &str, last: &Range<usize>, last_code: Option<&Range<usize>>) -> Option<BlockId> {
    let line = body[last.clone()].trim_end_matches([' ', '\t']);
    let caret = line.rfind('^')?;
    let id = &line[caret + 1..];
    let alone = line[..caret]
        .chars()
        .next_back()
        .is_none_or(|c| c == ' ' || c == '\t');
    let start = last.start + caret;
    let in_code = last_code.is_some_and(|r| r.start <= start && start < r.end);
    (alone && !id.is_empty() && id.chars().all(is_block_char) && !in_code).then(|| BlockId {
        id: id.to_string(),
        span: start..start + 1 + id.len(),
    })
}

/// The byte ranges of `body` that are code: fenced and indented code blocks (a fence left open
/// runs to the end) and inline code spans. Sorted, never overlapping.
pub fn code_ranges(body: &str) -> Vec<Range<usize>> {
    read(body).0
}

/// Code ranges and block ids, from one pass over the blocks.
fn read(body: &str) -> (Vec<Range<usize>>, Vec<BlockId>) {
    let start = if body.starts_with('\u{feff}') { 3 } else { 0 };
    let Blocks { mut code, leaves } = blocks(body, start);
    let mut ids = Vec::new();
    for leaf in &leaves {
        let from = code.len();
        code_spans(body, &leaf.lines, &mut code);
        if leaf.kind == LeafKind::Heading {
            continue;
        }
        if let Some(last) = leaf.lines.last()
            && let Some(id) = block_id(body, last, code[from..].last())
        {
            ids.push(id);
        }
    }
    code.sort_by_key(|r| r.start);
    (code, ids)
}

/// `body` with every byte of code but its line breaks made `x`, so links are matched only
/// outside code while code inside a link's text (`` [a `]` b](...) ``) stays part of it. Offsets
/// are the body's; text is taken from the body itself.
fn masked<'a>(body: &'a str, code: &[Range<usize>]) -> std::borrow::Cow<'a, str> {
    if code.is_empty() {
        return body.into();
    }
    let mut bytes = body.as_bytes().to_vec();
    for r in code {
        for b in &mut bytes[r.clone()] {
            if *b != b'\n' {
                *b = b'x';
            }
        }
    }
    String::from_utf8(bytes)
        .expect("whole characters made ASCII")
        .into()
}

/// Reads every link and block id in `body`.
pub fn scan(body: &str) -> Scan {
    let (code, blocks) = read(body);
    let masked = masked(body, &code);
    let mut links: Vec<ScannedLink> = wikilink_re()
        .captures_iter(&masked)
        .filter_map(|cap| wikilink(body, &cap))
        .collect();
    let uris: Vec<ScannedLink> = md_link_re()
        .captures_iter(&masked)
        .filter_map(|cap| uri_link(body, &cap))
        .filter(|l| {
            !links
                .iter()
                .any(|w| w.span.start < l.span.end && l.span.start < w.span.end)
        })
        .collect();
    links.extend(uris);
    links.sort_by_key(|l| l.span.start);
    Scan { links, blocks }
}

/// Where a link starts once an escaped `!` is taken as text, and whether it is an embed; `None`
/// when its `[` is escaped, so it is no link.
fn link_start(
    body: &str,
    bang: Option<regex::Match>,
    whole: regex::Match,
) -> Option<(usize, bool)> {
    let embed = bang.is_some_and(|m| !m.as_str().is_empty());
    let escaped = escaped(body, 0, whole.start());
    if !embed {
        return (!escaped).then_some((whole.start(), false));
    }
    Some(if escaped {
        (whole.start() + 1, false)
    } else {
        (whole.start(), true)
    })
}

fn wikilink(body: &str, cap: &regex::Captures) -> Option<ScannedLink> {
    let whole = cap.get(0)?;
    let (start, embed) = link_start(body, cap.get(1), whole)?;
    let piped = cap.get(4).is_some();
    // `[[Title\|alias]]`: the backslash keeps a table's cell whole and is not the title's.
    let unpiped = |text: &str| -> String {
        let text = if piped {
            text.strip_suffix('\\').unwrap_or(text)
        } else {
            text
        };
        text.to_string()
    };
    let fragment_text = cap.get(3).map(|m| body[m.start() + 1..m.end()].to_string());
    let title_text = cap
        .get(2)
        .map_or(String::new(), |m| body[m.range()].to_string());
    let (title_text, fragment_text) = match fragment_text {
        Some(f) => (title_text, Some(unpiped(&f))),
        None => (unpiped(&title_text), None),
    };
    let title = title_text.trim();
    let fragment = fragment_text.as_deref().and_then(wiki_fragment);
    if title.is_empty() && fragment.is_none() {
        return None;
    }
    let target = match &fragment {
        Some(Fragment::Block(b)) => {
            passage_of_block(b).map(|r| LinkRef::known(RefKind::Passage, r))
        }
        _ => None,
    };
    Some(ScannedLink {
        form: if embed {
            LinkForm::Embed
        } else {
            LinkForm::Wikilink
        },
        span: start..whole.end(),
        title: (!title.is_empty()).then(|| title.to_string()),
        here: title.is_empty(),
        target,
        note_ref: None,
        fragment,
    })
}

/// A wikilink's text after `#`, taken as written: a wikilink is not percent-encoded.
fn wiki_fragment(text: &str) -> Option<Fragment> {
    let text = text.trim();
    match text.strip_prefix('^') {
        Some(block) => {
            let block = block.trim();
            (!block.is_empty()).then(|| Fragment::Block(block.to_string()))
        }
        None => (!text.is_empty()).then(|| Fragment::Heading(text.to_string())),
    }
}

fn uri_link(body: &str, cap: &regex::Captures) -> Option<ScannedLink> {
    let whole = cap.get(0)?;
    let dest = body[cap.get(2).or_else(|| cap.get(3))?.range()].trim();
    let scheme = dest.get(..SCHEME.len())?;
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let (start, embed) = link_start(body, cap.get(1), whole)?;
    let (mut target, fragment) = uri_target(dest);
    // `bookmole://note/<ref>#^p-<passage>` names the note and, as `[[Title#^p-...]]` does, the
    // passage.
    let mut note_ref = None;
    if let (Some(Fragment::Block(b)), Some((RefKind::Note, note))) =
        (&fragment, target.as_ref().and_then(LinkRef::parsed))
        && let Some(passage) = passage_of_block(b)
    {
        note_ref = Some(note);
        target = Some(LinkRef::known(RefKind::Passage, passage));
    }
    Some(ScannedLink {
        form: if embed {
            LinkForm::Embed
        } else {
            LinkForm::Uri
        },
        span: start..whole.end(),
        title: None,
        here: false,
        target,
        note_ref,
        fragment,
    })
}

/// A destination without its query string: `bookmole://passage/<ref>?x=1#h` is read as
/// `bookmole://passage/<ref>#h`.
fn without_query(dest: &str) -> std::borrow::Cow<'_, str> {
    let (before, fragment) = match dest.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (dest, None),
    };
    match (before.split_once('?'), fragment) {
        (None, _) => dest.into(),
        (Some((path, _)), Some(f)) => format!("{path}#{f}").into(),
        (Some((path, _)), None) => path.into(),
    }
}

/// What a `bookmole://` destination names. One this build cannot read is kept as written, so it
/// is listed (and never resolves) rather than lost.
fn uri_target(dest: &str) -> (Option<LinkRef>, Option<Fragment>) {
    let dest = without_query(dest);
    match Uri::parse(&dest) {
        Some(Uri::Entity(u)) => (Some(LinkRef::known(u.kind, u.reference)), u.fragment),
        Some(Uri::Other { kind, rest }) => (
            Some(LinkRef {
                kind,
                reference: rest,
            }),
            None,
        ),
        None => {
            let path = dest[SCHEME.len()..].split('#').next().unwrap_or_default();
            let (kind, rest) = path.split_once('/').unwrap_or((path, ""));
            if kind.is_empty() {
                return (None, None);
            }
            let rest = rest.trim_end_matches('/');
            let reference = Ref::parse(rest).map_or_else(|| rest.to_string(), |r| r.to_string());
            (
                Some(LinkRef {
                    kind: kind.to_ascii_lowercase(),
                    reference,
                }),
                None,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const REF: &str = "0123456789abcdefghjkmnpqrs";

    fn one(body: &str) -> ScannedLink {
        let links = scan(body).links;
        assert_eq!(links.len(), 1, "{body:?}: {links:?}");
        links.into_iter().next().unwrap()
    }

    fn titles(body: &str) -> Vec<Option<String>> {
        scan(body).links.into_iter().map(|l| l.title).collect()
    }

    #[test]
    fn every_wikilink_form_reads() {
        let l = one("See [[Middlemarch]].");
        assert_eq!(l.form, LinkForm::Wikilink);
        assert_eq!(l.title.as_deref(), Some("Middlemarch"));
        assert_eq!(l.span, 4..19);
        assert_eq!(l.fragment, None);

        let l = one("[[Middlemarch|the novel]]");
        assert_eq!(l.title.as_deref(), Some("Middlemarch"));
        assert_eq!(l.fragment, None);

        let l = one("[[Middlemarch#Book One: Miss Brooke]]");
        assert_eq!(
            l.fragment,
            Some(Fragment::Heading("Book One: Miss Brooke".into()))
        );

        let l = one("[[Middlemarch#^finale]]");
        assert_eq!(l.fragment, Some(Fragment::Block("finale".into())));
        assert_eq!(l.target, None);

        let l = one("[[ Middlemarch # Prelude | see ]]");
        assert_eq!(l.title.as_deref(), Some("Middlemarch"));
        assert_eq!(l.fragment, Some(Fragment::Heading("Prelude".into())));

        let l = one("x ![[Middlemarch#^finale]] y");
        assert_eq!(l.form, LinkForm::Embed);
        assert_eq!(l.span, 2..26);

        let l = one("[[#Prelude]]");
        assert_eq!(l.title, None);
        assert!(l.here);
        assert_eq!(l.fragment, Some(Fragment::Heading("Prelude".into())));

        assert!(
            scan("[[]] [[ ]] [[#]] [[|x]] [single] [[a\nb]]")
                .links
                .is_empty()
        );
    }

    #[test]
    fn a_passage_block_is_a_link_to_the_note_and_to_the_passage() {
        let l = one(&format!("[[Middlemarch#^p-{REF}|the finale]]"));
        assert_eq!(l.title.as_deref(), Some("Middlemarch"));
        assert_eq!(l.fragment, Some(Fragment::Block(format!("p-{REF}"))));
        let target = l.target.unwrap();
        assert_eq!(target.kind, "passage");
        assert_eq!(target.reference, REF);
        // Read case-blind, kept canonical.
        let l = one(&format!("[[Middlemarch#^P-{}]]", REF.to_uppercase()));
        assert_eq!(l.target.unwrap().reference, REF);
        // Not a reference: only a block.
        assert_eq!(one("[[Middlemarch#^p-finale]]").target, None);
    }

    #[test]
    fn bookmole_uris_read_and_other_links_do_not() {
        let l = one(&format!(
            "“Who can quit young lives” [Who can quit](bookmole://passage/{REF})"
        ));
        assert_eq!(l.form, LinkForm::Uri);
        assert_eq!(l.title, None);
        assert_eq!(
            l.target,
            Some(LinkRef {
                kind: "passage".into(),
                reference: REF.into()
            })
        );

        let l = one(&format!(
            "![x](BOOKMOLE://Note/{}#Prelude%20One)",
            REF.to_uppercase()
        ));
        assert_eq!(l.form, LinkForm::Embed);
        assert_eq!(l.target.as_ref().unwrap().kind, "note");
        assert_eq!(l.target.as_ref().unwrap().reference, REF);
        assert_eq!(l.fragment, Some(Fragment::Heading("Prelude One".into())));

        let l = one(&format!("[x](<bookmole://note/{REF}#^p-1> \"a title\")"));
        assert_eq!(l.fragment, Some(Fragment::Block("p-1".into())));

        let l = one("[a newer kind](bookmole://canvas/abc#x)");
        assert_eq!(
            l.target,
            Some(LinkRef {
                kind: "canvas".into(),
                reference: "abc#x".into()
            })
        );
        let l = one("[a typo](bookmole://passage/not-a-reference)");
        assert_eq!(l.target.unwrap().reference, "not-a-reference");
        assert_eq!(one("[x](bookmole://)").target, None);

        assert!(
            scan("[a](https://example.org) [b](Middlemarch.md) [c] (bookmole://item/x)")
                .links
                .is_empty()
        );
        let l = one("[see [the] text](bookmole://item/x)");
        assert_eq!(l.span.start, 0);
    }

    #[test]
    fn a_wikilink_wins_over_a_markdown_link_it_overlaps() {
        let s = scan("[[Middlemarch]](bookmole://item/x)");
        assert_eq!(
            titles("[[Middlemarch]](bookmole://item/x)"),
            [Some("Middlemarch".into())]
        );
        assert_eq!(s.links[0].span, 0..15);
    }

    #[test]
    fn code_is_not_read() {
        let body = "\
[[Before]]
```rust
[[In a fence]] ^not-a-block
```
~~~
[[Tilde fence]]
~~~~
`[[Inline]]` and ``a ` [[Doubled]]`` then [[After]] ^real

    ```not a fence: indented code [[Indented]]
";
        assert_eq!(titles(body), [Some("Before".into()), Some("After".into())]);
        let blocks = scan(body).blocks;
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].id, "real");
        assert_eq!(&body[blocks[0].span.clone()], "^real");
    }

    #[test]
    fn a_fence_takes_any_info_string_and_an_unclosed_one_runs_to_the_end() {
        assert_eq!(
            titles("```{.python title=\"x\"}\n[[No]]\n```\n[[Yes]]"),
            [Some("Yes".into())]
        );
        assert_eq!(
            titles("> ```\n> [[Quoted code]]\n> ```\n[[Yes]]"),
            [Some("Yes".into())]
        );
        assert!(titles("[[Yes]]\n```\n[[No]]\n").len() == 1);
        // Three backticks with another backtick on the line are inline code, not a fence.
        assert_eq!(titles("```a`b```\n[[Yes]]"), [Some("Yes".into())]);
    }

    #[test]
    fn an_unclosed_backtick_is_text_and_a_span_stays_in_its_paragraph() {
        assert_eq!(titles("a ` b [[Yes]]"), [Some("Yes".into())]);
        assert_eq!(
            titles("a ` b\n\n[[Yes]] ` c"),
            [Some("Yes".into())],
            "a code span does not cross a blank line"
        );
        assert!(titles("a ` b\n[[No]] ` c").is_empty());
    }

    fn ids(body: &str) -> Vec<String> {
        scan(body).blocks.into_iter().map(|b| b.id).collect()
    }

    #[test]
    fn block_ids_end_a_paragraph_or_a_list_item() {
        let body = "Dorothea's ardour. ^not-the-end\r\nAnd her cousin's. ^ardour\r\n\n\
                    - an item ^item-1\n- another ^item-2\n  continued ^continued\n\n\
                    # A heading ^heading\n\n> quoted\n> ^quoted\n\n\
                    mid ^line text\n\nx^glued\n\n^bad_id\n\n^alone";
        assert_eq!(
            ids(body),
            ["ardour", "item-1", "continued", "quoted", "alone"]
        );
        assert_eq!(ids("`code ^x`\n\ntext `^y`"), Vec::<String>::new());
    }

    #[test]
    fn indented_code_is_not_read_and_does_not_interrupt_a_paragraph() {
        assert_eq!(
            titles("Text\n\n    [[No]]\n\t[[Nor this]]\n\n[[Yes]]"),
            [Some("Yes".into())]
        );
        assert_eq!(
            titles("A paragraph\n    [[Lazy]] goes on"),
            [Some("Lazy".into())]
        );
        assert_eq!(
            titles("- an item\n\n      [[No]]\n\n  [[In the item]]"),
            [Some("In the item".into())]
        );
        assert_eq!(
            titles("- an item\n\n  ```\n  [[No]]\n  ```\n- [[Yes]]"),
            [Some("Yes".into())]
        );
    }

    #[test]
    fn a_code_span_never_crosses_a_block_and_an_escaped_backtick_opens_none() {
        assert_eq!(titles("[[a `b` c]]"), [Some("a `b` c".into())]);
        assert_eq!(titles("- a `b\n- c` [[Yes]]"), [Some("Yes".into())]);
        assert_eq!(titles("# A `heading\n[[Yes]] `"), [Some("Yes".into())]);
        assert_eq!(titles("> a `b\n\nc` [[Yes]]"), [Some("Yes".into())]);
        assert_eq!(titles("\\`[[Yes]]`"), [Some("Yes".into())]);
        assert!(
            titles("\\\\`[[No]]`").is_empty(),
            "an escaped backslash escapes nothing"
        );
        assert_eq!(
            titles("`a\\`[[Yes]]`"),
            [Some("Yes".into())],
            "a backslash in a span is text, so the span ends at the second backtick"
        );
    }

    #[test]
    fn a_leading_byte_order_mark_is_not_text() {
        assert_eq!(
            titles("\u{feff}```\n[[No]]\n```\n[[Yes]]"),
            [Some("Yes".into())]
        );
        assert_eq!(ids("\u{feff}^first"), ["first"]);
    }

    #[test]
    fn code_and_escapes_in_link_text_keep_the_link() {
        for text in ["a `b` c", "a \\] b", "`]`", "a \\[ b"] {
            let body = format!("[{text}](bookmole://passage/{REF})");
            let l = one(&body);
            assert_eq!(l.span, 0..body.len(), "{body}");
        }
        assert!(
            scan(&format!("`[a](bookmole://passage/{REF})`"))
                .links
                .is_empty()
        );
        assert!(
            scan(&format!("\\[a](bookmole://passage/{REF})"))
                .links
                .is_empty()
        );
        let l = one(&format!("\\![a](bookmole://passage/{REF})"));
        assert_eq!((l.form, l.span.start), (LinkForm::Uri, 2));
    }

    #[test]
    fn escapes_and_nested_brackets_in_wikilinks() {
        assert!(scan("\\[[Middlemarch]]").links.is_empty());
        let l = one("\\![[Middlemarch]]");
        assert_eq!((l.form, l.span.start), (LinkForm::Wikilink, 2));
        assert_eq!(titles("\\\\[[Middlemarch]]"), [Some("Middlemarch".into())]);

        let l = one("| novel | [[Middlemarch\\|the novel]] |");
        assert_eq!(l.title.as_deref(), Some("Middlemarch"));
        let l = one("| [[Middlemarch#Finale\\|the end]] |");
        assert_eq!(l.fragment, Some(Fragment::Heading("Finale".into())));

        // The innermost pair is the link, and the brackets around it are text.
        let l = one("[[[[Middlemarch]]]]");
        assert_eq!(
            (l.title.as_deref(), l.span.clone()),
            (Some("Middlemarch"), 2..17)
        );
        assert_eq!(one("[[[Middlemarch]]]").span, 1..16);
    }

    #[test]
    fn a_query_string_is_not_part_of_a_reference() {
        let l = one(&format!("[x](bookmole://passage/{REF}?from=share#Prelude)"));
        let target = l.target.unwrap();
        assert_eq!(
            (target.kind.as_str(), target.reference.as_str()),
            ("passage", REF)
        );
        assert_eq!(l.fragment, Some(Fragment::Heading("Prelude".into())));
        let l = one(&format!("[x](bookmole://item/{REF}?a=1)"));
        assert_eq!(
            l.target.unwrap().parsed().map(|(k, _)| k),
            Some(RefKind::Item)
        );
    }

    #[test]
    fn a_passage_block_in_a_note_uri_is_a_link_to_the_passage_too() {
        let note = "1123456789abcdefghjkmnpqrs";
        let l = one(&format!("[x](bookmole://note/{note}#^p-{REF})"));
        assert_eq!(l.note_ref.map(|r| r.to_string()).as_deref(), Some(note));
        let target = l.target.unwrap();
        assert_eq!(
            (target.kind.as_str(), target.reference.as_str()),
            ("passage", REF)
        );
        assert_eq!(l.fragment, Some(Fragment::Block(format!("p-{REF}"))));
        let l = one(&format!("[x](bookmole://note/{note}#^q1)"));
        assert_eq!(
            (l.note_ref, l.target.unwrap().kind.as_str()),
            (None, "note")
        );
    }

    #[test]
    fn spans_are_the_links_as_written() {
        let body = format!("é [[Middlemarch]] — ![q](bookmole://passage/{REF}) [[#^b]]");
        let spans: Vec<&str> = scan(&body)
            .links
            .iter()
            .map(|l| &body[l.span.clone()])
            .collect();
        assert_eq!(
            spans,
            [
                "[[Middlemarch]]".to_string(),
                format!("![q](bookmole://passage/{REF})"),
                "[[#^b]]".to_string()
            ]
        );
    }

    fn sound(body: &str) -> Result<(), TestCaseError> {
        let s = scan(body);
        let mut last = 0;
        for l in &s.links {
            prop_assert!(l.span.start < l.span.end && l.span.end <= body.len());
            prop_assert!(body.is_char_boundary(l.span.start) && body.is_char_boundary(l.span.end));
            prop_assert!(
                l.span.start >= last,
                "links overlap or go back: {:?}",
                s.links
            );
            last = l.span.end;
            if let Some(t) = &l.title {
                prop_assert!(!t.is_empty() && body[l.span.clone()].contains(t.as_str()));
            }
            prop_assert!(!l.here || (l.title.is_none() && l.fragment.is_some()));
            prop_assert!(
                l.title.is_some() || l.here || matches!(l.form, LinkForm::Uri | LinkForm::Embed)
            );
        }
        for b in &s.blocks {
            prop_assert_eq!(&body[b.span.clone()], format!("^{}", b.id));
        }
        for r in code_ranges(body) {
            prop_assert!(r.start <= r.end && r.end <= body.len());
            prop_assert!(body.is_char_boundary(r.start) && body.is_char_boundary(r.end));
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn any_text_scans_without_panicking(body in any::<String>()) {
            sound(&body)?;
        }

        #[test]
        fn markdown_shaped_text_scans_soundly(
            body in r"(?s)([\[\]!#^|`~()\n a-zé<>-]|bookmole://|passage/|0123456789abcdefghjkmnpqrs){0,120}"
        ) {
            sound(&body)?;
        }

        #[test]
        fn a_well_formed_link_reads_back_wherever_it_sits(
            before in "([a-z]{1,8}[ \n]){0,5}",
            after in "([ \n][a-z]{1,8}){0,5}",
            title in "[A-Za-z][A-Za-z ]{0,12}[A-Za-z]",
            heading in proptest::option::of("[A-Za-z][A-Za-z ]{0,8}"),
        ) {
            let fragment = heading.as_ref().map(|h| format!("#{h}")).unwrap_or_default();
            let link = format!("[[{title}{fragment}]]");
            let body = format!("{before}{link}{after}");
            let s = scan(&body);
            prop_assert_eq!(s.links.len(), 1);
            let l = &s.links[0];
            prop_assert_eq!(&body[l.span.clone()], link.as_str());
            prop_assert_eq!(l.title.as_deref(), Some(title.as_str()));
            prop_assert_eq!(&l.fragment, &heading.map(|h| Fragment::Heading(h.trim().to_string())));
        }
    }
}
