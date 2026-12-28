//! Why a query was refused. The `Display` of each kind is what the CLI prints.

use std::fmt;

use super::ast::{Scope, Span};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    pub kind: QueryErrorKind,
    /// Where in the query text; `None` for a refusal of the request rather than the text.
    pub span: Option<Span>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryErrorKind {
    /// A `(` with no `)`.
    UnclosedParen,
    /// A `)` with no `(`.
    UnexpectedClose,
    /// A `"` with no closing `"`.
    UnclosedQuote,
    /// `()` where a query was expected.
    EmptyGroup,
    /// `OR` with nothing on one side.
    DanglingOr,
    /// `-` with nothing after it to negate.
    DanglingNot,
    /// `field:` with no value after it.
    MissingValue { field: String },
    /// No scope has a field of this name.
    UnknownField { field: String },
    /// The field belongs to other scopes, not this one.
    WrongScope {
        field: String,
        scope: Scope,
        belongs: Vec<Scope>,
    },
    /// The value does not have the shape the field takes; `expected` says what it does take.
    BadValue {
        field: String,
        value: String,
        expected: String,
    },
    /// A range whose end comes before its start.
    InvertedRange { field: String },
    /// More than [`super::MAX_DEPTH`] parentheses, `-` and sub-queries inside one another.
    TooDeep,
    /// More than [`super::MAX_TERMS`] words, phrases and fields, or fewer that together read more
    /// tables than SQLite takes in one statement.
    TooManyTerms,
    /// A word, phrase or value of more than [`super::MAX_VALUE`] bytes, or more than
    /// [`super::MAX_TEXT`] of them together.
    ValueTooLong,
    /// Part of the language that this build reads but cannot answer yet.
    NotYetAvailable { what: String },
    /// The sort does not apply to this scope.
    BadSort { sort: String, scope: Scope },
    /// The cursor is damaged, or belongs to another query or sort.
    BadCursor,
    /// A page size outside `1..=MAX_LIMIT`.
    BadLimit { limit: i64 },
    /// `today` is not a `YYYY-MM-DD` day.
    BadToday { today: String },
    /// A UTC offset beyond ±18 hours.
    BadOffset { minutes: i32 },
    /// A built query's `and` or `or` with nothing in it.
    EmptyNode,
    /// A built query's word that text would not read back as that one word.
    NotAWord { word: String },
}

impl QueryError {
    pub(crate) fn at(kind: QueryErrorKind, span: Span) -> QueryError {
        QueryError {
            kind,
            span: Some(span),
        }
    }

    pub(crate) fn request(kind: QueryErrorKind) -> QueryError {
        QueryError { kind, span: None }
    }

    /// The error without its place: a built query has no text to point into.
    pub(crate) fn unplaced(self) -> QueryError {
        QueryError { span: None, ..self }
    }
}

fn scopes(list: &[Scope]) -> String {
    let words: Vec<&str> = list.iter().map(|s| s.as_str()).collect();
    words.join(" and ")
}

impl fmt::Display for QueryErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use QueryErrorKind as K;
        match self {
            K::UnclosedParen => write!(f, "a `(` is never closed"),
            K::UnexpectedClose => write!(f, "a `)` closes nothing"),
            K::UnclosedQuote => write!(f, "a `\"` is never closed"),
            K::EmptyGroup => write!(f, "`()` holds nothing to look for"),
            K::DanglingOr => write!(f, "`OR` needs something on both sides"),
            K::DanglingNot => write!(f, "`-` needs something after it to leave out"),
            K::MissingValue { field } => write!(f, "`{field}:` needs a value"),
            K::UnknownField { field } => write!(f, "there is no field `{field}`"),
            K::WrongScope {
                field,
                scope,
                belongs,
            } => write!(
                f,
                "`{field}` is not a field of {scope}; it belongs to {}",
                scopes(belongs)
            ),
            K::BadValue {
                field,
                value,
                expected,
            } => write!(
                f,
                "`{field}:{value}` does not work: {field} takes {expected}"
            ),
            K::InvertedRange { field } => {
                write!(f, "the range given for `{field}` ends before it starts")
            }
            K::TooDeep => write!(
                f,
                "a query nests `(` and `-` at most {} deep",
                super::MAX_DEPTH
            ),
            K::TooManyTerms => {
                write!(
                    f,
                    "a query holds at most {} terms, and fewer that follow links or references",
                    super::MAX_TERMS
                )
            }
            K::ValueTooLong => write!(
                f,
                "a word or value holds at most {} bytes, and all of them at most {}",
                super::MAX_VALUE,
                super::MAX_TEXT
            ),
            K::NotYetAvailable { what } => write!(f, "{what} is not available yet"),
            K::BadSort { sort, scope } => write!(f, "{scope} cannot be sorted by {sort}"),
            K::BadCursor => write!(
                f,
                "the cursor does not belong to this query and sort; start again from the first page"
            ),
            K::BadLimit { limit } => write!(
                f,
                "a page holds 1 to {} rows, not {limit}",
                super::MAX_LIMIT
            ),
            K::BadToday { today } => write!(f, "{today:?} is not a YYYY-MM-DD day"),
            K::BadOffset { minutes } => {
                write!(f, "a UTC offset of {minutes} minutes is not a zone")
            }
            K::EmptyNode => write!(f, "an `and` or `or` holds nothing to look for"),
            K::NotAWord { word } => {
                write!(f, "{word:?} is not one word; send it as a phrase")
            }
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.kind.fmt(f)
    }
}

impl std::error::Error for QueryError {}
