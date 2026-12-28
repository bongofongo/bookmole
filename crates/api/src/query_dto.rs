//! The query language on the wire: `Query` runs one page, `ParseQuery` checks text and returns its
//! tree. Mirrors `bookmole::query`; the grammar is in `docs/query.md`.

use bookmole::query::{
    Node, NodeKind, ParsedQuery, PassageRow, Query, QueryError, QueryErrorKind, QueryInput,
    QueryPage, QueryRequest, QueryRows, QuerySort, Scope, Term, Value, value_text,
};
use serde::{Deserialize, Serialize};

use crate::dto::{BookDto, BookFaceDto, NoteRowDto};

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryScopeDto {
    Items,
    Passages,
    Notes,
}

impl From<QueryScopeDto> for Scope {
    fn from(s: QueryScopeDto) -> Self {
        match s {
            QueryScopeDto::Items => Scope::Items,
            QueryScopeDto::Passages => Scope::Passages,
            QueryScopeDto::Notes => Scope::Notes,
        }
    }
}

impl From<Scope> for QueryScopeDto {
    fn from(s: Scope) -> Self {
        match s {
            Scope::Items => QueryScopeDto::Items,
            Scope::Passages => QueryScopeDto::Passages,
            Scope::Notes => QueryScopeDto::Notes,
        }
    }
}

/// How a page is ordered. Items take `changed`, `title`, `progress`, `author`, `year`;
/// passages `marked`, `item`, `page`; notes `changed`, `created`, `title`; every scope takes
/// `relevance`, which without free text is the scope's default (the first named).
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuerySortDto {
    Relevance,
    Changed,
    Title,
    Progress,
    Author,
    Year,
    Marked,
    Item,
    Page,
    Created,
}

impl From<QuerySortDto> for QuerySort {
    fn from(s: QuerySortDto) -> Self {
        match s {
            QuerySortDto::Relevance => QuerySort::Relevance,
            QuerySortDto::Changed => QuerySort::Changed,
            QuerySortDto::Title => QuerySort::Title,
            QuerySortDto::Progress => QuerySort::Progress,
            QuerySortDto::Author => QuerySort::Author,
            QuerySortDto::Year => QuerySort::Year,
            QuerySortDto::Marked => QuerySort::Marked,
            QuerySortDto::Item => QuerySort::Item,
            QuerySortDto::Page => QuerySort::Page,
            QuerySortDto::Created => QuerySort::Created,
        }
    }
}

impl From<QuerySort> for QuerySortDto {
    fn from(s: QuerySort) -> Self {
        match s {
            QuerySort::Relevance => QuerySortDto::Relevance,
            QuerySort::Changed => QuerySortDto::Changed,
            QuerySort::Title => QuerySortDto::Title,
            QuerySort::Progress => QuerySortDto::Progress,
            QuerySort::Author => QuerySortDto::Author,
            QuerySort::Year => QuerySortDto::Year,
            QuerySort::Marked => QuerySortDto::Marked,
            QuerySort::Item => QuerySortDto::Item,
            QuerySort::Page => QuerySortDto::Page,
            QuerySort::Created => QuerySortDto::Created,
        }
    }
}

/// A query's tree. A client that builds one sends it as `QueryInputDto::Tree`; the engine prints
/// it and reads it back, so it is checked exactly as typed text is.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum QueryNodeDto {
    /// Nodes that must all match; at least one.
    And { items: Vec<QueryNodeDto> },
    /// Nodes of which one must match; at least one.
    Or { items: Vec<QueryNodeDto> },
    /// Leaves out what `item` matches.
    Not { item: Box<QueryNodeDto> },
    /// One word of free text, as text would read it (no spaces, not `OR`, not starting with `-`);
    /// a trailing `*` matches the start of a word. Anything else is a `phrase`.
    Word { text: String },
    /// Free text in quotes: these words, in this order.
    Phrase { text: String },
    /// `field:value`. `field` is a field of the scope (or its alias, any case); `value` is
    /// unquoted (`the mill`, `1850..1880`, `7d`) and is only ever this field's value.
    Term { field: String, value: String },
    /// `field:(…)`: a sub-query in the scope the field names; `query` `null` is `()`, all of it.
    Sub {
        field: String,
        #[serde(default)]
        query: Option<Box<QueryNodeDto>>,
    },
}

impl From<&Node> for QueryNodeDto {
    fn from(n: &Node) -> Self {
        match &n.kind {
            NodeKind::And(items) => QueryNodeDto::And {
                items: items.iter().map(Into::into).collect(),
            },
            NodeKind::Or(items) => QueryNodeDto::Or {
                items: items.iter().map(Into::into).collect(),
            },
            NodeKind::Not(inner) => QueryNodeDto::Not {
                item: Box::new(inner.as_ref().into()),
            },
            NodeKind::Word(w) => QueryNodeDto::Word { text: w.clone() },
            NodeKind::Phrase(p) => QueryNodeDto::Phrase { text: p.clone() },
            NodeKind::Term(t) => match &t.value {
                Value::Query(q) => QueryNodeDto::Sub {
                    field: t.field.clone(),
                    query: q.root.as_ref().map(|r| Box::new(r.into())),
                },
                v => QueryNodeDto::Term {
                    field: t.field.clone(),
                    value: value_text(v).unwrap_or_default(),
                },
            },
        }
    }
}

