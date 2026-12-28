//! A parsed query to SQL against the existing tables. Every value is bound, never interpolated;
//! free text reaches `MATCH` only through `fts_query`/`fts_phrase`; dates compare bare columns
//! (or the one expression a passage is dated by) against unix bounds; sub-queries are
//! uncorrelated `IN (SELECT ..)`, so each runs once.
//!
//! A negation is `(x) IS NOT 1`, not `NOT x`: a comparison with a NULL column is NULL, and `NOT
//! NULL` would drop the row that `-kind:poem` is meant to keep. The same reading makes a NULL in
//! an `IN` list harmless; only the two `NOT IN` lists must hold none.

use time::Date;

use super::ast::{Cmp, DateExpr, Match, Node, NodeKind, Query, Scope, Term, Value};
use super::dates::bounds;
use super::error::{QueryError, QueryErrorKind};
use super::fields::{self, Shape};
use crate::highlight_origin::HighlightOrigin;
use crate::refs::{Fragment, Ref, RefKind, RefText, Uri};
use crate::storage::{SHOWN_DETAILS, fts_phrase, fts_query, kind_sql};

/// One value bound to `?N`, numbered in the order compiled.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Bind {
    Text(String),
    Int(i64),
    Real(f64),
}

/// The year an item is filed under: first published, else this edition's.
pub(crate) fn year_sql(a: &str) -> String {
    format!("COALESCE({a}.first_published, {a}.publish_year)")
}

/// When a passage was marked: the source's own stamp, else when it was stored. The same
/// expression the reading history dates passages by. Only a date-shaped stamp reaches `strftime`:
/// it reads `'now'` as the present, which an index refuses and which would date a passage today.
pub(crate) fn marked_sql(a: &str) -> String {
    format!(
        "COALESCE(CASE WHEN {a}.ko_datetime GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*' \
         THEN CAST(strftime('%s', {a}.ko_datetime) AS INTEGER) END, {a}.created_at)"
    )
}

/// Whether [`marked_sql`] is a time on the reader's own clock, read as if in UTC, rather than an
/// instant: a stamp a device wrote with no zone. A stamp with one is an instant, as is the time a
/// passage was stored.
fn marked_on_the_wall_sql(a: &str) -> String {
    let in_utc: Vec<String> = HighlightOrigin::ALL
        .iter()
        .filter(|o| o.stamps_in_utc())
        .map(|o| format!("'{o}'"))
        .collect();
    format!(
        "({a}.ko_datetime GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*' \
         AND strftime('%s', {a}.ko_datetime) IS NOT NULL \
         AND {a}.ko_datetime NOT GLOB '*[Zz]*' \
         AND {a}.ko_datetime NOT GLOB '*[+-][0-9][0-9]:[0-9][0-9]*' \
         AND {} NOT IN ({}))",
        origin_sql(a),
        in_utc.join(", ")
    )
}

/// A passage's origin as stored, or as `row_to_highlight` reads the legacy `source` word.
pub(crate) fn origin_sql(a: &str) -> String {
    format!(
        "COALESCE({a}.origin, CASE WHEN {a}.source IN \
         ('koreader', 'preview', 'apple_books', 'kindle', 'kindle_app', 'zotero', 'user') \
         THEN {a}.source ELSE 'koreader' END)"
    )
}

/// A bare reference, or a `bookmole://` URI of `kind` (any fragment aside).
fn reference_of(text: &str, kind: RefKind) -> Option<Ref> {
    match RefText::parse(text)? {
        RefText::Bare(r) => Some(r),
        RefText::Uri(Uri::Entity(u)) if u.kind == kind => Some(u.reference),
        RefText::Uri(_) => None,
    }
}

/// What a `links-to` or `links-from` value names.
#[derive(Debug, Clone, PartialEq)]
enum LinkTarget {
    /// A note's title, and what followed `#`.
    Title {
        title: String,
        fragment: Option<Fragment>,
    },
    /// A reference, bare (`kind` `None`) or as a `bookmole://` URI.
    Reference {
        kind: Option<RefKind>,
        reference: Ref,
        fragment: Option<Fragment>,
    },
    /// A `bookmole://` URI this build cannot read.
    Unreadable,
}

/// A bare reference, a `bookmole://` URI, or a title, each optionally with `#Heading` or
/// `#^block`. A title's fragment is taken as written, as a wikilink's is; a URI's is decoded.
fn link_target(text: &str) -> Option<LinkTarget> {
    let text = text.trim();
    let uri = text
        .get(..crate::refs::SCHEME.len())
        .is_some_and(|h| h.eq_ignore_ascii_case(crate::refs::SCHEME));
    if uri {
        return Some(match Uri::parse(text) {
            Some(Uri::Entity(u)) => LinkTarget::Reference {
                kind: Some(u.kind),
                reference: u.reference,
                fragment: u.fragment,
            },
            _ => LinkTarget::Unreadable,
        });
    }
    let (head, fragment) = match text.split_once('#') {
        Some((head, rest)) => {
            let rest = rest.trim();
            let fragment = match rest.strip_prefix('^') {
                Some(block) if !block.trim().is_empty() => {
                    Fragment::Block(block.trim().to_string())
                }
                Some(_) => return None,
                None if rest.is_empty() => return None,
                None => Fragment::Heading(rest.to_string()),
            };
            (head.trim(), Some(fragment))
        }
        None => (text, None),
    };
    if let Some(reference) = Ref::parse(head) {
        return Some(LinkTarget::Reference {
            kind: None,
            reference,
            fragment,
        });
    }
    (!head.is_empty()).then(|| LinkTarget::Title {
        title: head.to_string(),
        fragment,
    })
}

