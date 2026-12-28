//! Tokens to a [`Query`], checking each field against the scope it is written in and each value
//! against its field.
//!
//! ```text
//! query   = or
//! or      = and { "OR" and }
//! and     = unary { unary }
//! unary   = "-" unary | atom
//! atom    = "(" or ")" | field ":" value | word | phrase
//! value   = "(" [or] ")" | range | compare | word | phrase
//! ```

use super::ast::{Cmp, Match, Node, NodeKind, Query, Scope, Span, Term, Value};
use super::dates::parse_date;
use super::error::{QueryError, QueryErrorKind};
use super::fields::{self, FieldDef, Shape, Unresolved};
use super::lexer::{Tok, Token, lex};
use crate::identifiers::{normalise_arxiv, normalise_doi};

/// How deep a query may nest: every `(`, `-` and sub-query is one level. The parser, the printer
/// and the compiler all recurse once a level, and so does SQLite, which refuses an expression more
/// than 1,000 deep and counts one inside sub-queries as the sum of the depths of all around it:
/// `part-of:(` alone reaches that at 14 levels, and with every term of [`MAX_TERMS`] at 8.
pub const MAX_DEPTH: usize = 6;

/// How long a word, phrase or value may be, in bytes. SQLite refuses a `LIKE` pattern of more than
/// 50,000, and escaping can double one.
pub const MAX_VALUE: usize = 4_096;

/// How long the words, phrases and values of a query may be together, in bytes. fts5 takes some
/// 800 bytes of memory for each.
pub const MAX_TEXT: usize = 4 * MAX_VALUE;

/// How many terms a query may hold: every word, phrase and field, sub-queries' included.
pub const MAX_TERMS: usize = 256;

pub fn parse(scope: Scope, text: &str) -> Result<Query, QueryError> {
    let tokens = lex(text)?;
    let mut bytes = 0;
    let mut over = None;
    for t in &tokens {
        if let Tok::Word(s) | Tok::Phrase(s) | Tok::Value(s) = &t.tok {
            bytes += s.len();
            if s.len() > MAX_VALUE {
                return err(QueryErrorKind::ValueTooLong, t.span);
            }
            if bytes > MAX_TEXT {
                over.get_or_insert(t.span);
            }
        }
    }
    let mut p = Parser {
        tokens,
        at: 0,
        end: text.len(),
        depth: 0,
        terms: 0,
    };
    if p.tokens.is_empty() {
        return Ok(Query::default());
    }
    let root = p.or(scope)?;
    if let Some(t) = p.peek() {
        // `or` stops only at `)` or the end.
        return Err(QueryError::at(QueryErrorKind::UnexpectedClose, t.span));
    }
    if let Some(span) = over {
        return err(QueryErrorKind::ValueTooLong, span);
    }
    Ok(Query { root: Some(root) })
}

/// A query built rather than typed, checked as strictly as text: every field a field of its
/// scope, every value of its field's shape, every word one word, no empty `and` or `or`. What it
/// returns prints as text that reads back as itself.
pub(crate) fn tree(scope: Scope, q: &Query) -> Result<Query, QueryError> {
    let q = tree_at(scope, q, &mut Walk::default())?;
    if q.root
        .as_ref()
        .is_some_and(|n| written_depth(n) > MAX_DEPTH)
    {
        return Err(QueryError::request(QueryErrorKind::TooDeep));
    }
    Ok(q)
}

/// The most nodes on one path of a query [`parse`] accepts: a sub-query is up to three (its
/// term, an `or`, an `and` in that), and the top an `or`, an `and` and the last term.
const MAX_PATH: usize = 3 * MAX_DEPTH + 3;

/// Where [`tree`] is in a built query.
#[derive(Default)]
struct Walk {
    /// Nodes above this one, bounding the walk's own recursion.
    path: usize,
    terms: usize,
    bytes: usize,
}

impl Walk {
    fn read(&mut self, value: &str) -> Result<(), QueryError> {
        self.bytes += value.len();
        if value.len() > MAX_VALUE || self.bytes > MAX_TEXT {
            return Err(QueryError::request(QueryErrorKind::ValueTooLong));
        }
        Ok(())
    }
}

