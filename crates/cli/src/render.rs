use bookmole::{Book, Progress, RankedResult, Reading};

pub fn reading_line(r: &Reading, nth: usize, of: usize) -> String {
    let dates = match (r.started_at, r.finished_at) {
        (Some(a), Some(b)) => format!("{} → {}", date(a), date(b)),
        (Some(a), None) => format!("{} → …", date(a)),
        (None, Some(b)) => format!("? → {}", date(b)),
        (None, None) => "no dates".to_string(),
    };
    let page = r
        .current_page
        .map(|p| format!("  p.{p}"))
        .unwrap_or_default();
    let device = match (&r.ko_status, r.ko_percent, r.ko_rating) {
        (None, None, None) => String::new(),
        (s, pct, rating) => {
            let mut parts = Vec::new();
            if let Some(s) = s {
                parts.push(s.clone());
            }
            if let Some(p) = pct {
                parts.push(format!("{:.0}%", p * 100.0));
            }
            if let Some(n) = rating {
                parts.push(format!("{n}★"));
            }
            format!("  [ko {}]", parts.join(" "))
        }
    };
    format!(
        "reading {nth}/{of}  {}  {dates}{page}{device}  ({})",
        r.status, r.source
    )
}

/// Unix seconds as a plain date, without the time of day.
pub(crate) fn date(unix: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(unix)
        .ok()
        .map(|d| format!("{:04}-{:02}-{:02}", d.year(), d.month() as u8, d.day()))
        .unwrap_or_else(|| unix.to_string())
}

pub fn book_line(b: &Book) -> String {
    let id = b.id.map(|i| i.to_string()).unwrap_or_else(|| "-".into());
    let year = b
        .publish_year
        .map(|y| format!(" ({y})"))
        .unwrap_or_default();
    // A zero page count must not print as `[12/0]`; `Progress` reports it as absent.
    let p = Progress::of_book(b);
    let progress = match (p.is_finished(), p.page(), p.of()) {
        (true, ..) => "  [finished]".to_string(),
        (_, Some(page), Some(of)) => format!("  [{page}/{of}]"),
        (_, Some(page), None) => format!("  [p.{page}]"),
        _ => String::new(),
    };
    format!(
        "#{id}  {} — {}{year}{progress}",
        b.display_title(),
        b.display_authors()
    )
}

pub fn book_details(b: &Book) -> String {
    let mut out = String::new();
    let mut push = |label: &str, val: Option<String>| {
        if let Some(v) = val {
            out.push_str(&format!("  {label:<14} {v}\n"));
        }
    };
    push("id", b.id.map(|i| i.to_string()));
    push("title", b.title.clone());
    push("kind", b.shown_kind().map(str::to_string));
    push(
        "authors",
        (!b.authors.is_empty()).then(|| b.authors.join(", ")),
    );
    push(
        "translators",
        (!b.translators.is_empty()).then(|| b.translators.join(", ")),
    );
    push("publisher", b.publisher.clone());
    push("year", b.publish_year.map(|y| y.to_string()));
    push("language", b.language.clone());
    push("isbn-10", b.isbn_10.clone());
    push("isbn-13", b.isbn_13.clone());
    push("series", b.series_label());
    push(
        "subjects",
        (!b.subjects.is_empty()).then(|| b.subjects.join(", ")),
    );
    push("pages", b.page_count.map(|p| p.to_string()));
    push("current page", b.current_page.map(|p| p.to_string()));
    push("finished", b.finished.then(|| "yes".to_string()));
    push("openlibrary", b.openlibrary_key.clone());
    push("googlebooks", b.googlebooks_id.clone());
    push("cover", b.cover_path.clone().or(b.cover_url.clone()));
    if let Some(d) = &b.description {
        let short: String = d.chars().take(400).collect();
        let ellipsis = if d.chars().count() > 400 { "…" } else { "" };
        out.push_str(&format!("  {:<14} {short}{ellipsis}\n", "description"));
    }
    if let Some(fs) = &b.first_sentence {
        out.push_str(&format!("  {:<14} “{fs}”\n", "first sentence"));
    }
    out
}

