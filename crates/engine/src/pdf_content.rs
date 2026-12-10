//! A content stream read one operation at a time, so a page's operations are never all held at
//! once: a stream of a few megabytes is millions of them.

use lopdf::{Object, StringFormat};

/// Operands kept for one operator; an operator given more is not one this crate reads.
const MAX_OPERANDS: usize = 64;
/// Items kept of one array. A `TJ` with more is reported as [`ContentOps::cut`].
pub(crate) const MAX_ARRAY_ITEMS: usize = 65_536;
/// Arrays and dictionaries inside one another, past which the rest is skipped unread.
const MAX_NESTING: usize = 8;
/// Bytes read past a possible end of an inline image's data to see that content goes on there.
const MAX_EI_LOOKAHEAD_BYTES: usize = 1024;
/// Operations read past it to the same end.
const MAX_EI_LOOKAHEAD_OPS: usize = 16;
/// Bytes read ahead of possible ends of inline images in one stream read by
/// [`ContentOps::advance`], all told; past it the rest of the stream is not read.
const MAX_EI_LOOKAHEAD_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Every operator a content stream may hold outside an inline image.
const OPERATORS: &[&[u8]] = &[
    b"b", b"B", b"b*", b"B*", b"BDC", b"BI", b"BMC", b"BT", b"BX", b"c", b"cm", b"CS", b"cs", b"d",
    b"d0", b"d1", b"Do", b"DP", b"EMC", b"ET", b"EX", b"f", b"F", b"f*", b"G", b"g", b"gs", b"h",
    b"i", b"j", b"J", b"K", b"k", b"l", b"m", b"M", b"MP", b"n", b"q", b"Q", b"re", b"RG", b"rg",
    b"ri", b"s", b"S", b"SC", b"sc", b"SCN", b"scn", b"sh", b"T*", b"Tc", b"Td", b"TD", b"Tf",
    b"Tj", b"TJ", b"TL", b"Tm", b"Tr", b"Ts", b"Tw", b"Tz", b"v", b"w", b"W", b"W*", b"y", b"'",
    b"\"",
];

/// The operations of a content stream, in order.
pub(crate) struct ContentOps<'b> {
    bytes: &'b [u8],
    at: usize,
    /// The operator [`ContentOps::advance`] stopped at.
    pub(crate) operator: &'b [u8],
    /// Its operands. A dictionary is `Null`: nothing here reads one.
    pub(crate) operands: Vec<Object>,
    /// Whether an operand of this operation was cut at a cap, so what it shows is not all here.
    pub(crate) cut: bool,
    /// Whether the end of an inline image could not be found, so what followed it was not read.
    pub(crate) incomplete: bool,
    /// Reading ahead of an inline image's end: an inline image met here is not entered.
    lookahead: bool,
    /// What may still be read ahead of possible ends of inline images.
    lookahead_left: usize,
}

