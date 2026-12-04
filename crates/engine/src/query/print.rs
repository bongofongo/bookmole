//! A query back to text, in one canonical form: canonical field names, single spaces, the fewest
//! parentheses that keep the grouping, and quotes only where a bare word would read differently.

use std::fmt::Write as _;

use super::ast::{Match, Node, NodeKind, Query, Term, Value};
use super::dates::print_date;

pub fn print(query: &Query) -> String {
    let mut out = String::new();
    if let Some(root) = &query.root {
        node(&mut out, root);
    }
    out
}

impl std::fmt::Display for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&print(self))
    }
}

fn node(out: &mut String, n: &Node) {
    match &n.kind {
        NodeKind::And(items) => {
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                grouped(
                    out,
                    item,
                    matches!(item.kind, NodeKind::And(_) | NodeKind::Or(_)),
                );
            }
        }
        NodeKind::Or(items) => {
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(" OR ");
                }
                grouped(out, item, matches!(item.kind, NodeKind::Or(_)));
            }
        }
        NodeKind::Not(inner) => {
            out.push('-');
            grouped(
                out,
                inner,
                matches!(inner.kind, NodeKind::And(_) | NodeKind::Or(_)),
            );
        }
        NodeKind::Word(w) if is_bare_word(w) => out.push_str(w),
        NodeKind::Word(w) | NodeKind::Phrase(w) => quoted(out, w),
        NodeKind::Term(t) => term(out, t),
    }
}

fn grouped(out: &mut String, n: &Node, parens: bool) {
    if parens {
        out.push('(');
        node(out, n);
        out.push(')');
    } else {
        node(out, n);
    }
}

fn term(out: &mut String, t: &Term) {
    out.push_str(&t.field);
    out.push(':');
    match &t.value {
        Value::Text(s) if is_bare_value(s) => out.push_str(s),
        Value::Text(s) => quoted(out, s),
        Value::Number(m) => matched(out, m, |n| n.to_string()),
        Value::Date(m) => matched(out, m, print_date),
        Value::Query(q) => {
            out.push('(');
            out.push_str(&print(q));
            out.push(')');
        }
    }
}

/// A term's value as text, unquoted: what a client shows or edits, and what reads back as the
/// same value when the term is printed. `None` for a sub-query.
pub fn value_text(v: &Value) -> Option<String> {
    let mut out = String::new();
    match v {
        Value::Text(s) => return Some(s.clone()),
        Value::Number(m) => matched(&mut out, m, |n| n.to_string()),
        Value::Date(m) => matched(&mut out, m, print_date),
        Value::Query(_) => return None,
    }
    Some(out)
}

fn matched<T>(out: &mut String, m: &Match<T>, one: impl Fn(&T) -> String) {
    match m {
        Match::Is(x) => out.push_str(&one(x)),
        Match::Range(a, b) => {
            if let Some(a) = a {
                out.push_str(&one(a));
            }
            out.push_str("..");
            if let Some(b) = b {
                out.push_str(&one(b));
            }
        }
        Match::Compare(cmp, x) => {
            let _ = write!(out, "{}{}", cmp.as_str(), one(x));
        }
    }
}

fn quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
}

fn breaks_a_run(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | '"')
}

/// A free-text word the lexer reads back as that same word.
pub(crate) fn is_bare_word(w: &str) -> bool {
    !w.is_empty()
        && w != "OR"
        && !w.starts_with('-')
        && !w.contains(':')
        && !w.contains(breaks_a_run)
}

/// A field value the lexer reads back as that same value.
pub(crate) fn is_bare_value(v: &str) -> bool {
    !v.is_empty() && !v.contains(breaks_a_run)
}
