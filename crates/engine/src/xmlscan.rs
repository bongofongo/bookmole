//! A bounded reader of the few XML elements the engine looks for in small documents it did not
//! write: a PDF's XMP packet and an arXiv answer. Not a parser: it finds elements by their
//! qualified name as written, reads their text and attributes, and never fails; text it cannot
//! read is no text.

/// One element found: its start tag after the name, and its content (`None` when it is empty).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Element<'a> {
    pub attrs: &'a str,
    pub inner: Option<&'a str>,
}

impl Element<'_> {
    /// The element's text with markup dropped, entities read and spaces collapsed.
    pub(crate) fn text(&self) -> String {
        self.inner.map(text_of).unwrap_or_default()
    }

    /// The value of the attribute `name`, entities read.
    pub(crate) fn attr(&self, name: &str) -> Option<String> {
        let bytes = self.attrs.as_bytes();
        let mut from = 0;
        while let Some(at) = self.attrs.get(from..)?.find(name) {
            let start = from + at;
            let end = start + name.len();
            from = end;
            let before_ok = start == 0 || bytes[start - 1].is_ascii_whitespace();
            let rest = self.attrs[end..].trim_start();
            if !before_ok || !rest.starts_with('=') {
                continue;
            }
            let rest = rest[1..].trim_start();
            let quote = rest.chars().next()?;
            if quote != '"' && quote != '\'' {
                return None;
            }
            let close = rest[1..].find(quote)?;
            return Some(unescape(&rest[1..1 + close]));
        }
        None
    }
}

/// At most `max` elements named `name` (qualified as written, `dc:title`), in document order.
pub(crate) fn elements<'a>(xml: &'a str, name: &str, max: usize) -> Vec<Element<'a>> {
    let mut out = Vec::new();
    let open = format!("<{name}");
    let close = format!("</{name}");
    let mut from = 0;
    while out.len() < max {
        let Some(at) = xml.get(from..).and_then(|s| s.find(&open)) else {
            break;
        };
        let after_name = from + at + open.len();
        from = after_name;
        match xml[after_name..].chars().next() {
            Some(c) if c.is_whitespace() || c == '>' || c == '/' => {}
            _ => continue,
        }
        let Some(tag_end) = start_tag_end(&xml[after_name..]) else {
            break;
        };
        let tag = &xml[after_name..after_name + tag_end];
        let body_from = after_name + tag_end + 1;
        from = body_from;
        if let Some(attrs) = tag.strip_suffix('/') {
            out.push(Element { attrs, inner: None });
            continue;
        }
        let Some(end) = find_close(&xml[body_from..], &close) else {
            break;
        };
        out.push(Element {
            attrs: tag,
            inner: Some(&xml[body_from..body_from + end]),
        });
        from = body_from + end + close.len();
    }
    out
}

/// Where the start tag that `s` continues ends (its `>`), with quoted values skipped.
fn start_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(i),
            (None, '<') => return None,
            _ => {}
        }
    }
    None
}

fn find_close(s: &str, close: &str) -> Option<usize> {
    let mut from = 0;
    loop {
        let at = from + s.get(from..)?.find(close)?;
        let rest = s[at + close.len()..].trim_start();
        if rest.starts_with('>') {
            return Some(at);
        }
        from = at + close.len();
    }
}

/// Content as text: CDATA kept as written, comments and tags dropped, entities read, spaces
/// collapsed.
pub(crate) fn text_of(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut rest = inner;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            out.push_str(&unescape(rest));
            break;
        };
        out.push_str(&unescape(&rest[..lt]));
        rest = &rest[lt..];
        if let Some(body) = rest.strip_prefix("<![CDATA[") {
            let end = body.find("]]>").unwrap_or(body.len());
            out.push_str(&body[..end]);
            rest = body.get(end + 3..).unwrap_or("");
        } else if let Some(body) = rest.strip_prefix("<!--") {
            rest = body.find("-->").map_or("", |end| &body[end + 3..]);
        } else {
            out.push(' ');
            rest = rest.find('>').map_or("", |end| &rest[end + 1..]);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The five named entities and numeric references read; anything else kept as written.
pub(crate) fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let Some(semi) = tail.get(..tail.len().min(12)).and_then(|t| t.find(';')) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let ch = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_are_found_by_name_with_their_text_and_attributes() {
        let xml = r#"<rdf:Description prism:doi="10.5555/a&amp;b">
            <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Middle&amp;march</rdf:li></rdf:Alt></dc:title>
            <dc:titled>not this</dc:titled>
            <x:empty a='1'/>
            <prism:doi>
              <![CDATA[10.5555/<cdata>]]>
            </prism:doi >
        </rdf:Description>"#;
        let titles = elements(xml, "dc:title", 8);
        assert_eq!(titles.len(), 1);
        assert_eq!(titles[0].text(), "Middle&march");
        let desc = elements(xml, "rdf:Description", 8);
        assert_eq!(desc[0].attr("prism:doi").as_deref(), Some("10.5555/a&b"));
        assert_eq!(desc[0].attr("doi"), None);
        let empty = elements(xml, "x:empty", 8);
        assert!(empty[0].inner.is_none());
        assert_eq!(empty[0].attr("a").as_deref(), Some("1"));
        assert_eq!(elements(xml, "prism:doi", 8)[0].text(), "10.5555/<cdata>");
    }

    #[test]
    fn broken_markup_finds_what_it_can_and_never_panics() {
        for xml in [
            "<dc:title>never closed",
            "<dc:title",
            "<dc:title a=\"unterminated>x</dc:title>",
            "&#xFFFFFFFF; &#99999999999; &bogus; & &",
            "<dc:title><![CDATA[open",
            "<dc:title><!-- open",
        ] {
            let found = elements(xml, "dc:title", 8);
            for e in found {
                let _ = e.text();
            }
            let _ = unescape(xml);
            let _ = text_of(xml);
        }
        assert_eq!(unescape("a &amp b &#65; &#x42;"), "a &amp b A B");
    }

    #[test]
    fn at_most_the_cap_is_returned() {
        let xml = "<a>1</a>".repeat(100);
        assert_eq!(elements(&xml, "a", 5).len(), 5);
    }
}