fn is_space(b: u8) -> bool {
    matches!(b, 0 | b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

fn is_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl<'b> ContentOps<'b> {
    pub(crate) fn new(bytes: &'b [u8]) -> ContentOps<'b> {
        ContentOps {
            bytes,
            at: 0,
            operator: b"",
            operands: Vec::new(),
            cut: false,
            incomplete: false,
            lookahead: false,
            lookahead_left: MAX_EI_LOOKAHEAD_TOTAL_BYTES,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while let Some(b) = self.peek() {
            if is_space(b) {
                self.at += 1;
            } else if b == b'%' {
                while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
                    self.at += 1;
                }
            } else {
                break;
            }
        }
    }

    /// The run of bytes up to the next space or delimiter.
    fn word(&mut self) -> &'b [u8] {
        let from = self.at;
        while self
            .peek()
            .is_some_and(|b| !is_space(b) && !is_delimiter(b))
        {
            self.at += 1;
        }
        &self.bytes[from..self.at]
    }

    fn literal_string(&mut self) -> Vec<u8> {
        self.at += 1;
        let mut out = Vec::new();
        let mut depth = 1usize;
        while let Some(b) = self.peek() {
            self.at += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(b);
                }
                b'\\' => {
                    let Some(e) = self.peek() else { break };
                    self.at += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'0'..=b'7' => {
                            let mut n = u32::from(e - b'0');
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d @ b'0'..=b'7') => {
                                        n = n * 8 + u32::from(d - b'0');
                                        self.at += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((n & 0xff) as u8);
                        }
                        // A backslash before a line end joins the lines.
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.at += 1;
                            }
                        }
                        b'\n' => {}
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }
        out
    }

    fn hex_string(&mut self) -> Vec<u8> {
        self.at += 1;
        let mut out = Vec::new();
        let mut high: Option<u8> = None;
        while let Some(b) = self.peek() {
            self.at += 1;
            if b == b'>' {
                break;
            }
            if let Some(d) = hex(b) {
                match high.take() {
                    Some(h) => out.push(h << 4 | d),
                    None => high = Some(d),
                }
            }
        }
        if let Some(h) = high {
            out.push(h << 4);
        }
        out
    }

    fn name(&mut self) -> Vec<u8> {
        self.at += 1;
        let raw = self.word();
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'#'
                && let (Some(h), Some(l)) = (
                    raw.get(i + 1).copied().and_then(hex),
                    raw.get(i + 2).copied().and_then(hex),
                )
            {
                out.push(h << 4 | l);
                i += 3;
            } else {
                out.push(raw[i]);
                i += 1;
            }
        }
        out
    }

    fn number(word: &[u8]) -> Object {
        let text = std::str::from_utf8(word).unwrap_or("");
        if let Ok(n) = text.parse::<i64>() {
            return Object::Integer(n);
        }
        match text.parse::<f32>() {
            Ok(n) if n.is_finite() => Object::Real(n),
            _ => Object::Integer(0),
        }
    }

    /// Skips to the end of the dictionary or array just entered, whatever it holds, without
    /// going deeper for what it holds.
    fn skip_nested(&mut self) {
        let mut open = 1usize;
        while open > 0 {
            self.skip_space();
            let Some(b) = self.peek() else { return };
            let twice = self.bytes.get(self.at + 1) == Some(&b);
            match b {
                b'(' => {
                    self.literal_string();
                }
                b'<' if twice => {
                    self.at += 2;
                    open += 1;
                }
                b'<' => {
                    self.hex_string();
                }
                b'>' if twice => {
                    self.at += 2;
                    open -= 1;
                }
                b'[' => {
                    self.at += 1;
                    open += 1;
                }
                b']' => {
                    self.at += 1;
                    open -= 1;
                }
                _ => {
                    if self.word().is_empty() {
                        self.at += 1;
                    }
                }
            }
        }
    }

    /// The operand starting here, or `None` where an operator starts instead.
    fn value(&mut self, depth: usize) -> Option<Object> {
        let b = self.peek()?;
        Some(match b {
            b'(' => Object::String(self.literal_string(), StringFormat::Literal),
            b'<' if self.bytes.get(self.at + 1) == Some(&b'<') => {
                self.at += 2;
                self.skip_nested();
                Object::Null
            }
            b'<' => Object::String(self.hex_string(), StringFormat::Hexadecimal),
            b'/' => Object::Name(self.name()),
            b'[' => {
                self.at += 1;
                if depth >= MAX_NESTING {
                    self.cut = true;
                    self.skip_nested();
                    return Some(Object::Null);
                }
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    match self.peek() {
                        None => break,
                        Some(b']') => {
                            self.at += 1;
                            break;
                        }
                        Some(_) => match self.value(depth + 1) {
                            Some(item) if items.len() < MAX_ARRAY_ITEMS => items.push(item),
                            Some(_) => self.cut = true,
                            None => {
                                if self.word().is_empty() {
                                    self.at += 1;
                                }
                            }
                        },
                    }
                }
                Object::Array(items)
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => Self::number(self.word()),
            _ => return None,
        })
    }

    /// Skips an inline image: its dictionary up to `ID`, then its data. The data's length is
    /// taken from `/L` or `/Length` where the image gives one and an `EI` follows it there.
    /// Otherwise the data ends at the first `EI` after which the stream goes on as content
    /// does; an `EI` inside the data is followed by more data. Where no end is found the rest
    /// of the stream is skipped and [`ContentOps::incomplete`] says so.
    fn skip_inline_image(&mut self) {
        let mut length: Option<usize> = None;
        let mut key: Option<Vec<u8>> = None;
        loop {
            self.skip_space();
            if self.peek().is_none() {
                self.incomplete = true;
                return;
            }
            if let Some(value) = self.value(0) {
                match key.take() {
                    None => {
                        if let Object::Name(name) = value {
                            key = Some(name);
                        }
                    }
                    Some(name) => {
                        if (name == b"L" || name == b"Length")
                            && let Object::Integer(n) = value
                        {
                            length = usize::try_from(n).ok();
                        }
                    }
                }
                continue;
            }
            let word = self.word();
            if word == b"ID" {
                break;
            }
            if word.is_empty() {
                self.at += 1;
            }
            key = None;
        }
        // One white-space byte stands between `ID` and the data.
        let start = (self.at + 1).min(self.bytes.len());
        if let Some(end) = length.and_then(|n| start.checked_add(n)) {
            let mut at = end;
            while self.bytes.get(at).is_some_and(|b| is_space(*b)) {
                at += 1;
            }
            if self.ends_image_at(at) {
                self.at = at + 2;
                return;
            }
        }
        let mut at = start;
        while at + 1 < self.bytes.len() && self.lookahead_left > 0 {
            if self.ends_image_at(at) {
                let (follows, read) = self.content_follows(at + 2);
                self.lookahead_left = self.lookahead_left.saturating_sub(read);
                if follows {
                    self.at = at + 2;
                    return;
                }
            }
            at += 1;
        }
        self.at = self.bytes.len();
        self.incomplete = true;
    }

    /// Whether an `EI` standing as a word of its own on its right starts at `at`.
    fn ends_image_at(&self, at: usize) -> bool {
        self.bytes.get(at..at.saturating_add(2)) == Some(b"EI".as_slice())
            && self
                .bytes
                .get(at + 2)
                .is_none_or(|b| is_space(*b) || is_delimiter(*b))
    }

    /// Whether what starts at `at` reads as content: up to [`MAX_EI_LOOKAHEAD_OPS`] operations,
    /// within [`MAX_EI_LOOKAHEAD_BYTES`], each one a content stream may hold, or the stream's end.
    /// Also how many bytes were read to tell.
    fn content_follows(&self, at: usize) -> (bool, usize) {
        let Some(rest) = self.bytes.get(at..) else {
            return (true, 1);
        };
        let window = rest.get(..MAX_EI_LOOKAHEAD_BYTES).unwrap_or(rest);
        let cut_short = window.len() < rest.len();
        let mut ops = ContentOps::new(window);
        ops.lookahead = true;
        let mut follows = true;
        for read in 0..MAX_EI_LOOKAHEAD_OPS {
            if !ops.advance() {
                // The window's end is the stream's, or it came after operations; an operand
                // running past it says nothing.
                follows = !cut_short || read > 0;
                break;
            }
            if ops.operator == b"BI" {
                break;
            }
            if !OPERATORS.contains(&ops.operator) {
                // A word the window cut in two is not a wrong one.
                follows = cut_short && read > 0 && ops.at >= window.len();
                break;
            }
        }
        (follows, ops.at.max(1))
    }

    /// [`ContentOps::advance`], reading ahead of inline images' ends no more than `allowance`
    /// bytes and taking from it what was read.
    pub(crate) fn advance_within(&mut self, allowance: &mut usize) -> bool {
        self.lookahead_left = *allowance;
        let more = self.advance();
        *allowance = self.lookahead_left;
        more
    }

    /// Moves to the next operation; `false` at the end of the stream.
    pub(crate) fn advance(&mut self) -> bool {
        self.operands.clear();
        self.cut = false;
        loop {
            self.skip_space();
            if self.peek().is_none() {
                return false;
            }
            if let Some(operand) = self.value(0) {
                if self.operands.len() < MAX_OPERANDS {
                    self.operands.push(operand);
                } else {
                    self.cut = true;
                }
                continue;
            }
            let word = self.word();
            if word.is_empty() {
                // A delimiter that opens nothing.
                self.at += 1;
                continue;
            }
            if word == b"BI" && !self.lookahead {
                self.skip_inline_image();
                self.operands.clear();
                continue;
            }
            self.operator = word;
            return true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(bytes: &[u8]) -> Vec<(String, Vec<Object>)> {
        let mut out = Vec::new();
        let mut ops = ContentOps::new(bytes);
        while ops.advance() {
            out.push((
                String::from_utf8_lossy(ops.operator).into_owned(),
                ops.operands.clone(),
            ));
        }
        out
    }

    fn lit(s: &[u8]) -> Object {
        Object::String(s.to_vec(), StringFormat::Literal)
    }

    #[test]
    fn operations_are_read_with_their_operands() {
        let read = ops(
            b"q 1 0 0 -1 72.5 -.5 cm BT /F#31 12 Tf (Mid\\(dle\\)march \\101\\n) Tj \
              [(a) -250 <4142> 3.] TJ T* (x)' 1 2 (y)\" ET Q",
        );
        let names: Vec<&str> = read.iter().map(|(o, _)| o.as_str()).collect();
        assert_eq!(
            names,
            [
                "q", "cm", "BT", "Tf", "Tj", "TJ", "T*", "'", "\"", "ET", "Q"
            ]
        );
        assert_eq!(
            read[1].1,
            [
                Object::Integer(1),
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(-1),
                Object::Real(72.5),
                Object::Real(-0.5)
            ]
        );
        assert_eq!(
            read[3].1,
            [Object::Name(b"F1".to_vec()), Object::Integer(12)]
        );
        assert_eq!(read[4].1, [lit(b"Mid(dle)march A\n")]);
        assert_eq!(
            read[5].1,
            [Object::Array(vec![
                lit(b"a"),
                Object::Integer(-250),
                Object::String(b"AB".to_vec(), StringFormat::Hexadecimal),
                Object::Real(3.0),
            ])]
        );
        assert_eq!(read[8].1.len(), 3);
    }

    #[test]
    fn what_is_not_an_operation_is_stepped_over() {
        let read = ops(
            b"% a comment (Tj)\n/P << /MCID 0 /K [1 2 <</a (b)>>] >> BDC \
              BI /W 2 /H 2 /BPC 8 ID \x00(Tj\xff EI\x01 EI Q ) > ] } (z) Tj <4> Tj (unclosed",
        );
        let names: Vec<&str> = read.iter().map(|(o, _)| o.as_str()).collect();
        assert_eq!(names, ["BDC", "Q", "Tj", "Tj"]);
        assert_eq!(read[0].1, [Object::Name(b"P".to_vec()), Object::Null]);
        assert_eq!(read[2].1, [lit(b"z")]);
        assert_eq!(
            read[3].1,
            [Object::String(vec![0x40], StringFormat::Hexadecimal)]
        );
    }

    #[test]
    fn an_array_past_the_cap_is_cut_and_says_so() {
        let mut text = b"[".to_vec();
        for _ in 0..MAX_ARRAY_ITEMS + 10 {
            text.extend_from_slice(b"1 ");
        }
        text.extend_from_slice(b"] TJ (after) Tj");
        let mut ops = ContentOps::new(&text);
        assert!(ops.advance());
        assert!(ops.cut);
        let Object::Array(items) = &ops.operands[0] else {
            panic!()
        };
        assert_eq!(items.len(), MAX_ARRAY_ITEMS);
        assert!(ops.advance());
        assert!(!ops.cut);
        assert_eq!(ops.operands, [lit(b"after")]);
        assert!(!ops.advance());
    }

    #[test]
    fn nesting_past_the_cap_is_skipped_without_recursing_further() {
        let mut text = vec![b'['; 100_000];
        text.extend_from_slice(b" TJ (after) Tj");
        let mut ops = ContentOps::new(&text);
        let mut seen = 0;
        while ops.advance() {
            seen += 1;
        }
        assert!(seen <= 2);
    }

    fn names(bytes: &[u8]) -> (Vec<String>, bool) {
        let mut ops = ContentOps::new(bytes);
        let mut out = Vec::new();
        while ops.advance() {
            out.push(String::from_utf8_lossy(ops.operator).into_owned());
        }
        (out, ops.incomplete)
    }

    /// An image's data runs as long as it says, though an `EI` inside it is followed by more
    /// operations than are read ahead.
    #[test]
    fn an_inline_image_of_a_stated_length_ends_there() {
        let data = b"EI q Q q Q q Q q Q q Q q Q q Q q Q q Q q Q";
        let mut stream = format!("BI /W 1 /H 1 /L {} ID ", data.len()).into_bytes();
        stream.extend_from_slice(data);
        stream.extend_from_slice(b" EI (a) Tj");
        assert_eq!(names(&stream), (vec!["Tj".to_string()], false));
        let mut stream = format!("BI /Length {} ID ", data.len()).into_bytes();
        stream.extend_from_slice(data);
        stream.extend_from_slice(b"\nEI\n(a) Tj");
        assert_eq!(names(&stream), (vec!["Tj".to_string()], false));
        // A stated length that does not end at `EI` is not believed.
        let (read, incomplete) = names(b"BI /L 1 ID \xff\xfeEI \x01\x02 EI (a) Tj");
        assert_eq!((read, incomplete), (vec!["Tj".to_string()], false));
    }

    /// With no length, the image ends at the first `EI` after which the stream reads as content;
    /// one followed by data is data.
    #[test]
    fn an_inline_image_ends_where_content_goes_on() {
        assert_eq!(
            names(b"BI /W 4 /H 1 ID \x00EI \xff\xfe\x80 junk EI BT (a) Tj ET"),
            (
                vec!["BT".to_string(), "Tj".to_string(), "ET".to_string()],
                false
            )
        );
        assert_eq!(
            names(b"BI ID xxEI\x01EI"),
            (Vec::new(), false),
            "an `EI` at the stream's end ends the image"
        );
        assert_eq!(
            names(b"BI ID xx EI BI ID yy EI (b) Tj"),
            (vec!["Tj".to_string()], false)
        );
        // No end is found: the rest is not read, and the reader says so.
        assert_eq!(
            names(b"(a) Tj BI ID \x00EI Tj-not-content (b) Tj"),
            (vec!["Tj".to_string()], true)
        );
        assert_eq!(names(b"(a) Tj BI /W 1"), (vec!["Tj".to_string()], true));
    }

    /// Reading ahead is bounded for the stream as a whole, so data made of `EI`s each followed
    /// by a long string reads in time and ends the stream.
    #[test]
    fn reading_ahead_of_inline_images_is_bounded_per_stream() {
        let mut stream = b"BI ID ".to_vec();
        while stream.len() < 4 * MAX_EI_LOOKAHEAD_TOTAL_BYTES / MAX_EI_LOOKAHEAD_BYTES * 8 {
            stream.extend_from_slice(b"EI (");
        }
        stream.extend_from_slice(b" EI (a) Tj");
        let started = std::time::Instant::now();
        let (read, incomplete) = names(&stream);
        assert!(read.len() <= 1 && (incomplete || read == ["Tj"]));
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }
}
