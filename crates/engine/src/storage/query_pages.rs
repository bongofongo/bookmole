//! Runs a compiled query ([`crate::query::Plan`]) for one page of one scope. The plan's predicate
//! and cursor go before the `LIMIT`; each row comes back with its sort key, from which the
//! next page's cursor is made.

use sqlx::Row;
use sqlx::query::Query;
use sqlx::sqlite::{Sqlite, SqliteArguments, SqliteRow};

use super::Storage;
use super::books::{BOOK_COLUMNS, BOOK_FROM, row_to_book};
use crate::book::Book;
use crate::error::Result;
use crate::query::{Bind, KeyTy, KeyValue, PassageFacts, Plan, marked_sql, origin_sql};

/// The relevance CTE for one full-text table; `MATERIALIZED` so the match runs once, not per row.
fn cte(plan: &Plan, table: &str) -> String {
    match &plan.relevance {
        Some(p) => format!(
            "WITH ft AS MATERIALIZED (SELECT rowid AS id, bm25({table}) AS score \
             FROM {table} WHERE {table} MATCH {p}) "
        ),
        None => String::new(),
    }
}

fn ft_join(plan: &Plan, id: &str) -> String {
    if plan.relevance.is_some() {
        format!("LEFT JOIN ft ON ft.id = {id}")
    } else {
        String::new()
    }
}

/// `, k0 AS qk0, ...`: the sort key beside each row.
fn key_columns(plan: &Plan) -> String {
    plan.keys
        .iter()
        .enumerate()
        .map(|(i, k)| format!(", {} AS qk{i}", k.expr))
        .collect()
}

fn tail(plan: &Plan) -> String {
    let after = plan
        .after
        .as_ref()
        .map(|a| format!(" AND ({a})"))
        .unwrap_or_default();
    format!(
        "WHERE ({}){after} ORDER BY {} LIMIT {}",
        plan.predicate, plan.order, plan.limit
    )
}

fn bound<'q>(sql: &'q str, binds: &[Bind]) -> Query<'q, Sqlite, SqliteArguments<'q>> {
    let mut q = sqlx::query(sql);
    for b in binds {
        q = match b {
            Bind::Text(s) => q.bind(s.clone()),
            Bind::Int(i) => q.bind(*i),
            Bind::Real(r) => q.bind(*r),
        };
    }
    q
}

fn keys_of(plan: &Plan, row: &SqliteRow) -> Result<Vec<KeyValue>> {
    plan.keys
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let col = format!("qk{i}");
            Ok(match k.ty {
                KeyTy::Int => row
                    .try_get::<Option<i64>, _>(col.as_str())?
                    .map_or(KeyValue::Null, KeyValue::Int),
                KeyTy::Real => row
                    .try_get::<Option<f64>, _>(col.as_str())?
                    .map_or(KeyValue::Null, KeyValue::Real),
                KeyTy::Text => row
                    .try_get::<Option<String>, _>(col.as_str())?
                    .map_or(KeyValue::Null, KeyValue::Text),
            })
        })
        .collect()
}

impl Storage {
    pub(crate) async fn query_items(&self, plan: &Plan) -> Result<Vec<(Book, Vec<KeyValue>)>> {
        let sql = format!(
            "{}SELECT {BOOK_COLUMNS}{} {BOOK_FROM} {} {}",
            cte(plan, "books_search"),
            key_columns(plan),
            ft_join(plan, "books.id"),
            tail(plan)
        );
        let rows = bound(&sql, &plan.binds).fetch_all(self.pool()).await?;
        rows.iter()
            .map(|r| Ok((row_to_book(r)?, keys_of(plan, r)?)))
            .collect()
    }

    pub(crate) async fn query_passages(
        &self,
        plan: &Plan,
    ) -> Result<Vec<(PassageFacts, Vec<KeyValue>)>> {
        let sql = format!(
            "{}SELECT h.id, h.book_id, h.text, h.page, h.color, {} AS origin, h.annotation, \
                    {} AS marked_at{} \
             FROM highlights h JOIN books pb ON pb.id = h.book_id {} {}",
            cte(plan, "highlights_fts"),
            origin_sql("h"),
            marked_sql("h"),
            key_columns(plan),
            ft_join(plan, "h.id"),
            tail(plan)
        );
        let rows = bound(&sql, &plan.binds).fetch_all(self.pool()).await?;
        rows.iter()
            .map(|r| {
                Ok((
                    PassageFacts {
                        id: r.try_get("id")?,
                        book_id: r.try_get("book_id")?,
                        text: r.try_get("text")?,
                        page: r.try_get("page")?,
                        colour: r.try_get("color")?,
                        origin: r.try_get("origin")?,
                        annotation: r.try_get("annotation")?,
                        marked_at: r.try_get("marked_at")?,
                    },
                    keys_of(plan, r)?,
                ))
            })
            .collect()
    }

    /// Note ids only: the rows are built by the note list, so a query's note rows are the list's.
    pub(crate) async fn query_notes(&self, plan: &Plan) -> Result<Vec<(i64, Vec<KeyValue>)>> {
        let sql = format!(
            "{}SELECT n.id AS id{} FROM notes n {} {}",
            cte(plan, "notes_fts"),
            key_columns(plan),
            ft_join(plan, "n.id"),
            tail(plan)
        );
        let rows = bound(&sql, &plan.binds).fetch_all(self.pool()).await?;
        rows.iter()
            .map(|r| Ok((r.try_get("id")?, keys_of(plan, r)?)))
            .collect()
    }

    /// The plan SQLite chose for the items statement, for tests and measurements.
    #[cfg(test)]
    pub(crate) async fn explain_query(
        &self,
        scope: crate::query::Scope,
        plan: &Plan,
    ) -> Result<Vec<String>> {
        let sql = match scope {
            crate::query::Scope::Items => format!(
                "{}SELECT books.id{} {BOOK_FROM} {} {}",
                cte(plan, "books_search"),
                key_columns(plan),
                ft_join(plan, "books.id"),
                tail(plan)
            ),
            crate::query::Scope::Passages => format!(
                "{}SELECT h.id{} FROM highlights h JOIN books pb ON pb.id = h.book_id {} {}",
                cte(plan, "highlights_fts"),
                key_columns(plan),
                ft_join(plan, "h.id"),
                tail(plan)
            ),
            crate::query::Scope::Notes => format!(
                "{}SELECT n.id{} FROM notes n {} {}",
                cte(plan, "notes_fts"),
                key_columns(plan),
                ft_join(plan, "n.id"),
                tail(plan)
            ),
        };
        let rows = bound(&format!("EXPLAIN QUERY PLAN {sql}"), &plan.binds)
            .fetch_all(self.pool())
            .await?;
        rows.iter()
            .map(|r| Ok(r.try_get::<String, _>("detail")?))
            .collect()
    }
}