/// How deep the text of `n` nests: a level for each `-` and each `(` the printer writes.
fn written_depth(n: &Node) -> usize {
    let grouped = |inner: &Node, parens: bool| written_depth(inner) + usize::from(parens);
    match &n.kind {
        NodeKind::And(items) => items
            .iter()
            .map(|i| grouped(i, matches!(i.kind, NodeKind::And(_) | NodeKind::Or(_))))
            .max()
            .unwrap_or(0),
        NodeKind::Or(items) => items
            .iter()
            .map(|i| grouped(i, matches!(i.kind, NodeKind::Or(_))))
            .max()
            .unwrap_or(0),
        NodeKind::Not(inner) => {
            1 + grouped(
                inner,
                matches!(inner.kind, NodeKind::And(_) | NodeKind::Or(_)),
            )
        }
        NodeKind::Term(Term {
            value: Value::Query(q),
            ..
        }) => 1 + q.root.as_ref().map_or(0, written_depth),
        NodeKind::Word(_) | NodeKind::Phrase(_) | NodeKind::Term(_) => 0,
    }
}

fn tree_at(scope: Scope, q: &Query, walk: &mut Walk) -> Result<Query, QueryError> {
    let Some(root) = &q.root else {
        return Ok(Query::default());
    };
    Ok(Query {
        root: Some(tree_node(scope, root, walk)?),
    })
}

fn tree_node(scope: Scope, n: &Node, walk: &mut Walk) -> Result<Node, QueryError> {
    let refuse = |kind| Err(QueryError::request(kind));
    walk.path += 1;
    if walk.path > MAX_PATH {
        return refuse(QueryErrorKind::TooDeep);
    }
    if matches!(
        n.kind,
        NodeKind::Word(_) | NodeKind::Phrase(_) | NodeKind::Term(_)
    ) {
        walk.terms += 1;
        if walk.terms > MAX_TERMS {
            return refuse(QueryErrorKind::TooManyTerms);
        }
    }
    let built = tree_kind(scope, n, walk);
    walk.path -= 1;
    built
}

fn tree_kind(scope: Scope, n: &Node, walk: &mut Walk) -> Result<Node, QueryError> {
    let refuse = |kind| Err(QueryError::request(kind));
    Ok(Node::new(match &n.kind {
        NodeKind::And(items) | NodeKind::Or(items) => {
            let mut built = items
                .iter()
                .map(|i| tree_node(scope, i, walk))
                .collect::<Result<Vec<_>, _>>()?;
            match built.len() {
                0 => return refuse(QueryErrorKind::EmptyNode),
                1 => return Ok(built.remove(0)),
                _ if matches!(n.kind, NodeKind::And(_)) => NodeKind::And(built),
                _ => NodeKind::Or(built),
            }
        }
        NodeKind::Not(inner) => NodeKind::Not(Box::new(tree_node(scope, inner, walk)?)),
        NodeKind::Word(w) => {
            walk.read(w)?;
            let one = matches!(lex(w).as_deref(), Ok([Token { tok: Tok::Word(x), .. }]) if x == w);
            if !one {
                return refuse(QueryErrorKind::NotAWord { word: w.clone() });
            }
            NodeKind::Word(w.clone())
        }
        NodeKind::Phrase(p) => {
            walk.read(p)?;
            NodeKind::Phrase(p.clone())
        }
        NodeKind::Term(t) => NodeKind::Term(tree_term(scope, t, walk)?),
    }))
}

fn tree_term(scope: Scope, t: &Term, walk: &mut Walk) -> Result<Term, QueryError> {
    let none = Span::default();
    let def = match fields::resolve(scope, &t.field) {
        Ok(def) => def,
        Err(Unresolved::Unknown) => {
            return Err(QueryError::request(QueryErrorKind::UnknownField {
                field: t.field.clone(),
            }));
        }
        Err(Unresolved::ElsewhereIn(belongs)) => {
            return Err(QueryError::request(QueryErrorKind::WrongScope {
                field: t.field.to_ascii_lowercase(),
                scope,
                belongs,
            }));
        }
    };
    let value = match &t.value {
        Value::Query(q) => {
            let (Shape::Sub(inner) | Shape::SubOrText(inner)) = def.shape else {
                return Err(QueryError::request(bad(def, "(…)")));
            };
            Value::Query(Box::new(tree_at(inner, q, walk)?))
        }
        v => {
            let raw = super::print::value_text(v).unwrap_or_default();
            walk.read(&raw)?;
            text_value(def, &raw, none).map_err(|e| QueryError::request(e.kind))?
        }
    };
    Ok(Term {
        field: def.name.to_string(),
        value,
        field_span: none,
        value_span: none,
    })
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    end: usize,
    /// The `(`, `-` and sub-queries open here.
    depth: usize,
    terms: usize,
}