impl From<QueryNodeDto> for Node {
    fn from(n: QueryNodeDto) -> Self {
        let term = |field: String, value: Value| {
            NodeKind::Term(Term {
                field,
                value,
                field_span: Default::default(),
                value_span: Default::default(),
            })
        };
        Node::new(match n {
            QueryNodeDto::And { items } => {
                NodeKind::And(items.into_iter().map(Into::into).collect())
            }
            QueryNodeDto::Or { items } => NodeKind::Or(items.into_iter().map(Into::into).collect()),
            QueryNodeDto::Not { item } => NodeKind::Not(Box::new((*item).into())),
            QueryNodeDto::Word { text } => NodeKind::Word(text),
            QueryNodeDto::Phrase { text } => NodeKind::Phrase(text),
            QueryNodeDto::Term { field, value } => term(field, Value::Text(value)),
            QueryNodeDto::Sub { field, query } => term(
                field,
                Value::Query(Box::new(Query {
                    root: query.map(|q| (*q).into()),
                })),
            ),
        })
    }
}

/// What a `Query` runs: text as typed, or a tree a client built.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "form", rename_all = "snake_case")]
pub enum QueryInputDto {
    Text {
        text: String,
    },
    /// `root` `null` matches everything in scope.
    Tree {
        #[serde(default)]
        root: Option<QueryNodeDto>,
    },
}

impl From<QueryInputDto> for QueryInput {
    fn from(i: QueryInputDto) -> Self {
        match i {
            QueryInputDto::Text { text } => QueryInput::Text(text),
            QueryInputDto::Tree { root } => QueryInput::Ast(Query {
                root: root.map(Into::into),
            }),
        }
    }
}

/// The arguments of `Request::Query`, gathered for the engine.
pub(crate) struct QueryArgs {
    pub scope: QueryScopeDto,
    pub query: QueryInputDto,
    pub sort: Option<QuerySortDto>,
    pub limit: i64,
    pub cursor: Option<String>,
    pub today: String,
    pub utc_offset_minutes: i32,
}

impl From<QueryArgs> for QueryRequest {
    fn from(a: QueryArgs) -> Self {
        QueryRequest {
            scope: a.scope.into(),
            input: a.query.into(),
            sort: a.sort.map(Into::into),
            limit: a.limit,
            cursor: a.cursor,
            today: a.today,
            utc_offset_minutes: a.utc_offset_minutes,
        }
    }
}

/// One passage as a query lists it. `text` and `annotation` are the reader's own: never log them.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassageRowDto {
    pub id: i64,
    /// `null` only for a passage whose item was removed between the query and this row.
    #[serde(default)]
    pub book: Option<BookFaceDto>,
    pub text: String,
    #[serde(default)]
    pub page: Option<i64>,
    /// As the source named it (`yellow`, ...); `null` where it named none.
    #[serde(default)]
    pub colour: Option<String>,
    /// The app that made it, as stored: `koreader`, `apple_books`, `preview`, `kindle`,
    /// `kindle_app`, `user`, or a word a newer build wrote.
    pub origin: String,
    #[serde(default)]
    pub annotation: Option<String>,
    /// Unix seconds: the source's own stamp, else when Bookmole stored the passage. A KOReader or
    /// Kindle stamp has no zone and is the reader's clock read as if in UTC: show its day in UTC,
    /// and any other in the reader's zone, to show the day `marked` finds.
    pub marked_at: i64,
}

impl From<PassageRow> for PassageRowDto {
    fn from(p: PassageRow) -> Self {
        let PassageRow {
            id,
            book,
            text,
            page,
            colour,
            origin,
            annotation,
            marked_at,
        } = p;
        PassageRowDto {
            id,
            book: book.map(Into::into),
            text,
            page,
            colour,
            origin,
            annotation,
            marked_at,
        }
    }
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "scope", content = "rows", rename_all = "snake_case")]
pub enum QueryRowsDto {
    Items(Vec<BookDto>),
    Passages(Vec<PassageRowDto>),
    Notes(Vec<NoteRowDto>),
}

/// One page of a query's answer.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryPageDto {
    /// The query in canonical text; what a saved query keeps.
    pub canonical: String,
    /// The order of the rows, after defaults.
    pub sort: QuerySortDto,
    pub rows: QueryRowsDto,
    /// Send as `cursor` for the next page; `null` on the last. Opaque, and good only for the
    /// same scope, canonical text and sort.
    #[serde(default)]
    pub next: Option<String>,
}