/// `{a}` is reached by a link in another note, by title or by reference.
fn linked_from_elsewhere(a: &str) -> String {
    format!(
        "{a}.id IN (SELECT to_note FROM note_links \
         WHERE to_note IS NOT NULL AND to_note <> from_note \
         UNION SELECT r.note_id FROM note_links l \
         JOIN note_refs r ON r.ref = l.target_ref \
         WHERE l.target_kind = 'note' AND l.from_note <> r.note_id \
         UNION SELECT r.note_id FROM note_links l \
         JOIN note_refs r ON r.ref = l.note_ref \
         WHERE l.from_note <> r.note_id)"
    )
}

fn neither_query_nor_reference(t: &Term, text: &str) -> QueryError {
    QueryError::at(
        QueryErrorKind::BadValue {
            field: t.field.clone(),
            value: text.to_string(),
            expected: "an items query in parentheses, or a reference".into(),
        },
        t.value_span,
    )
}

/// The state of an item's current reading (the open one, else the most recent), in the
/// language's words; NULL for an item never opened.
fn state_sql(a: &str, r: &str) -> String {
    format!(
        "(SELECT CASE {r}.status WHEN 'abandoned' THEN 'put-down' ELSE {r}.status END \
           FROM readings {r} WHERE {r}.book_id = {a}.id \
          ORDER BY ({r}.finished_at IS NULL) DESC, \
                   COALESCE({r}.started_at, {r}.created_at) DESC, {r}.id DESC LIMIT 1)"
    )
}

/// The row `t` of `item_relations` ties its item into its whole: a `part-of` of the reader's, or
/// of a provider the reader has not taken back.
fn tie_stands(t: &str, u: &str) -> String {
    format!(
        "{t}.relation = 'part-of' AND ({t}.source = 'user' OR NOT EXISTS (\
           SELECT 1 FROM item_relations {u} WHERE {u}.book_id = {t}.book_id \
              AND {u}.other_id = {t}.other_id AND {u}.relation = 'not-part-of' \
              AND {u}.source = 'user'))"
    )
}

/// What `part-of` or `has-part` ties an item to.
enum Tied<'a> {
    Query(&'a Query),
    Text(&'a str),
}

/// A copy the reader has: `have_now` is three-valued and only an explicit 0 says it is gone.
fn held(c: &str) -> String {
    format!("({c}.have_now IS NULL OR {c}.have_now <> 0)")
}

fn like_escape(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len());
    for c in needle.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The shortest text the trigram index can find: shorter needles fall back to `LIKE`.
const TRIGRAM: usize = 3;

pub(crate) struct Compiler {
    pub binds: Vec<Bind>,
    /// `None` while only checking a query: relative days are then not placed.
    today: Option<Date>,
    offset_s: i64,
    depth: usize,
}

/// What a top-level query compiled to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Compiled {
    /// A boolean SQL expression over the scope's top-level alias.
    pub predicate: String,
    /// The full-text expression relevance ranks by: every free-text atom of the top level that
    /// is not negated, joined by `OR`. `None` when there is none.
    pub relevance: Option<String>,
}

impl Compiler {
    pub(crate) fn new(today: Option<Date>, offset_s: i64) -> Compiler {
        Compiler {
            binds: Vec::new(),
            today,
            offset_s,
            depth: 0,
        }
    }

    pub(crate) fn bind(&mut self, b: Bind) -> String {
        self.binds.push(b);
        format!("?{}", self.binds.len())
    }