fn err<T>(kind: QueryErrorKind, span: Span) -> Result<T, QueryError> {
    Err(QueryError::at(kind, span))
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.at).cloned();
        self.at += 1;
        t
    }

    /// One level further in, by what `span` holds. An error ends the parse, so only a caller that
    /// goes on comes back out.
    fn deeper(&mut self, span: Span) -> Result<(), QueryError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return err(QueryErrorKind::TooDeep, span);
        }
        Ok(())
    }

    fn count_term(&mut self, span: Span) -> Result<(), QueryError> {
        self.terms += 1;
        if self.terms > MAX_TERMS {
            return err(QueryErrorKind::TooManyTerms, span);
        }
        Ok(())
    }

    fn end_span(&self) -> Span {
        Span::new(self.end, self.end)
    }

    fn starts_unary(t: &Token) -> bool {
        !matches!(t.tok, Tok::Or | Tok::RParen)
    }

    fn or(&mut self, scope: Scope) -> Result<Node, QueryError> {
        let mut items = vec![self.and(scope)?];
        while let Some(t) = self.peek() {
            if t.tok != Tok::Or {
                break;
            }
            let or_span = t.span;
            self.next();
            if !self.peek().is_some_and(Self::starts_unary) {
                return err(QueryErrorKind::DanglingOr, or_span);
            }
            items.push(self.and(scope)?);
        }
        Ok(join(items, NodeKind::Or))
    }

    fn and(&mut self, scope: Scope) -> Result<Node, QueryError> {
        let mut items = Vec::new();
        while let Some(t) = self.peek() {
            if !Self::starts_unary(t) {
                break;
            }
            items.push(self.unary(scope)?);
        }
        if items.is_empty() {
            return match self.peek() {
                Some(t) if t.tok == Tok::Or => err(QueryErrorKind::DanglingOr, t.span),
                Some(t) => err(QueryErrorKind::UnexpectedClose, t.span),
                None => err(QueryErrorKind::EmptyGroup, self.end_span()),
            };
        }
        Ok(join(items, NodeKind::And))
    }

    fn unary(&mut self, scope: Scope) -> Result<Node, QueryError> {
        let t = self.peek().expect("checked by the caller").clone();
        if t.tok == Tok::Minus {
            self.next();
            if !self.peek().is_some_and(Self::starts_unary) {
                return err(QueryErrorKind::DanglingNot, t.span);
            }
            self.deeper(t.span)?;
            let inner = self.unary(scope)?;
            self.depth -= 1;
            let span = t.span.to(inner.span);
            return Ok(Node {
                kind: NodeKind::Not(Box::new(inner)),
                span,
            });
        }
        self.atom(scope)
    }

    fn atom(&mut self, scope: Scope) -> Result<Node, QueryError> {
        let t = self.next().expect("checked by the caller");
        if t.tok != Tok::LParen {
            self.count_term(t.span)?;
        }
        match t.tok {
            Tok::LParen => {
                if self.peek().is_some_and(|n| n.tok == Tok::RParen) {
                    let close = self.next().expect("peeked");
                    return err(QueryErrorKind::EmptyGroup, t.span.to(close.span));
                }
                self.deeper(t.span)?;
                let inner = self.or(scope)?;
                self.close(t.span)?;
                self.depth -= 1;
                Ok(inner)
            }
            Tok::Word(w) => Ok(Node {
                kind: NodeKind::Word(w),
                span: t.span,
            }),
            Tok::Phrase(p) => Ok(Node {
                kind: NodeKind::Phrase(p),
                span: t.span,
            }),
            Tok::Field(name) => self.term(scope, &name, t.span),
            Tok::Value(_) | Tok::Minus | Tok::Or | Tok::RParen => {
                unreachable!("the lexer and `unary` never leave these at an atom")
            }
        }
    }

    fn close(&mut self, open: Span) -> Result<Span, QueryError> {
        match self.next() {
            Some(Token {
                tok: Tok::RParen,
                span,
            }) => Ok(span),
            _ => err(QueryErrorKind::UnclosedParen, open),
        }
    }

    fn term(&mut self, scope: Scope, name: &str, field_span: Span) -> Result<Node, QueryError> {
        let def = match fields::resolve(scope, name) {
            Ok(def) => def,
            Err(Unresolved::Unknown) => {
                return err(
                    QueryErrorKind::UnknownField {
                        field: name.to_string(),
                    },
                    Span::new(field_span.start, field_span.end - 1),
                );
            }
            Err(Unresolved::ElsewhereIn(belongs)) => {
                return err(
                    QueryErrorKind::WrongScope {
                        field: name.to_ascii_lowercase(),
                        scope,
                        belongs,
                    },
                    Span::new(field_span.start, field_span.end - 1),
                );
            }
        };
        let t = self
            .next()
            .expect("the lexer puts a value after every field");
        let (value, value_span) = match t.tok {
            Tok::LParen => {
                let (Shape::Sub(inner) | Shape::SubOrText(inner)) = def.shape else {
                    return err(bad(def, "(…)"), t.span);
                };
                self.deeper(field_span.to(t.span))?;
                let query = if self.peek().is_some_and(|n| n.tok == Tok::RParen) {
                    Query::default()
                } else {
                    Query {
                        root: Some(self.or(inner)?),
                    }
                };
                let close = self.close(t.span)?;
                self.depth -= 1;
                (Value::Query(Box::new(query)), t.span.to(close))
            }
            Tok::Value(raw) | Tok::Phrase(raw) => (text_value(def, &raw, t.span)?, t.span),
            _ => unreachable!("the lexer puts a value after every field"),
        };
        Ok(Node {
            kind: NodeKind::Term(Term {
                field: def.name.to_string(),
                value,
                field_span,
                value_span,
            }),
            span: field_span.to(value_span),
        })
    }
}