impl From<QueryPage> for QueryPageDto {
    fn from(p: QueryPage) -> Self {
        let QueryPage {
            canonical,
            sort,
            rows,
            next,
        } = p;
        QueryPageDto {
            canonical,
            sort: sort.into(),
            rows: match rows {
                QueryRows::Items(r) => QueryRowsDto::Items(r.into_iter().map(Into::into).collect()),
                QueryRows::Passages(r) => {
                    QueryRowsDto::Passages(r.into_iter().map(Into::into).collect())
                }
                QueryRows::Notes(r) => QueryRowsDto::Notes(r.into_iter().map(Into::into).collect()),
            },
            next,
        }
    }
}

/// Why a query was refused, for a client to say so beside the text.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QueryErrorKindDto {
    UnclosedParen,
    UnexpectedClose,
    UnclosedQuote,
    EmptyGroup,
    DanglingOr,
    DanglingNot,
    MissingValue {
        field: String,
    },
    /// No scope has a field of this name.
    UnknownField {
        field: String,
    },
    /// The field belongs to the scopes named, not the one asked.
    WrongScope {
        field: String,
        belongs: Vec<QueryScopeDto>,
    },
    BadValue {
        field: String,
        value: String,
    },
    InvertedRange {
        field: String,
    },
    /// It nests parentheses, `-` and sub-queries deeper than the engine reads.
    TooDeep,
    /// It holds more words, phrases and fields than the engine reads, or too many that follow links
    /// or references.
    TooManyTerms,
    /// A word, phrase or value longer than the engine reads, or too many long ones together.
    ValueTooLong,
    /// Read, but not answered by this build yet: `ref:`, `item:<ref>`, a link's `#` fragment.
    NotYetAvailable,
    /// A built query's `and` or `or` with no items.
    EmptyNode,
    /// A built query's `word` that is not one word of free text; send it as a `phrase`.
    NotAWord {
        word: String,
    },
    /// A kind this build does not know, or one that refuses the request rather than the text
    /// (sort, cursor, limit, today, offset).
    #[serde(other)]
    Other,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryErrorDto {
    pub kind: QueryErrorKindDto,
    /// The engine's wording, for a client with none of its own.
    pub message: String,
    /// Byte offsets `[start, end)` into the text asked about; bytes, not UTF-16 units. `null`
    /// together.
    #[serde(default)]
    pub start: Option<u32>,
    #[serde(default)]
    pub end: Option<u32>,
}

impl From<QueryError> for QueryErrorDto {
    fn from(e: QueryError) -> Self {
        use QueryErrorKind as K;
        let message = e.to_string();
        let kind = match e.kind {
            K::UnclosedParen => QueryErrorKindDto::UnclosedParen,
            K::UnexpectedClose => QueryErrorKindDto::UnexpectedClose,
            K::UnclosedQuote => QueryErrorKindDto::UnclosedQuote,
            K::EmptyGroup => QueryErrorKindDto::EmptyGroup,
            K::DanglingOr => QueryErrorKindDto::DanglingOr,
            K::DanglingNot => QueryErrorKindDto::DanglingNot,
            K::MissingValue { field } => QueryErrorKindDto::MissingValue { field },
            K::UnknownField { field } => QueryErrorKindDto::UnknownField { field },
            K::WrongScope { field, belongs, .. } => QueryErrorKindDto::WrongScope {
                field,
                belongs: belongs.into_iter().map(Into::into).collect(),
            },
            K::BadValue { field, value, .. } => QueryErrorKindDto::BadValue { field, value },
            K::InvertedRange { field } => QueryErrorKindDto::InvertedRange { field },
            K::TooDeep => QueryErrorKindDto::TooDeep,
            K::TooManyTerms => QueryErrorKindDto::TooManyTerms,
            K::ValueTooLong => QueryErrorKindDto::ValueTooLong,
            K::NotYetAvailable { .. } => QueryErrorKindDto::NotYetAvailable,
            K::EmptyNode => QueryErrorKindDto::EmptyNode,
            K::NotAWord { word } => QueryErrorKindDto::NotAWord { word },
            K::BadSort { .. }
            | K::BadCursor
            | K::BadLimit { .. }
            | K::BadToday { .. }
            | K::BadOffset { .. } => QueryErrorKindDto::Other,
        };
        let offset = |n: usize| u32::try_from(n).ok();
        QueryErrorDto {
            kind,
            message,
            start: e.span.and_then(|s| offset(s.start)),
            end: e.span.and_then(|s| offset(s.end)),
        }
    }
}

/// `ParseQuery`'s answer: the text read, or why it cannot be.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ParsedQueryDto {
    /// `root` `null` is the empty query, which matches everything in scope.
    Parsed {
        canonical: String,
        #[serde(default)]
        root: Option<QueryNodeDto>,
    },
    Invalid {
        error: QueryErrorDto,
    },
}

impl From<Result<ParsedQuery, QueryError>> for ParsedQueryDto {
    fn from(r: Result<ParsedQuery, QueryError>) -> Self {
        match r {
            Ok(p) => ParsedQueryDto::Parsed {
                canonical: p.canonical,
                root: p.query.root.as_ref().map(Into::into),
            },
            Err(error) => ParsedQueryDto::Invalid {
                error: error.into(),
            },
        }
    }
}
