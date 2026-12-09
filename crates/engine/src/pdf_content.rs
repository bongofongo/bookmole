//! A content stream read one operation at a time, so a page's operations are never all held at
//! once: a stream of a few megabytes is millions of them.

use lopdf::{Object, StringFormat};

/// Operands kept for one operator; an operator given more is not one this crate reads.
const MAX_OPERANDS: usize = 64;
/// Items kept of one array. A `TJ` with more is reported as [`ContentOps::cut`].
pub(crate) const MAX_ARRAY_ITEMS: usize = 65_536;
/// Arrays and dictionaries inside one another, past which the rest is skipped unread.
const MAX_NESTING: usize = 8;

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

    /// Skips an inline image: its dictionary up to `ID`, then its bytes up to an `EI` that
    /// stands alone.
    fn skip_inline_image(&mut self) {
        loop {
            self.skip_space();
            if self.peek().is_none() {
                return;
            }
            if self.value(0).is_some() {
                continue;
            }
            let word = self.word();
            if word == b"ID" {
                break;
            }
            if word.is_empty() {
                self.at += 1;
            }
        }
        self.at += 1;
        while self.at < self.bytes.len() {
            let alone_before = self.at == 0 || is_space(self.bytes[self.at - 1]);
            let alone_after = self.bytes.get(self.at + 2).is_none_or(|b| is_space(*b));
            if alone_before && alone_after && self.bytes[self.at..].starts_with(b"EI") {
                self.at += 2;
                return;
            }
            self.at += 1;
        }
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
            if word == b"BI" {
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
}