fn join(mut items: Vec<Node>, make: fn(Vec<Node>) -> NodeKind) -> Node {
    if items.len() == 1 {
        return items.remove(0);
    }
    let span = items[0].span.to(items[items.len() - 1].span);
    Node {
        kind: make(items),
        span,
    }
}

/// What a field takes, for the error that names it.
pub(crate) fn expected(shape: Shape) -> String {
    match shape {
        Shape::Text => "a word or a quoted phrase".into(),
        Shape::Word(words) => format!("one of {}", words.join(", ")),
        Shape::FreeWord | Shape::Origin => "one word".into(),
        Shape::Isbn => "an ISBN".into(),
        Shape::Doi => "a DOI like 10.1000/182".into(),
        Shape::Arxiv => "an arXiv id like 2401.00001".into(),
        Shape::Zotero => "a Zotero item like users/42/items/ABCD2345".into(),
        Shape::Number => {
            "a whole number, a range like 1850..1880, or a comparison like >1850".into()
        }
        Shape::Date => "a date like 2024, 2024-03 or 2024-03-05, today, yesterday, \
                        a span like 7d, 2w, 3m or 1y, or a range of these"
            .into(),
        Shape::Sub(scope) => format!("{} query in parentheses", a_scope(scope)),
        Shape::SubOrText(scope) => format!("{} query in parentheses, or a name", a_scope(scope)),
        Shape::Ref => "a reference".into(),
    }
}

fn a_scope(scope: Scope) -> &'static str {
    match scope {
        Scope::Items => "an items",
        Scope::Passages => "a passages",
        Scope::Notes => "a notes",
    }
}

fn bad(def: &FieldDef, value: &str) -> QueryErrorKind {
    QueryErrorKind::BadValue {
        field: def.name.to_string(),
        value: value.to_string(),
        expected: expected(def.shape),
    }
}

