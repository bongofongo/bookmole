//! One query language for items, passages and notes: free text, `field:value` terms, quoted
//! phrases, `-` to leave out, `OR`, parentheses, ranges and sub-queries that cross scopes.
//! `docs/query.md` is the reader's account of it.
//!
//! Text is read by [`parse`] into a [`Query`], printed back by [`print`] in one canonical form,
//! and compiled to SQL against the existing tables when [`crate::Engine::query`] runs it. The
//! query text is the reader's: never log it above `trace!`.

mod ast;
mod compile;
mod dates;
mod error;
mod fields;
mod lexer;
mod order;
mod parser;
mod print;
mod run;

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod link_plan_tests;
#[cfg(test)]
mod marked_index_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod tests;

pub use ast::{Cmp, DateExpr, DateUnit, Match, Node, NodeKind, Query, Scope, Span, Term, Value};
pub(crate) use compile::{Bind, marked_sql, origin_sql};
pub use error::{QueryError, QueryErrorKind};
pub use fields::field_names;
pub use order::QuerySort;
pub(crate) use order::{KeyTy, KeyValue};
pub use parser::{MAX_DEPTH, MAX_TERMS, MAX_TEXT, MAX_VALUE, parse};
pub use print::{print, value_text};
pub use run::{
    MAX_LIMIT, ParsedQuery, PassageRow, QueryInput, QueryPage, QueryRequest, QueryRows, check,
    check_tree,
};
pub(crate) use run::{PassageFacts, Plan};