    /// The top-level alias of each scope; sub-queries take numbered ones so no two nest alike.
    pub(crate) fn top_alias(scope: Scope) -> &'static str {
        match scope {
            Scope::Items => "books",
            Scope::Passages => "h",
            Scope::Notes => "n",
        }
    }

    fn fresh(&self, stem: &str) -> String {
        format!("{stem}{}", self.depth)
    }

    pub(crate) fn top(&mut self, scope: Scope, q: &Query) -> Result<Compiled, QueryError> {
        let alias = Self::top_alias(scope);
        let mut predicate = self.query(scope, alias, q)?;
        if scope == Scope::Passages && !asks_for_removed_items(q) {
            predicate = format!("({predicate}) AND pb.removed_at IS NULL");
        }
        let mut atoms = Vec::new();
        if let Some(root) = &q.root {
            positive_text(scope, root, &mut atoms);
        }
        let relevance = (!atoms.is_empty()).then(|| atoms.join(" OR "));
        Ok(Compiled {
            predicate,
            relevance,
        })
    }

    /// `q` in `scope` over `alias`. An items query leaves out items in Recently deleted unless it
    /// names `removed`.
    fn query(&mut self, scope: Scope, alias: &str, q: &Query) -> Result<String, QueryError> {
        let body = match &q.root {
            Some(root) => self.node(scope, alias, root)?,
            None => "1".to_string(),
        };
        let names_removed =
            q.any_node(&|n| matches!(&n.kind, NodeKind::Term(t) if t.field == "removed"));
        Ok(if scope == Scope::Items && !names_removed {
            format!("({body}) AND {alias}.removed_at IS NULL")
        } else {
            body
        })
    }

    /// `q` as `SELECT select FROM` its scope's table. `of_outer_item`: the rows are an outer item's
    /// own passages, which follow that item's removed decision rather than adding one.
    fn sub(
        &mut self,
        scope: Scope,
        q: &Query,
        select: &str,
        of_outer_item: bool,
    ) -> Result<String, QueryError> {
        self.depth += 1;
        let (table, stem) = match scope {
            Scope::Items => ("books", "qb"),
            Scope::Passages => ("highlights", "qh"),
            Scope::Notes => ("notes", "qn"),
        };
        let alias = self.fresh(stem);
        let predicate = self.query(scope, &alias, q);
        let x = self.fresh("x");
        self.depth -= 1;
        let mut predicate = predicate?;
        if scope == Scope::Passages && !of_outer_item && !asks_for_removed_items(q) {
            predicate = format!(
                "({predicate}) AND {alias}.book_id NOT IN \
                 (SELECT {x}.id FROM books {x} WHERE {x}.removed_at IS NOT NULL)"
            );
        }
        let column = select.replace("{}", &alias);
        Ok(format!(
            "SELECT {column} FROM {table} {alias} WHERE {predicate}"
        ))
    }

    fn node(&mut self, scope: Scope, a: &str, n: &Node) -> Result<String, QueryError> {
        Ok(match &n.kind {
            NodeKind::And(items) | NodeKind::Or(items) => {
                let joiner = if matches!(n.kind, NodeKind::And(_)) {
                    " AND "
                } else {
                    " OR "
                };
                let mut parts = Vec::with_capacity(items.len());
                for item in items {
                    parts.push(format!("({})", self.node(scope, a, item)?));
                }
                parts.join(joiner)
            }
            NodeKind::Not(inner) => format!("({}) IS NOT 1", self.node(scope, a, inner)?),
            NodeKind::Word(w) => self.text(scope, a, w, false),
            NodeKind::Phrase(p) => self.text(scope, a, p, true),
            NodeKind::Term(t) => self.term(scope, a, t)?,
        })
    }

    fn text(&mut self, scope: Scope, a: &str, s: &str, phrase: bool) -> String {
        if !has_searchable(s) {
            return "1".into();
        }
        match scope {
            Scope::Items => {
                let needle = if phrase { s } else { s.trim_end_matches('*') };
                match trigram_expr(needle) {
                    Some(expr) => {
                        let p = self.bind(Bind::Text(expr));
                        format!(
                            "{a}.id IN (SELECT rowid FROM books_search WHERE books_search MATCH {p})"
                        )
                    }
                    None => {
                        let p = self.bind(Bind::Text(format!("%{}%", like_escape(needle))));
                        format!(
                            "({a}.title LIKE {p} ESCAPE '\\' OR {a}.authors LIKE {p} ESCAPE '\\' \
                             OR {a}.series LIKE {p} ESCAPE '\\')"
                        )
                    }
                }
            }
            Scope::Passages | Scope::Notes => {
                let index = if scope == Scope::Passages {
                    "highlights_fts"
                } else {
                    "notes_fts"
                };
                match text_expr(s, phrase) {
                    Some(expr) => {
                        let p = self.bind(Bind::Text(expr));
                        format!("{a}.id IN (SELECT rowid FROM {index} WHERE {index} MATCH {p})")
                    }
                    None => "1".into(),
                }
            }
        }
    }

    /// `{a}.{column}` is the row a reference of `kind` names.
    fn named_by(&mut self, a: &str, column: &str, kind: RefKind, reference: Ref) -> String {
        let p = self.bind(Bind::Text(reference.to_string()));
        format!(
            "{a}.{column} IN {}",
            crate::storage::refs::naming_sql(kind, &p)
        )
    }

    /// `ref:` in `scope`: the row a reference of that scope's kind names.
    fn by_reference(&mut self, scope: Scope, a: &str, value: &Value) -> Option<String> {
        let kind = match scope {
            Scope::Items => RefKind::Item,
            Scope::Passages => RefKind::Passage,
            Scope::Notes => RefKind::Note,
        };
        let Value::Text(text) = value else {
            return None;
        };
        let reference = reference_of(text, kind)?;
        Some(self.named_by(a, "id", kind, reference))
    }

    /// The notes a `links-from` value names, as `SELECT` of their ids: a title, or a note's
    /// reference bare or as a URI.
    fn named_note(&mut self, t: &Term, text: &str) -> Result<String, QueryError> {
        let d = self.depth;
        let refused = |expected: &str| {
            QueryError::at(
                QueryErrorKind::BadValue {
                    field: t.field.clone(),
                    value: text.to_string(),
                    expected: expected.into(),
                },
                t.value_span,
            )
        };
        match link_target(text) {
            Some(LinkTarget::Reference {
                kind: None | Some(RefKind::Note),
                reference,
                fragment: None,
            }) => {
                let p = self.bind(Bind::Text(reference.to_string()));
                Ok(format!(
                    "SELECT nr{d}.note_id FROM note_refs nr{d} WHERE nr{d}.ref = {p}"
                ))
            }
            Some(LinkTarget::Title {
                title,
                fragment: None,
            }) => {
                let p = self.bind(Bind::Text(title));
                Ok(format!(
                    "SELECT nt{d}.id FROM notes nt{d} WHERE nt{d}.title = {p} COLLATE NOCASE"
                ))
            }
            Some(LinkTarget::Unreadable) => Err(refused(
                "a notes query in parentheses, a title, or a note's reference",
            )),
            _ => Err(refused(
                "a notes query in parentheses, a title, or a note's reference, without `#`: \
                 a link comes from a whole note",
            )),
        }
    }

    /// `{a}` is reached by a link written in one of the notes `from` selects: a note by title or
    /// by reference, a passage or an item by reference.
    fn linked_from(&mut self, scope: Scope, a: &str, from: &str) -> String {
        let d = self.depth;
        match scope {
            Scope::Notes => format!(
                "{a}.id IN (SELECT COALESCE(l{d}.to_note, \
                 (SELECT lr{d}.note_id FROM note_refs lr{d} \
                   WHERE l{d}.target_kind = 'note' AND lr{d}.ref = l{d}.target_ref), \
                 (SELECT ln{d}.note_id FROM note_refs ln{d} WHERE ln{d}.ref = l{d}.note_ref)) \
                 FROM note_links l{d} WHERE l{d}.from_note IN ({from}))"
            ),
            Scope::Passages | Scope::Items => {
                let kind = if scope == Scope::Passages {
                    RefKind::Passage
                } else {
                    RefKind::Item
                };
                format!(
                    "{a}.id IN (SELECT lr{d}.{owner} FROM note_links l{d} \
                     JOIN {table} lr{d} ON lr{d}.ref = l{d}.target_ref \
                     WHERE l{d}.target_kind = '{kind}' AND l{d}.from_note IN ({from}))",
                    owner = kind.owner_column(),
                    table = kind.table(),
                    kind = kind.as_str(),
                )
            }
        }
    }

    /// `links-to` with a title or a reference, either with a heading or block after `#`.
    fn links_to(&mut self, a: &str, t: &Term, text: &str) -> Result<String, QueryError> {
        let d = self.depth;
        let (reaching, fragment) = match link_target(text) {
            Some(LinkTarget::Title { title, fragment }) => {
                // The notes with this title, reached by its text, by their references, or by a
                // link to a place in themselves; with no such note, the text alone.
                let p = self.bind(Bind::Text(title));
                let titled = format!(
                    "SELECT nt{d}.id FROM notes nt{d} WHERE nt{d}.title = {p} COLLATE NOCASE"
                );
                let refs = format!(
                    "SELECT nr{d}.ref FROM note_refs nr{d} WHERE nr{d}.note_id IN ({titled})"
                );
                (
                    vec![
                        format!("l{d}.target_title = {p} COLLATE NOCASE"),
                        format!("l{d}.to_note IN ({titled})"),
                        format!("(l{d}.target_kind = 'note' AND l{d}.target_ref IN ({refs}))"),
                        format!("l{d}.note_ref IN ({refs})"),
                    ],
                    fragment,
                )
            }
            Some(LinkTarget::Reference {
                kind,
                reference,
                fragment,
            }) => {
                let p = self.bind(Bind::Text(reference.to_string()));
                let mut reaching = Vec::new();
                for k in RefKind::ALL {
                    if kind.is_some_and(|wanted| wanted != k) {
                        continue;
                    }
                    // Any reference of the row it names, so a link written with another of them
                    // counts too; and the reference itself, for a row not here (yet).
                    reaching.push(format!(
                        "(l{d}.target_kind = '{kind}' AND l{d}.target_ref IN \
                         (SELECT {p} UNION SELECT la{d}.ref FROM {table} la{d} \
                          WHERE la{d}.{owner} IN \
                           (SELECT lb{d}.{owner} FROM {table} lb{d} WHERE lb{d}.ref = {p})))",
                        kind = k.as_str(),
                        table = k.table(),
                        owner = k.owner_column(),
                    ));
                }
                if kind.is_none_or(|k| k == RefKind::Note) {
                    reaching.push(format!(
                        "l{d}.to_note IN (SELECT lc{d}.note_id FROM note_refs lc{d} \
                         WHERE lc{d}.ref = {p})"
                    ));
                    reaching.push(format!(
                        "l{d}.note_ref IN (SELECT {p} UNION SELECT la{d}.ref FROM note_refs la{d} \
                         WHERE la{d}.note_id IN \
                          (SELECT lb{d}.note_id FROM note_refs lb{d} WHERE lb{d}.ref = {p}))"
                    ));
                }
                (reaching, fragment)
            }
            Some(LinkTarget::Unreadable) | None => {
                return Err(QueryError::at(
                    QueryErrorKind::BadValue {
                        field: t.field.clone(),
                        value: text.to_string(),
                        expected: "a notes query in parentheses, a title, or a reference, \
                                   each with a `#heading` or `#^block` if wanted"
                            .into(),
                    },
                    t.value_span,
                ));
            }
        };
        let fragment = match fragment {
            None => String::new(),
            Some(Fragment::Heading(h)) => {
                let p = self.bind(Bind::Text(h));
                format!(
                    " AND l{d}.fragment_kind = 'heading' AND l{d}.fragment = {p} COLLATE NOCASE"
                )
            }
            Some(Fragment::Block(b)) => {
                let p = self.bind(Bind::Text(b));
                format!(" AND l{d}.fragment_kind = 'block' AND l{d}.fragment = {p}")
            }
        };
        let selects: Vec<String> = reaching
            .iter()
            .map(|r| format!("SELECT l{d}.from_note FROM note_links l{d} WHERE {r}{fragment}"))
            .collect();
        Ok(format!("{a}.id IN ({})", selects.join(" UNION ")))
    }

    /// `part-of` or `has-part`: items tied to the items a sub-query finds or a reference names.
    fn tie(&mut self, a: &str, t: &Term, d: usize, to: Tied<'_>) -> Result<String, QueryError> {
        // The columns of `item_relations` for this item, then for the other.
        let (ours, theirs) = if t.field == "part-of" {
            ("book_id", "other_id")
        } else {
            ("other_id", "book_id")
        };
        let other = match to {
            Tied::Query(q) => format!(
                "t{d}.{theirs} IN ({})",
                self.sub(Scope::Items, q, "{}.id", false)?
            ),
            Tied::Text(text) => {
                let reference = reference_of(text, RefKind::Item)
                    .ok_or_else(|| neither_query_nor_reference(t, text))?;
                self.named_by(&format!("t{d}"), theirs, RefKind::Item, reference)
            }
        };
        let stands = tie_stands(&format!("t{d}"), &format!("u{d}"));
        Ok(format!(
            "{a}.id IN (SELECT t{d}.{ours} FROM item_relations t{d} WHERE {stands} AND {other})"
        ))
    }

    fn citekey(&mut self, a: &str, v: &str, d: usize) -> String {
        let Some(key) = crate::citekey::normalise(v) else {
            return "0".into();
        };
        let p = self.bind(Bind::Text(key));
        format!(
            "{a}.id IN (SELECT k{d}.book_id FROM ({SHOWN_DETAILS}) k{d} \
             WHERE k{d}.field = 'citation-key' AND k{d}.value = {p} COLLATE NOCASE)"
        )
    }

    fn term(&mut self, scope: Scope, a: &str, t: &Term) -> Result<String, QueryError> {
        let def = fields::canonical(scope, &t.field).ok_or_else(|| {
            QueryError::at(
                QueryErrorKind::UnknownField {
                    field: t.field.clone(),
                },
                t.field_span,
            )
        })?;
        let wrong = || {
            QueryError::at(
                QueryErrorKind::BadValue {
                    field: t.field.clone(),
                    value: super::print::print(&Query {
                        root: Some(Node::new(NodeKind::Term(t.clone()))),
                    })
                    .split_once(':')
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_default(),
                    expected: super::parser::expected(def.shape),
                },
                t.value_span,
            )
        };
        if def.shape == Shape::Ref {
            return self.by_reference(scope, a, &t.value).ok_or_else(wrong);
        }
        let d = self.depth;
        match (&t.value, scope, t.field.as_str()) {
            (Value::Query(q), Scope::Items, "passage") => Ok(format!(
                "{a}.id IN ({})",
                self.sub(Scope::Passages, q, "{}.book_id", true)?
            )),
            (Value::Query(q), Scope::Items, "note") => Ok(format!(
                "{a}.id IN ({})",
                self.sub(Scope::Notes, q, "{}.book_id", false)?
            )),
            (Value::Query(q), Scope::Passages | Scope::Notes, "item") => Ok(format!(
                "{a}.book_id IN ({})",
                self.sub(Scope::Items, q, "{}.id", false)?
            )),
            (Value::Text(text), Scope::Passages | Scope::Notes, "item") => {
                reference_of(text, RefKind::Item)
                    .map(|r| self.named_by(a, "book_id", RefKind::Item, r))
                    .ok_or_else(|| neither_query_nor_reference(t, text))
            }
            (Value::Query(q), Scope::Items, "part-of" | "has-part") => {
                self.tie(a, t, d, Tied::Query(q))
            }
            (Value::Text(text), Scope::Items, "part-of" | "has-part") => {
                self.tie(a, t, d, Tied::Text(text))
            }
            (Value::Query(q), Scope::Passages, "cited-by") => Ok(format!(
                "{a}.id IN (SELECT c{d}.highlight_id FROM citations c{d} WHERE c{d}.note_id IN ({}))",
                self.sub(Scope::Notes, q, "{}.id", false)?
            )),
            (Value::Query(q), Scope::Notes, "cites") => Ok(format!(
                "{a}.id IN (SELECT c{d}.note_id FROM citations c{d} WHERE c{d}.highlight_id IN ({}))",
                self.sub(Scope::Passages, q, "{}.id", false)?
            )),
            (Value::Query(q), Scope::Notes, "links-to") => {
                let by_title = self.sub(Scope::Notes, q, "{}.id", false)?;
                let by_ref = self.sub(Scope::Notes, q, "{}.id", false)?;
                let by_note_ref = self.sub(Scope::Notes, q, "{}.id", false)?;
                Ok(format!(
                    "{a}.id IN (SELECT l{d}.from_note FROM note_links l{d} \
                     WHERE l{d}.to_note IN ({by_title}) \
                     UNION SELECT l{d}.from_note FROM note_links l{d} \
                     JOIN note_refs lr{d} ON lr{d}.ref = l{d}.target_ref \
                     WHERE l{d}.target_kind = 'note' AND lr{d}.note_id IN ({by_ref}) \
                     UNION SELECT l{d}.from_note FROM note_links l{d} \
                     JOIN note_refs ln{d} ON ln{d}.ref = l{d}.note_ref \
                     WHERE ln{d}.note_id IN ({by_note_ref}))"
                ))
            }
            (Value::Text(text), Scope::Notes, "links-to") => self.links_to(a, t, text),
            (Value::Query(q), _, "links-from") => {
                let from = self.sub(Scope::Notes, q, "{}.id", false)?;
                Ok(self.linked_from(scope, a, &from))
            }
            (Value::Text(text), _, "links-from") => {
                let from = self.named_note(t, text)?;
                Ok(self.linked_from(scope, a, &from))
            }
            (Value::Text(v), _, _) => self.text_term(scope, a, &t.field, v),
            (Value::Number(m), Scope::Items, "year") => self.number(&year_sql(a), m, t),
            (Value::Number(m), Scope::Passages, "page") => self.number(&format!("{a}.page"), m, t),
            (Value::Date(m), Scope::Items, "added") => self.date(&format!("{a}.created_at"), m, t),
            (Value::Date(m), Scope::Items, "removed") => {
                self.date(&format!("{a}.removed_at"), m, t)
            }
            (Value::Date(m), Scope::Items, "started") => {
                let span = self.date(&format!("r{d}.started_at"), m, t)?;
                Ok(format!(
                    "{a}.id IN (SELECT r{d}.book_id FROM readings r{d} WHERE {span})"
                ))
            }
            (Value::Date(m), Scope::Items, "finished") => {
                let span = self.date(&format!("r{d}.finished_at"), m, t)?;
                Ok(format!(
                    "{a}.id IN (SELECT r{d}.book_id FROM readings r{d} \
                     WHERE r{d}.status = 'finished' AND {span})"
                ))
            }
            (Value::Date(m), Scope::Passages, "marked") => self.marked(a, m, t),
            (Value::Date(m), Scope::Notes, "created") => {
                self.date(&format!("{a}.created_at"), m, t)
            }
            (Value::Date(m), Scope::Notes, "changed") => {
                self.date(&format!("{a}.last_modified"), m, t)
            }
            _ => Err(wrong()),
        }
    }

    fn text_term(
        &mut self,
        scope: Scope,
        a: &str,
        field: &str,
        v: &str,
    ) -> Result<String, QueryError> {
        let d = self.depth;
        let like = |c: &mut Compiler, col: String| {
            let p = c.bind(Bind::Text(format!("%{}%", like_escape(v))));
            format!("{col} LIKE {p} ESCAPE '\\'")
        };
        let equals = |c: &mut Compiler, col: String| {
            let p = c.bind(Bind::Text(v.to_string()));
            format!("{col} = {p}")
        };
        Ok(match (scope, field) {
            (Scope::Items, "kind") => equals(self, kind_sql(a)),
            (Scope::Notes, "kind") => equals(self, format!("{a}.kind")),
            (Scope::Items, "title") | (Scope::Notes, "title") => like(self, format!("{a}.title")),
            (Scope::Items, "author") => {
                // Within one name: a needle must not match the list's JSON punctuation.
                let p = self.bind(Bind::Text(format!("%{}%", like_escape(v))));
                format!(
                    "EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid({a}.authors) \
                     THEN {a}.authors ELSE '[]' END) WHERE value LIKE {p} ESCAPE '\\')"
                )
            }
            (Scope::Items, "series") => like(self, format!("{a}.series")),
            (Scope::Items, "publisher") => like(self, format!("{a}.publisher")),
            (Scope::Items, "tag") => {
                let p = self.bind(Bind::Text(v.to_string()));
                format!(
                    "{a}.id IN (SELECT t{d}.book_id FROM book_tags t{d} \
                     WHERE t{d}.tag = {p} COLLATE NOCASE)"
                )
            }
            (Scope::Items, "lang") => {
                let p = self.bind(Bind::Text(v.to_string()));
                let q = self.bind(Bind::Text(format!("{}-%", like_escape(v))));
                format!("({a}.language = {p} COLLATE NOCASE OR {a}.language LIKE {q} ESCAPE '\\')")
            }
            (Scope::Items, "isbn") => {
                let (thirteen, ten) = isbn_pair(v);
                let mut parts = Vec::new();
                if let Some(x) = thirteen {
                    let p = self.bind(Bind::Text(x));
                    parts.push(format!("{a}.isbn_13 = {p}"));
                }
                if let Some(x) = ten {
                    let p = self.bind(Bind::Text(x));
                    parts.push(format!("{a}.isbn_10 = {p}"));
                }
                if parts.is_empty() {
                    "0".into()
                } else {
                    format!("({})", parts.join(" OR "))
                }
            }
            (Scope::Items, "citekey") => self.citekey(a, v, d),
            (Scope::Items, scheme @ ("doi" | "arxiv" | "zotero")) => {
                let p = self.bind(Bind::Text(v.to_string()));
                format!(
                    "{a}.id IN (SELECT i{d}.book_id FROM item_identifiers i{d} \
                     WHERE i{d}.scheme = '{scheme}' AND i{d}.value = {p})"
                )
            }
            (Scope::Items, "list") => {
                let p = self.bind(Bind::Text(v.to_string()));
                format!(
                    "{a}.id IN (SELECT e{d}.book_id FROM book_list_entries e{d} \
                     JOIN book_lists l{d} ON l{d}.id = e{d}.list_id \
                     WHERE l{d}.name = {p} COLLATE NOCASE)"
                )
            }
            (Scope::Items, "state") => {
                if v == "unread" {
                    format!("{a}.id NOT IN (SELECT r{d}.book_id FROM readings r{d})")
                } else {
                    let p = self.bind(Bind::Text(v.to_string()));
                    format!("{} = {p}", state_sql(a, &format!("r{d}")))
                }
            }
            (Scope::Items, "copy") => {
                let c = format!("c{d}");
                if v == "none" {
                    format!(
                        "{a}.id NOT IN (SELECT {c}.book_id FROM copies {c} WHERE {})",
                        held(&c)
                    )
                } else {
                    let p = self.bind(Bind::Text(v.to_string()));
                    format!(
                        "{a}.id IN (SELECT {c}.book_id FROM copies {c} WHERE {c}.form = {p} AND {})",
                        held(&c)
                    )
                }
            }
            (Scope::Items, "has") => match v {
                "cover" => format!("{a}.cover_path IS NOT NULL"),
                "notes" => {
                    format!("{a}.id IN (SELECT book_id FROM notes WHERE book_id IS NOT NULL)")
                }
                "passages" => format!("{a}.id IN (SELECT book_id FROM highlights)"),
                _ => format!("{a}.id IN (SELECT book_id FROM book_files)"),
            },
            (Scope::Passages, "colour") => equals(self, format!("{a}.color")) + " COLLATE NOCASE",
            (Scope::Passages, "label") => {
                let p = self.bind(Bind::Text(v.trim().to_string()));
                format!("{a}.page_label = {p} COLLATE NOCASE")
            }
            (Scope::Passages, "mark") => equals(self, format!("{a}.mark")),
            (Scope::Passages, "origin") => {
                let p = self.bind(Bind::Text(v.to_string()));
                format!("replace({}, '_', '-') = {p}", origin_sql(a))
            }
            (Scope::Passages, "has") => match v {
                "note" => format!("trim(COALESCE({a}.origin_note, '')) <> ''"),
                "annotation" => format!("trim(COALESCE({a}.annotation, '')) <> ''"),
                _ => format!("{a}.id IN (SELECT highlight_id FROM citations)"),
            },
            (Scope::Notes, "has") => match v {
                "links" => format!("{a}.id IN (SELECT from_note FROM note_links)"),
                "backlinks" => linked_from_elsewhere(a),
                _ => format!("{a}.parts > 1"),
            },
            _ => unreachable!("every text field of every scope has an arm"),
        })
    }

    fn number(&mut self, col: &str, m: &Match<i64>, t: &Term) -> Result<String, QueryError> {
        Ok(match m {
            Match::Is(n) => {
                let p = self.bind(Bind::Int(*n));
                format!("{col} = {p}")
            }
            Match::Range(None, None) => format!("{col} IS NOT NULL"),
            Match::Range(lo, hi) => {
                if let (Some(lo), Some(hi)) = (lo, hi)
                    && lo > hi
                {
                    return Err(inverted(t));
                }
                let mut parts = Vec::new();
                if let Some(lo) = lo {
                    let p = self.bind(Bind::Int(*lo));
                    parts.push(format!("{col} >= {p}"));
                }
                if let Some(hi) = hi {
                    let p = self.bind(Bind::Int(*hi));
                    parts.push(format!("{col} <= {p}"));
                }
                parts.join(" AND ")
            }
            Match::Compare(cmp, n) => {
                let p = self.bind(Bind::Int(*n));
                format!("{col} {} {p}", cmp.as_str())
            }
        })
    }

    fn date(&mut self, col: &str, m: &Match<DateExpr>, t: &Term) -> Result<String, QueryError> {
        if matches!(m, Match::Range(None, None)) {
            return Ok(format!("{col} IS NOT NULL"));
        }
        let (lo, hi) = self.span(m, t)?;
        Ok(self.within(col, lo, hi))
    }

    /// `marked:`. A stamp on the reader's own clock is compared with the reader's days as it
    /// stands, an instant with the days shifted by the reader's zone. The outer range, wide enough
    /// for both, is on the expression `idx_highlights_marked` holds, so the index serves it.
    fn marked(&mut self, a: &str, m: &Match<DateExpr>, t: &Term) -> Result<String, QueryError> {
        let col = marked_sql(a);
        let shift = self.offset_s;
        if shift == 0 || matches!(m, Match::Range(None, None)) {
            return self.date(&col, m, t);
        }
        let (lo, hi) = self.span(m, t)?;
        let outer = self.within(
            &col,
            lo.map(|lo| lo.min(lo + shift)),
            hi.map(|hi| hi.max(hi + shift)),
        );
        let p = self.bind(Bind::Int(shift));
        let clock = format!(
            "{col} + CASE WHEN {} THEN 0 ELSE {p} END",
            marked_on_the_wall_sql(a)
        );
        let days = self.within(&clock, lo.map(|lo| lo + shift), hi.map(|hi| hi + shift));
        Ok(format!("{outer} AND {days}"))
    }

    /// The instants `m` begins at and ends before, each `None` where it is open.
    fn span(
        &self,
        m: &Match<DateExpr>,
        t: &Term,
    ) -> Result<(Option<i64>, Option<i64>), QueryError> {
        // `None`: a relative day while only checking, with no today to count it from.
        let span = |d: &DateExpr| -> Result<Option<(i64, i64)>, QueryError> {
            let today = match self.today {
                Some(today) => today,
                None if is_relative(d) => return Ok(None),
                None => Date::MIN,
            };
            bounds(d, today, self.offset_s).map(Some).ok_or_else(|| {
                QueryError::at(
                    QueryErrorKind::BadValue {
                        field: t.field.clone(),
                        value: super::dates::print_date(d),
                        expected: super::parser::expected(Shape::Date),
                    },
                    t.value_span,
                )
            })
        };
        Ok(match m {
            Match::Is(d) => {
                let b = span(d)?;
                (b.map(|(s, _)| s), b.map(|(_, e)| e))
            }
            Match::Range(a, b) => {
                let lo = a.as_ref().map(&span).transpose()?.flatten().map(|(s, _)| s);
                let hi = b.as_ref().map(&span).transpose()?.flatten().map(|(_, e)| e);
                if let (Some(lo), Some(hi)) = (lo, hi)
                    && lo >= hi
                {
                    return Err(inverted(t));
                }
                (lo, hi)
            }
            Match::Compare(cmp, d) => match span(d)? {
                None => (None, None),
                Some((s, e)) => match cmp {
                    Cmp::Gt => (Some(e), None),
                    Cmp::Ge => (Some(s), None),
                    Cmp::Lt => (None, Some(s)),
                    Cmp::Le => (None, Some(e)),
                },
            },
        })
    }

    /// `col` in `[lo, hi)`, an absent end open.
    fn within(&mut self, col: &str, lo: Option<i64>, hi: Option<i64>) -> String {
        let mut parts = Vec::new();
        if let Some(lo) = lo {
            let p = self.bind(Bind::Int(lo));
            parts.push(format!("{col} >= {p}"));
        }
        if let Some(hi) = hi {
            let p = self.bind(Bind::Int(hi));
            parts.push(format!("{col} < {p}"));
        }
        if parts.is_empty() {
            return "1".into();
        }
        parts.join(" AND ")
    }
}