fn text_value(def: &FieldDef, raw: &str, span: Span) -> Result<Value, QueryError> {
    let refuse = || err(bad(def, raw), span);
    // SQLite reads a `LIKE` pattern only up to one.
    if raw.contains('\0') {
        return refuse();
    }
    let word = || {
        let w = raw.trim().to_lowercase();
        (!w.is_empty() && !w.contains(char::is_whitespace)).then_some(w)
    };
    Ok(match def.shape {
        Shape::Text | Shape::SubOrText(_) | Shape::Ref => {
            if raw.trim().is_empty() {
                return refuse();
            }
            Value::Text(raw.to_string())
        }
        Shape::Word(words) => match word() {
            Some(w) if words.contains(&w.as_str()) => Value::Text(w),
            _ => return refuse(),
        },
        Shape::FreeWord => match word() {
            Some(w) => Value::Text(w),
            None => return refuse(),
        },
        Shape::Origin => match word() {
            Some(w) => Value::Text(w.replace('_', "-")),
            None => return refuse(),
        },
        Shape::Isbn => match crate::book::normalize_isbn(raw) {
            Some(isbn) => Value::Text(isbn),
            None => return refuse(),
        },
        Shape::Doi => match normalise_doi(raw) {
            Some(doi) => Value::Text(doi),
            None => return refuse(),
        },
        Shape::Arxiv => match normalise_arxiv(raw) {
            Some(id) => Value::Text(id),
            None => return refuse(),
        },
        Shape::Zotero => match crate::identifiers::normalise_zotero(raw) {
            Some(item) => Value::Text(item),
            None => return refuse(),
        },
        Shape::Number => match matched(raw, |s| s.parse::<i64>().ok()) {
            Some(m) => Value::Number(m),
            None => return refuse(),
        },
        Shape::Date => match matched(raw, parse_date) {
            Some(m) => Value::Date(m),
            None => return refuse(),
        },
        Shape::Sub(_) => return refuse(),
    })
}