pub fn search_result_line(i: usize, r: &RankedResult) -> String {
    let b = &r.book;
    let year = b
        .publish_year
        .map(|y| format!(" ({y})"))
        .unwrap_or_default();
    let isbn = b
        .any_isbn()
        .map(|i| format!("  isbn:{i}"))
        .unwrap_or_default();
    let sources = r
        .sources
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join("+");
    format!(
        "{i:>3}. {} — {}{year}{isbn}  [{sources}, {:.1}]",
        b.display_title(),
        b.display_authors(),
        r.score
    )
}

/// A highlight's words in quotation marks, or what it is where it marks none: a note pinned to
/// the page, or a mark whose words could not be read.
pub fn highlight_words(h: &bookmole::Highlight) -> String {
    if !h.text.trim().is_empty() {
        return format!("“{}”", h.text);
    }
    match h.mark {
        Some(bookmole::HighlightMark::Note | bookmole::HighlightMark::Text) => "(a note)".into(),
        _ if h.text_unavailable => "(a mark whose words could not be read)".into(),
        _ => "(a mark with no words)".into(),
    }
}

#[cfg(test)]
mod highlight_words_tests {
    use bookmole::{Highlight, HighlightMark, HighlightOrigin};

    fn mark(text: &str, mark: Option<HighlightMark>, unread: bool) -> Highlight {
        Highlight {
            id: 1,
            book_id: 1,
            text: text.into(),
            chapter: None,
            page: None,
            origin_note: None,
            annotation: None,
            ko_datetime: None,
            reading_id: None,
            source: "preview".into(),
            origin: HighlightOrigin::Preview,
            copy_id: None,
            origin_id: None,
            pos_kind: None,
            text_unavailable: unread,
            created_at: 0,
            page_label: None,
            mark,
        }
    }

    #[test]
    fn a_mark_with_no_words_is_named_not_quoted_empty() {
        let shown = |h: Highlight| super::highlight_words(&h);
        assert_eq!(
            shown(mark("the roar", Some(HighlightMark::Highlight), false)),
            "“the roar”"
        );
        assert_eq!(
            shown(mark("", Some(HighlightMark::Note), false)),
            "(a note)"
        );
        assert_eq!(
            shown(mark(" ", Some(HighlightMark::Text), false)),
            "(a note)"
        );
        assert_eq!(
            shown(mark("", Some(HighlightMark::Underline), true)),
            "(a mark whose words could not be read)"
        );
        assert_eq!(shown(mark("", None, false)), "(a mark with no words)");
    }
}

/// Text as it may be printed to a terminal: a control, or a character that turns the text around
/// it, is written as its code point (`\u{1b}`), so it can neither move the cursor nor reorder
/// what is printed after it. A line break and a tab stay. Every print of this program uses it.
pub fn shown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let turns = matches!(u32::from(ch), 0x202A..=0x202E | 0x2066..=0x2069);
        let line_end = ch == '\n' || ch == '\t' || (ch == '\r' && chars.peek() == Some(&'\n'));
        if (ch.is_control() && !line_end) || turns {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(ch)));
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::shown;

    #[test]
    fn controls_and_turns_print_as_their_code_points() {
        assert_eq!(
            shown("Dorothea\u{1b}[2J\0 said \u{202e}olleh\u{2066}x\u{9b}"),
            "Dorothea\\u{1b}[2J\\u{0} said \\u{202e}olleh\\u{2066}x\\u{9b}"
        );
        assert_eq!(shown("a line\n\tand the next"), "a line\n\tand the next");
        assert_eq!(
            shown("a note\r\nwritten on Windows"),
            "a note\r\nwritten on Windows"
        );
        assert_eq!(shown("a\rb\r\r\nc\r"), "a\\u{d}b\\u{d}\r\nc\\u{d}");
        assert_eq!(shown("Middlemarch — ﬁne"), "Middlemarch — ﬁne");
    }
}
