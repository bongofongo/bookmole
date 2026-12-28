//! The facade: run a query for one page of rows and the cursor to the next.

use std::collections::HashMap;

use time::Date;

use super::ast::{Query, Scope};
use super::compile::{Bind, Compiler};
use super::error::{QueryError, QueryErrorKind};
use super::order::{
    Key, KeyValue, QuerySort, after, decode_cursor, encode_cursor, fingerprint, keys, order_by,
};
use super::{parse, print};
use crate::Engine;
use crate::book::Book;
use crate::error::Result;
use crate::notebook::{MAX_UTC_OFFSET_MINUTES, NoteRow};

/// The most rows one page holds.
pub const MAX_LIMIT: i64 = 500;

#[derive(Debug, Clone, PartialEq)]
pub enum QueryInput {
    Text(String),
    /// A query built rather than typed, checked as strictly as text and held to the same limits
    /// ([`super::MAX_DEPTH`], [`super::MAX_TERMS`], [`super::MAX_VALUE`],
    /// [`super::MAX_TEXT`]). Its errors carry no span.
    Ast(Query),
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryRequest {
    pub scope: Scope,
    pub input: QueryInput,
    /// `None`: relevance when the query has free text, else the scope's default.
    pub sort: Option<QuerySort>,
    /// `1..=MAX_LIMIT`.
    pub limit: i64,
    /// From the previous page's [`QueryPage::next`]; `None` for the first page.
    pub cursor: Option<String>,
    /// The reader's day, `YYYY-MM-DD`, that relative dates count back from.
    pub today: String,
    /// The reader's zone, east of UTC, that calendar days are cut in.
    pub utc_offset_minutes: i32,
}

#[derive(Debug, Clone)]
pub struct QueryPage {
    /// The query in canonical text: what a saved query keeps.
    pub canonical: String,
    /// The sort the page is in, after defaults.
    pub sort: QuerySort,
    pub rows: QueryRows,
    /// The cursor to the next page; `None` on the last.
    pub next: Option<String>,
}

#[derive(Debug, Clone)]
pub enum QueryRows {
    Items(Vec<Book>),
    Passages(Vec<PassageRow>),
    Notes(Vec<NoteRow>),
}

impl QueryRows {
    pub fn len(&self) -> usize {
        match self {
            QueryRows::Items(r) => r.len(),
            QueryRows::Passages(r) => r.len(),
            QueryRows::Notes(r) => r.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One passage as a query lists it. `text` and `annotation` are the reader's: never log them.
#[derive(Debug, Clone)]
pub struct PassageRow {
    pub id: i64,
    pub book: Option<Book>,
    pub text: String,
    pub page: Option<i64>,
    /// As the source named it; `None` where it named none.
    pub colour: Option<String>,
    /// The stored origin word (`koreader`, `apple_books`, ...).
    pub origin: String,
    pub annotation: Option<String>,
    /// Unix seconds: the source's own stamp, else when Bookmole stored it. A stamp with no zone is
    /// the reader's clock read as if in UTC.
    pub marked_at: i64,
}

/// A passage as storage reads it, before its item is attached.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PassageFacts {
    pub id: i64,
    pub book_id: i64,
    pub text: String,
    pub page: Option<i64>,
    pub colour: Option<String>,
    pub origin: String,
    pub annotation: Option<String>,
    pub marked_at: i64,
}

/// What storage runs for one page: everything bound, numbered `?N`.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    pub predicate: String,
    /// The parameter holding the relevance expression; the CTE `ft` is joined when present.
    pub relevance: Option<String>,
    pub keys: Vec<Key>,
    /// The `ORDER BY` of `keys`.
    pub order: String,
    pub after: Option<String>,
    pub limit: String,
    pub binds: Vec<Bind>,
}

/// A checked query: its canonical text and parsed form.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedQuery {
    pub canonical: String,
    pub query: Query,
}

/// Reads `text` as a query of `scope`, or says what is wrong with it and where: everything a run
/// would refuse but a relative day (`7d`, `today`) that needs the reader's today to place.
pub fn check(scope: Scope, text: &str) -> std::result::Result<ParsedQuery, QueryError> {
    checked(scope, parse(scope, text)?, None)
}

/// [`check`] for a query built rather than typed.
pub fn check_tree(scope: Scope, query: &Query) -> std::result::Result<ParsedQuery, QueryError> {
    checked(scope, super::parser::tree(scope, query)?, None).map_err(QueryError::unplaced)
}

fn checked(
    scope: Scope,
    query: Query,
    today: Option<(Date, i64)>,
) -> std::result::Result<ParsedQuery, QueryError> {
    let (day, offset_s) = today.map_or((None, 0), |(d, o)| (Some(d), o));
    Compiler::new(day, offset_s).top(scope, &query)?;
    Ok(ParsedQuery {
        canonical: print(&query),
        query,
    })
}

fn today_of(req: &QueryRequest) -> std::result::Result<(Date, i64), QueryError> {
    if req.utc_offset_minutes.abs() > MAX_UTC_OFFSET_MINUTES {
        return Err(QueryError::request(QueryErrorKind::BadOffset {
            minutes: req.utc_offset_minutes,
        }));
    }
    let today = crate::storage::parse_local_date(&req.today).map_err(|_| {
        QueryError::request(QueryErrorKind::BadToday {
            today: req.today.clone(),
        })
    })?;
    Ok((today, i64::from(req.utc_offset_minutes) * 60))
}

/// The plan for one page of `req`, with the canonical text and the sort it resolved to.
pub(crate) fn plan(
    req: &QueryRequest,
) -> std::result::Result<(ParsedQuery, QuerySort, Plan), QueryError> {
    if !(1..=MAX_LIMIT).contains(&req.limit) {
        return Err(QueryError::request(QueryErrorKind::BadLimit {
            limit: req.limit,
        }));
    }
    let (today, offset_s) = today_of(req)?;
    let parsed = match &req.input {
        QueryInput::Text(text) => {
            checked(req.scope, parse(req.scope, text)?, Some((today, offset_s)))?
        }
        QueryInput::Ast(q) => checked(
            req.scope,
            super::parser::tree(req.scope, q)?,
            Some((today, offset_s)),
        )
        .map_err(QueryError::unplaced)?,
    };
    if let Some(sort) = req.sort
        && !QuerySort::of(req.scope).contains(&sort)
    {
        return Err(QueryError::request(QueryErrorKind::BadSort {
            sort: sort.as_str().to_string(),
            scope: req.scope,
        }));
    }
    let mut c = Compiler::new(Some(today), offset_s);
    let compiled = c.top(req.scope, &parsed.query)?;
    let wanted = req.sort.unwrap_or(QuerySort::Relevance);
    let sort = match (wanted, &compiled.relevance) {
        (QuerySort::Relevance, None) => QuerySort::default_for(req.scope),
        (s, _) => s,
    };
    let relevance = match (sort, compiled.relevance) {
        (QuerySort::Relevance, Some(expr)) => Some(c.bind(Bind::Text(expr))),
        _ => None,
    };
    let keys = keys(req.scope, sort);
    let after = match &req.cursor {
        Some(cursor) => {
            let fp = fingerprint(req.scope, &parsed.canonical, sort);
            let values = decode_cursor(cursor, &fp, &keys)?;
            Some(after(&keys, &values, &mut c))
        }
        None => None,
    };
    // One more than asked, to tell whether a next page exists.
    let limit = c.bind(Bind::Int(req.limit + 1));
    let plan = Plan {
        predicate: compiled.predicate,
        relevance,
        order: order_by(&keys),
        keys,
        after,
        limit,
        binds: c.binds,
    };
    Ok((parsed, sort, plan))
}

fn next_cursor<T>(
    rows: &mut Vec<(T, Vec<KeyValue>)>,
    limit: i64,
    fp: impl FnOnce() -> String,
) -> Option<String> {
    let limit = usize::try_from(limit).unwrap_or(0);
    if rows.len() <= limit {
        return None;
    }
    rows.truncate(limit);
    rows.last().map(|(_, k)| encode_cursor(&fp(), k))
}

impl Engine {
    /// One page of what `req` finds, in its sort, with the cursor to the next page.
    pub async fn query(&self, req: &QueryRequest) -> Result<QueryPage> {
        let (parsed, sort, plan) = plan(req)?;
        tracing::trace!(query = %parsed.canonical, scope = %req.scope, "running a query");
        let fp = || fingerprint(req.scope, &parsed.canonical, sort);
        let (rows, next) = match req.scope {
            Scope::Items => {
                let mut rows = self.storage.query_items(&plan).await?;
                let next = next_cursor(&mut rows, req.limit, fp);
                (
                    QueryRows::Items(rows.into_iter().map(|(b, _)| b).collect()),
                    next,
                )
            }
            Scope::Passages => {
                let mut rows = self.storage.query_passages(&plan).await?;
                let next = next_cursor(&mut rows, req.limit, fp);
                let mut books: HashMap<i64, Option<Book>> = HashMap::new();
                let mut out = Vec::with_capacity(rows.len());
                for (f, _) in rows {
                    let book = self.book_face(&mut books, Some(f.book_id)).await?;
                    out.push(PassageRow {
                        id: f.id,
                        book,
                        text: f.text,
                        page: f.page,
                        colour: f.colour,
                        origin: f.origin,
                        annotation: f.annotation,
                        marked_at: f.marked_at,
                    });
                }
                (QueryRows::Passages(out), next)
            }
            Scope::Notes => {
                let mut rows = self.storage.query_notes(&plan).await?;
                let next = next_cursor(&mut rows, req.limit, fp);
                let ids: Vec<i64> = rows.iter().map(|(id, _)| *id).collect();
                let mut by_id = self.rows_by_id(ids.clone()).await?;
                let out = ids.iter().filter_map(|id| by_id.remove(id)).collect();
                (QueryRows::Notes(out), next)
            }
        };
        Ok(QueryPage {
            canonical: parsed.canonical,
            sort,
            rows,
            next,
        })
    }

    /// Reads `text` as a query of `scope` without running it.
    pub fn parse_query(
        &self,
        scope: Scope,
        text: &str,
    ) -> std::result::Result<ParsedQuery, QueryError> {
        check(scope, text)
    }
}