fn is_relative(d: &DateExpr) -> bool {
    matches!(
        d,
        DateExpr::Today | DateExpr::Yesterday | DateExpr::Last(..)
    )
}

fn inverted(t: &Term) -> QueryError {
    QueryError::at(
        QueryErrorKind::InvertedRange {
            field: t.field.clone(),
        },
        t.value_span,
    )
}

/// Free text with no letter or digit finds nothing to match, so it is left out rather than
/// emptying the answer.
fn has_searchable(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

fn text_expr(s: &str, phrase: bool) -> Option<String> {
    if phrase { fts_phrase(s) } else { fts_query(s) }
}

/// The trigram expression for a needle long enough for the index.
fn trigram_expr(needle: &str) -> Option<String> {
    (needle.trim().chars().count() >= TRIGRAM)
        .then(|| fts_phrase(needle.trim()))
        .flatten()
}

/// The free-text atoms of the top level not under a negation, as full-text expressions.
fn positive_text(scope: Scope, n: &Node, out: &mut Vec<String>) {
    match &n.kind {
        NodeKind::And(items) | NodeKind::Or(items) => {
            for item in items {
                positive_text(scope, item, out);
            }
        }
        NodeKind::Word(w) | NodeKind::Phrase(w) if has_searchable(w) => {
            let phrase = matches!(n.kind, NodeKind::Phrase(_));
            let expr = match scope {
                Scope::Items => trigram_expr(if phrase { w } else { w.trim_end_matches('*') }),
                _ => text_expr(w, phrase),
            };
            out.extend(expr);
        }
        _ => {}
    }
}

/// Whether a passages query asks about items in Recently deleted, through an `item:(..)` that
/// names `removed`.
fn asks_for_removed_items(q: &Query) -> bool {
    q.any_node(&|n| match &n.kind {
        NodeKind::Term(Term {
            field,
            value: Value::Query(sub),
            ..
        }) if field == "item" => {
            sub.any_node(&|m| matches!(&m.kind, NodeKind::Term(t) if t.field == "removed"))
        }
        _ => false,
    })
}

/// Both forms of a normalised ISBN, as stored in `isbn_13` and `isbn_10`.
fn isbn_pair(isbn: &str) -> (Option<String>, Option<String>) {
    if isbn.len() == 10 {
        return (crate::book::isbn10_to_13(isbn), Some(isbn.to_string()));
    }
    let ten = isbn.strip_prefix("978").and_then(|body| {
        let body = body.get(..9)?;
        let mut sum = 0u32;
        for (i, c) in body.chars().enumerate() {
            sum += c.to_digit(10)? * (10 - i as u32);
        }
        let check = (11 - sum % 11) % 11;
        let check = if check == 10 {
            'X'
        } else {
            char::from_digit(check, 10)?
        };
        Some(format!("{body}{check}"))
    });
    (Some(isbn.to_string()), ten)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn compile(scope: Scope, text: &str) -> (Compiled, Vec<Bind>) {
        let q = super::super::parse(scope, text).unwrap();
        let mut c = Compiler::new(Some(date!(2026 - 12 - 04)), 0);
        let out = c.top(scope, &q).unwrap();
        (out, c.binds)
    }

    #[test]
    fn every_value_is_bound_and_none_is_spliced() {
        let hostile = r#"'); DROP TABLE books; -- %_* NEAR"#;
        let text = format!(
            "title:\"{h}\" author:\"{h}\" tag:\"{h}\" list:\"{h}\" \"{h}\"",
            h = hostile.replace('"', "\\\"")
        );
        let (c, binds) = compile(Scope::Items, &text);
        assert!(!c.predicate.contains("DROP"), "{}", c.predicate);
        assert!(
            binds
                .iter()
                .any(|b| matches!(b, Bind::Text(t) if t.contains("DROP")))
        );
    }

    #[test]
    fn a_negation_keeps_rows_whose_column_is_null() {
        let (c, _) = compile(Scope::Items, "-kind:poem");
        assert!(c.predicate.contains("IS NOT 1"), "{}", c.predicate);
    }

    #[test]
    fn relevance_ranks_by_the_free_text_that_is_not_negated() {
        let (c, _) = compile(Scope::Notes, "grief -joy kind:question \"moral stupidity\"");
        assert_eq!(
            c.relevance.as_deref(),
            Some(r#""grief" OR "moral stupidity""#)
        );
        let (c, _) = compile(Scope::Notes, "kind:question");
        assert_eq!(c.relevance, None);
        let (c, _) = compile(Scope::Items, "of middlemarch");
        assert_eq!(c.relevance.as_deref(), Some(r#""middlemarch""#));
    }

    #[test]
    fn isbns_match_in_both_forms() {
        assert_eq!(
            isbn_pair("9780141439549"),
            (Some("9780141439549".into()), Some("0141439548".into()))
        );
        assert_eq!(
            isbn_pair("0141439548"),
            (Some("9780141439549".into()), Some("0141439548".into()))
        );
    }
}
