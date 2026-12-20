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

pub fn parse(scope: Scope, text: &str) -> Result<Query, QueryError> {
    let tokens = lex(text)?;
    let mut p = Parser {
        tokens,
        at: 0,
        end: text.len(),
    };
    if p.tokens.is_empty() {
        return Ok(Query::default());
    }
    let root = p.or(scope)?;
    if let Some(t) = p.peek() {
        // `or` stops only at `)` or the end.
        return Err(QueryError::at(QueryErrorKind::UnexpectedClose, t.span));
    }
    Ok(Query { root: Some(root) })
}

/// A query built rather than typed, checked as strictly as text: every field a field of its
/// scope, every value of its field's shape, every word one word, no empty `and` or `or`. What it
/// returns prints as text that reads back as itself.
pub(crate) fn tree(scope: Scope, q: &Query) -> Result<Query, QueryError> {
    Ok(Query {
        root: q.root.as_ref().map(|n| tree_node(scope, n)).transpose()?,
    })
}

fn tree_node(scope: Scope, n: &Node) -> Result<Node, QueryError> {
    let refuse = |kind| Err(QueryError::request(kind));
    Ok(Node::new(match &n.kind {
        NodeKind::And(items) | NodeKind::Or(items) => {
            let mut built = items
                .iter()
                .map(|i| tree_node(scope, i))
                .collect::<Result<Vec<_>, _>>()?;
            match built.len() {
                0 => return refuse(QueryErrorKind::EmptyNode),
                1 => return Ok(built.remove(0)),
                _ if matches!(n.kind, NodeKind::And(_)) => NodeKind::And(built),
                _ => NodeKind::Or(built),
            }
        }
        NodeKind::Not(inner) => NodeKind::Not(Box::new(tree_node(scope, inner)?)),
        NodeKind::Word(w) => {
            let one = matches!(lex(w).as_deref(), Ok([Token { tok: Tok::Word(x), .. }]) if x == w);
            if !one {
                return refuse(QueryErrorKind::NotAWord { word: w.clone() });
            }
            NodeKind::Word(w.clone())
        }
        NodeKind::Phrase(p) => NodeKind::Phrase(p.clone()),
        NodeKind::Term(t) => NodeKind::Term(tree_term(scope, t)?),
    }))
}

fn tree_term(scope: Scope, t: &Term) -> Result<Term, QueryError> {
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
            Value::Query(Box::new(tree(inner, q)?))
        }
        v => {
            let raw = super::print::value_text(v).unwrap_or_default();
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
            let inner = self.unary(scope)?;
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
        match t.tok {
            Tok::LParen => {
                if self.peek().is_some_and(|n| n.tok == Tok::RParen) {
                    let close = self.next().expect("peeked");
                    return err(QueryErrorKind::EmptyGroup, t.span.to(close.span));
                }
                let inner = self.or(scope)?;
                self.close(t.span)?;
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
                let query = if self.peek().is_some_and(|n| n.tok == Tok::RParen) {
                    Query::default()
                } else {
                    Query {
                        root: Some(self.or(inner)?),
                    }
                };
                let close = self.close(t.span)?;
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

    #[test]
    fn an_empty_query_matches_everything() {
        assert_eq!(parse(Scope::Items, "  ").unwrap(), Query::default());
    }
}
