//! Splits query text into tokens. A bare run of text ends at whitespace, `(`, `)` or `"`.
//!
//! - `name:` starts a field when `name` is a letter followed by letters, digits, `-` or `_`; the
//!   value follows with no space: a bare run (which may hold `:`, `-` and `..`), a quoted phrase,
//!   or `(` opening a sub-query.
//! - `-` at the start of a run negates what follows it.
//! - `OR`, in capitals and bare, joins alternatives.
//! - Inside quotes, `\"` is a quote and `\\` a backslash; any other `\` is itself.
//! - A bare run that cannot be a word (one holding `:` after something that is not a field name,
//!   or a lone `-`) is read as a phrase, so that it prints back the same way.

use super::ast::Span;
use super::error::{QueryError, QueryErrorKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok {
    LParen,
    RParen,
    Minus,
    Or,
    Word(String),
    Phrase(String),
    /// A field name as written, before the `:`.
    Field(String),
    /// A field's bare value, as written.
    Value(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub tok: Tok,
    pub span: Span,
}

fn ends_run(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | '"')
}

pub(crate) fn is_field_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub(crate) fn lex(text: &str) -> Result<Vec<Token>, QueryError> {
    let mut out: Vec<Token> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    // Set right after a field token: the next token is its value and must touch it.
    let mut value_of: Option<(String, Span)> = None;
    while i < text.len() {
        let c = text[i..].chars().next().expect("in bounds");
        if let Some((field, field_span)) = value_of.take() {
            if ends_run(c) && c != '(' && c != '"' {
                return Err(QueryError::at(
                    QueryErrorKind::MissingValue { field },
                    field_span,
                ));
            }
            if c != '(' && c != '"' {
                let end = run_end(text, i);
                out.push(Token {
                    tok: Tok::Value(text[i..end].to_string()),
                    span: Span::new(i, end),
                });
                i = end;
                continue;
            }
        }
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        match c {
            '(' => {
                out.push(Token {
                    tok: Tok::LParen,
                    span: Span::new(i, i + 1),
                });
                i += 1;
            }
            ')' => {
                out.push(Token {
                    tok: Tok::RParen,
                    span: Span::new(i, i + 1),
                });
                i += 1;
            }
            '"' => {
                let (phrase, end) = phrase(text, i)?;
                out.push(Token {
                    tok: Tok::Phrase(phrase),
                    span: Span::new(i, end),
                });
                i = end;
            }
            '-' => {
                let next = text[i + 1..].chars().next();
                if next.is_some_and(|n| !n.is_whitespace() && n != ')') {
                    out.push(Token {
                        tok: Tok::Minus,
                        span: Span::new(i, i + 1),
                    });
                } else {
                    out.push(Token {
                        tok: Tok::Phrase("-".into()),
                        span: Span::new(i, i + 1),
                    });
                }
                i += 1;
            }
            _ => {
                let end = run_end(text, i);
                let run = &text[i..end];
                let span = Span::new(i, end);
                if run == "OR" {
                    out.push(Token { tok: Tok::Or, span });
                } else if let Some((name, rest)) = run.split_once(':')
                    && is_field_name(name)
                {
                    let name_end = i + name.len();
                    let field_span = Span::new(i, name_end + 1);
                    out.push(Token {
                        tok: Tok::Field(name.to_string()),
                        span: field_span,
                    });
                    if rest.is_empty() {
                        // The value is a phrase or sub-query, or missing.
                        if bytes.get(end).is_none_or(|b| *b != b'(' && *b != b'"') {
                            return Err(QueryError::at(
                                QueryErrorKind::MissingValue {
                                    field: name.to_string(),
                                },
                                field_span,
                            ));
                        }
                        value_of = Some((name.to_string(), field_span));
                    } else {
                        out.push(Token {
                            tok: Tok::Value(rest.to_string()),
                            span: Span::new(name_end + 1, end),
                        });
                    }
                } else if run.contains(':') {
                    out.push(Token {
                        tok: Tok::Phrase(run.to_string()),
                        span,
                    });
                } else {
                    out.push(Token {
                        tok: Tok::Word(run.to_string()),
                        span,
                    });
                }
                i = end;
            }
        }
    }
    if let Some((field, field_span)) = value_of {
        return Err(QueryError::at(
            QueryErrorKind::MissingValue { field },
            field_span,
        ));
    }
    Ok(out)
}

fn run_end(text: &str, start: usize) -> usize {
    text[start..]
        .char_indices()
        .find(|(_, c)| ends_run(*c))
        .map_or(text.len(), |(at, _)| start + at)
}

/// The phrase opening at `start` (a `"`), unescaped, and the byte after its closing quote.
fn phrase(text: &str, start: usize) -> Result<(String, usize), QueryError> {
    let mut out = String::new();
    let mut chars = text[start + 1..].char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Ok((out, start + 1 + at + 1)),
            '\\' => match text[start + 1 + at + 1..].chars().next() {
                Some(e @ ('"' | '\\')) => {
                    out.push(e);
                    chars.next();
                }
                _ => out.push('\\'),
            },
            c => out.push(c),
        }
    }
    Err(QueryError::at(
        QueryErrorKind::UnclosedQuote,
        Span::new(start, text.len()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(text: &str) -> Vec<Tok> {
        lex(text).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn a_field_takes_the_run_after_its_colon() {
        assert_eq!(
            toks("-kind:poem year:1850..1880 doi:10.1000/x:y"),
            vec![
                Tok::Minus,
                Tok::Field("kind".into()),
                Tok::Value("poem".into()),
                Tok::Field("year".into()),
                Tok::Value("1850..1880".into()),
                Tok::Field("doi".into()),
                Tok::Value("10.1000/x:y".into()),
            ]
        );
    }

    #[test]
    fn a_value_may_be_quoted_or_a_sub_query() {
        assert_eq!(
            toks(r#"title:"the mill" item:(x)"#),
            vec![
                Tok::Field("title".into()),
                Tok::Phrase("the mill".into()),
                Tok::Field("item".into()),
                Tok::LParen,
                Tok::Word("x".into()),
                Tok::RParen,
            ]
        );
        let err = lex("title: middlemarch").unwrap_err();
        assert_eq!(
            err.kind,
            QueryErrorKind::MissingValue {
                field: "title".into()
            }
        );
        assert_eq!(err.span, Some(Span::new(0, 6)));
    }

    #[test]
    fn quotes_escape_only_quotes_and_backslashes() {
        assert_eq!(
            toks(r#""a \"b\" \\ \n""#),
            vec![Tok::Phrase(r#"a "b" \ \n"#.into())]
        );
        assert_eq!(
            lex(r#"x "open"#).unwrap_err().kind,
            QueryErrorKind::UnclosedQuote
        );
    }

    #[test]
    fn what_cannot_be_a_word_is_a_phrase() {
        assert_eq!(
            toks("10:30 - well-known OR or"),
            vec![
                Tok::Phrase("10:30".into()),
                Tok::Phrase("-".into()),
                Tok::Word("well-known".into()),
                Tok::Or,
                Tok::Word("or".into()),
            ]
        );
    }

    #[test]
    fn spans_are_bytes_of_the_text() {
        let t = lex("é title:x").unwrap();
        assert_eq!(t[0].span, Span::new(0, 2));
        assert_eq!(t[1].span, Span::new(3, 9));
        assert_eq!(t[2].span, Span::new(9, 10));
    }
}