/// `x`, `a..b` (either end may be absent), or `>x`, `>=x`, `<x`, `<=x`.
fn matched<T>(raw: &str, one: impl Fn(&str) -> Option<T>) -> Option<Match<T>> {
    let s = raw.trim();
    for (prefix, cmp) in [
        (">=", Cmp::Ge),
        ("<=", Cmp::Le),
        (">", Cmp::Gt),
        ("<", Cmp::Lt),
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return Some(Match::Compare(cmp, one(rest)?));
        }
    }
    if let Some((a, b)) = s.split_once("..") {
        let end = |p: &str| -> Option<Option<T>> {
            if p.is_empty() {
                Some(None)
            } else {
                one(p).map(Some)
            }
        };
        return Some(Match::Range(end(a)?, end(b)?));
    }
    one(s).map(Match::Is)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_of(scope: Scope, text: &str) -> QueryErrorKind {
        parse(scope, text).unwrap_err().kind
    }

    #[test]
    fn and_binds_tighter_than_or() {
        let q = parse(Scope::Notes, "a b OR c").unwrap();
        let NodeKind::Or(items) = &q.root.unwrap().kind else {
            panic!("or at the top")
        };
        assert!(matches!(items[0].kind, NodeKind::And(_)));
        assert!(matches!(items[1].kind, NodeKind::Word(_)));
    }

    #[test]
    fn an_unknown_field_is_named_with_its_place() {
        let e = parse(Scope::Items, "middlemarch colr:red").unwrap_err();
        assert_eq!(
            e.kind,
            QueryErrorKind::UnknownField {
                field: "colr".into()
            }
        );
        assert_eq!(e.span, Some(Span::new(12, 16)));
        assert_eq!(e.to_string(), "there is no field `colr`");
    }

    #[test]
    fn a_field_of_another_scope_says_where_it_belongs() {
        let e = kind_of(Scope::Items, "colour:yellow");
        assert_eq!(
            e,
            QueryErrorKind::WrongScope {
                field: "colour".into(),
                scope: Scope::Items,
                belongs: vec![Scope::Passages]
            }
        );
        assert!(parse(Scope::Items, "passage:(colour:yellow)").is_ok());
    }

    #[test]
    fn a_value_of_the_wrong_shape_is_refused() {
        for (scope, text) in [
            (Scope::Items, "year:eighteen"),
            (Scope::Items, "year:1850..x"),
            (Scope::Items, "state:abandoned"),
            (Scope::Items, "isbn:12345"),
            (Scope::Items, "doi:not-a-doi"),
            (Scope::Items, "passage:yellow"),
            (Scope::Items, "title:(x)"),
            (Scope::Passages, "marked:2024-13"),
            (Scope::Notes, r#"kind:"two words""#),
        ] {
            assert!(
                matches!(kind_of(scope, text), QueryErrorKind::BadValue { .. }),
                "{text}"
            );
        }
    }

    #[test]
    fn syntax_errors_say_what_is_wrong() {
        for (text, kind) in [
            ("(a b", QueryErrorKind::UnclosedParen),
            ("a b)", QueryErrorKind::UnexpectedClose),
            ("()", QueryErrorKind::EmptyGroup),
            ("a OR", QueryErrorKind::DanglingOr),
            ("OR a", QueryErrorKind::DanglingOr),
            ("a OR OR b", QueryErrorKind::DanglingOr),
            ("a -)", QueryErrorKind::UnexpectedClose),
            ("item:(a", QueryErrorKind::UnclosedParen),
        ] {
            assert_eq!(kind_of(Scope::Passages, text), kind, "{text}");
        }
        assert_eq!(
            kind_of(Scope::Passages, "a -OR b"),
            QueryErrorKind::DanglingNot
        );
    }

    #[test]
    fn aliases_and_case_give_the_canonical_name() {
        let q = parse(Scope::Passages, "COLOR:Yellow Book:()").unwrap();
        let NodeKind::And(items) = q.root.unwrap().kind else {
            panic!()
        };
        let NodeKind::Term(t) = &items[0].kind else {
            panic!()
        };
        assert_eq!(t.field, "colour");
        assert_eq!(t.value, Value::Text("yellow".into()));
        let NodeKind::Term(t) = &items[1].kind else {
            panic!()
        };
        assert_eq!(t.field, "item");
        assert_eq!(t.value, Value::Query(Box::default()));
    }

    /// Text that nests far past any stack is refused where it passes the limit, whatever nests.
    #[test]
    fn text_nested_too_deep_is_refused_where_it_is() {
        let many = 200_000;
        for (scope, open, at) in [
            (Scope::Items, "(", Span::new(6, 7)),
            (Scope::Items, "-", Span::new(6, 7)),
            (Scope::Items, "-(", Span::new(6, 7)),
            (Scope::Items, "a (b OR ", Span::new(50, 51)),
            (Scope::Notes, "links-to:(", Span::new(60, 70)),
            (Scope::Passages, "item:(passage:(", Span::new(45, 51)),
        ] {
            let e = parse(scope, &open.repeat(many)).unwrap_err();
            assert_eq!(e.kind, QueryErrorKind::TooDeep, "{open}");
            assert_eq!(e.span, Some(at), "{open}");
        }
    }

    #[test]
    fn as_many_levels_and_terms_as_the_limits_say_are_read() {
        let nested =
            |open: &str, close: &str, n: usize| format!("{}a{}", open.repeat(n), close.repeat(n));
        for (scope, open, close) in [
            (Scope::Items, "(", ")"),
            (Scope::Items, "-", ""),
            (Scope::Notes, "links-to:(", ")"),
            (Scope::Items, "(b OR c ", ")"),
            (Scope::Notes, "links-to:(b OR c ", ")"),
        ] {
            let deepest = parse(scope, &nested(open, close, MAX_DEPTH)).unwrap();
            // What the text can say a tree can, and no more.
            assert_eq!(tree(scope, &deepest), Ok(deepest.without_spans()), "{open}");
            assert_eq!(
                parse(scope, &nested(open, close, MAX_DEPTH + 1))
                    .unwrap_err()
                    .kind,
                QueryErrorKind::TooDeep,
                "{open}"
            );
            if open != "(" {
                let deeper = Query {
                    root: Some(match scope {
                        Scope::Notes => {
                            let mut one = parse(scope, "links-to:(b)").unwrap().root.unwrap();
                            if let NodeKind::Term(t) = &mut one.kind {
                                t.value = Value::Query(Box::new(deepest));
                            }
                            one
                        }
                        _ => Node::new(NodeKind::Not(Box::new(deepest.root.unwrap()))),
                    }),
                };
                assert_eq!(
                    tree(scope, &deeper),
                    Err(QueryError::request(QueryErrorKind::TooDeep)),
                    "{open}"
                );
            }
        }
        // Levels side by side are not levels inside one another.
        let beside = nested("(", ")", MAX_DEPTH);
        assert!(parse(Scope::Items, &format!("{beside} {beside} -(a)")).is_ok());

        for joiner in [" ", " OR "] {
            let words = |n: usize| vec!["title:a"; n].join(joiner);
            let most = parse(Scope::Items, &words(MAX_TERMS)).unwrap();
            assert_eq!(tree(Scope::Items, &most), Ok(most.without_spans()));
            let text = words(MAX_TERMS + 1);
            let e = parse(Scope::Items, &text).unwrap_err();
            assert_eq!(e.kind, QueryErrorKind::TooManyTerms);
            let last = text.len() - "title:a".len();
            assert_eq!(e.span, Some(Span::new(last, last + "title:".len())));
            let Some(Node {
                kind: NodeKind::And(mut items) | NodeKind::Or(mut items),
                ..
            }) = most.root
            else {
                panic!("one list of terms")
            };
            items.push(Node::new(NodeKind::Word("a".into())));
            let more = Query {
                root: Some(Node::new(NodeKind::And(items))),
            };
            assert_eq!(
                tree(Scope::Items, &more),
                Err(QueryError::request(QueryErrorKind::TooManyTerms))
            );
        }
        // A sub-query's terms count too.
        let inside = ["a"; MAX_TERMS].join(" ");
        assert_eq!(
            kind_of(Scope::Notes, &format!("links-to:({inside})")),
            QueryErrorKind::TooManyTerms
        );
    }

    /// A tree nested by nodes that print as nothing is refused before it is walked.
    #[test]
    fn a_tree_nested_too_deep_is_refused_whatever_nests_it() {
        for wrap in [
            (|n| NodeKind::Not(Box::new(n))) as fn(Node) -> NodeKind,
            |n| NodeKind::And(vec![n]),
            |n| NodeKind::Or(vec![n]),
        ] {
            let mut n = Node::new(NodeKind::Word("a".into()));
            for _ in 0..2_000 {
                n = Node::new(wrap(n));
            }
            assert_eq!(
                tree(Scope::Items, &Query { root: Some(n) }),
                Err(QueryError::request(QueryErrorKind::TooDeep))
            );
        }
    }

    #[test]
    fn a_value_too_long_is_refused_in_text_and_in_a_tree() {
        let long = "a".repeat(MAX_VALUE + 1);
        for (text, at) in [
            (long.clone(), 0),
            (format!("b \"{long}\""), 2),
            (format!("title:{long}"), 6),
        ] {
            let e = parse(Scope::Items, &text).unwrap_err();
            assert_eq!(e.kind, QueryErrorKind::ValueTooLong);
            assert_eq!(e.span, Some(Span::new(at, text.len())));
        }
        let term = |value: &str| {
            let mut root = parse(Scope::Items, "title:a").unwrap().root.unwrap();
            if let NodeKind::Term(t) = &mut root.kind {
                t.value = Value::Text(value.into());
            }
            root.kind
        };
        for (kind, ok) in [
            (NodeKind::Word(long.clone()), false),
            (NodeKind::Phrase(long.clone()), false),
            (term(&long), false),
            (NodeKind::Word(long[1..].into()), true),
            (term(&long[1..]), true),
        ] {
            let q = Query {
                root: Some(Node::new(kind)),
            };
            assert_eq!(tree(Scope::Items, &q).is_ok(), ok);
        }
    }

    #[test]
    fn values_too_long_together_are_refused_in_text_and_in_a_tree() {
        let one = "a".repeat(MAX_VALUE);
        let most = [one.as_str(); MAX_TEXT / MAX_VALUE].join(" ");
        let over = format!("{most} title:b");
        let q = parse(Scope::Items, &most).unwrap();
        assert!(tree(Scope::Items, &q).is_ok());
        let e = parse(Scope::Items, &over).unwrap_err();
        assert_eq!(e.kind, QueryErrorKind::ValueTooLong);
        assert_eq!(e.span, Some(Span::new(over.len() - 1, over.len())));
        let NodeKind::And(mut items) = q.root.unwrap().kind else {
            panic!("a list of words");
        };
        items.push(parse(Scope::Items, "title:b").unwrap().root.unwrap());
        let q = Query {
            root: Some(Node::new(NodeKind::And(items))),
        };
        let e = tree(Scope::Items, &q).unwrap_err();
        assert_eq!(e.kind, QueryErrorKind::ValueTooLong);
    }

    #[test]
    fn an_empty_query_matches_everything() {
        assert_eq!(parse(Scope::Items, "  ").unwrap(), Query::default());
    }
}
