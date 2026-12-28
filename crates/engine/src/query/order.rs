//! Sorts, and the cursor that pages through one: the last row's sort key, read back as "strictly
//! after this row". Every sort ends in the row's id, so the order is total and two rows that tie
//! on every other key still page apart.

use sha2::{Digest, Sha256};

use super::ast::Scope;
use super::compile::{Bind, Compiler, marked_sql, year_sql};
use super::error::{QueryError, QueryErrorKind};

/// How a page is ordered. Each scope takes some of these; [`QuerySort::Relevance`] is the
/// default when the query holds free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuerySort {
    /// Best full-text match first; without free text, the scope's default.
    Relevance,
    /// Items and notes: most recently changed first.
    Changed,
    /// Items by filing title, notes by title.
    Title,
    /// Items: furthest through first, unknown last.
    Progress,
    /// Items: by the first author's last name, authorless last.
    Author,
    /// Items: newest first, undated last.
    Year,
    /// Passages: most recently marked first.
    Marked,
    /// Passages: by their item's filing title, then page.
    Item,
    /// Passages: by page, unpaged last.
    Page,
    /// Notes: most recently created first.
    Created,
}

impl QuerySort {
    pub const ALL: [QuerySort; 10] = [
        QuerySort::Relevance,
        QuerySort::Changed,
        QuerySort::Title,
        QuerySort::Progress,
        QuerySort::Author,
        QuerySort::Year,
        QuerySort::Marked,
        QuerySort::Item,
        QuerySort::Page,
        QuerySort::Created,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            QuerySort::Relevance => "relevance",
            QuerySort::Changed => "changed",
            QuerySort::Title => "title",
            QuerySort::Progress => "progress",
            QuerySort::Author => "author",
            QuerySort::Year => "year",
            QuerySort::Marked => "marked",
            QuerySort::Item => "item",
            QuerySort::Page => "page",
            QuerySort::Created => "created",
        }
    }

    pub fn parse(word: &str) -> Option<QuerySort> {
        QuerySort::ALL.into_iter().find(|s| s.as_str() == word)
    }

    /// The sorts `scope` takes, its default (after relevance) first.
    pub fn of(scope: Scope) -> &'static [QuerySort] {
        match scope {
            Scope::Items => &[
                QuerySort::Relevance,
                QuerySort::Changed,
                QuerySort::Title,
                QuerySort::Progress,
                QuerySort::Author,
                QuerySort::Year,
            ],
            Scope::Passages => &[
                QuerySort::Relevance,
                QuerySort::Marked,
                QuerySort::Item,
                QuerySort::Page,
            ],
            Scope::Notes => &[
                QuerySort::Relevance,
                QuerySort::Changed,
                QuerySort::Created,
                QuerySort::Title,
            ],
        }
    }

    /// The order a query without free text, or without a sort, takes.
    pub fn default_for(scope: Scope) -> QuerySort {
        QuerySort::of(scope)[1]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyTy {
    Int,
    Real,
    Text,
}

/// One term of an `ORDER BY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Key {
    pub expr: String,
    pub desc: bool,
    /// `None` for a key that is never NULL; else whether NULLs sort last.
    pub nulls_last: Option<bool>,
    pub nocase: bool,
    pub ty: KeyTy,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum KeyValue {
    Int(i64),
    Real(f64),
    Text(String),
    Null,
}

fn key(expr: impl Into<String>, desc: bool, nulls_last: Option<bool>, ty: KeyTy) -> Key {
    Key {
        expr: expr.into(),
        desc,
        nulls_last,
        nocase: false,
        ty,
    }
}

fn nocase(mut k: Key) -> Key {
    k.nocase = true;
    k
}

/// The keys of `sort` in `scope`, ending in the id. `sort` is one the scope takes; relevance only
/// when the query has an expression to rank by (`ft.score`).
pub(crate) fn keys(scope: Scope, sort: QuerySort) -> Vec<Key> {
    use KeyTy::{Int, Real, Text};
    let a = Compiler::top_alias(scope);
    let id = |desc| key(format!("{a}.id"), desc, None, Int);
    let relevance = || vec![key("ft.score", false, Some(true), Real), id(false)];
    match (scope, sort) {
        (_, QuerySort::Relevance) => relevance(),
        (Scope::Items, QuerySort::Title) => vec![
            nocase(key(
                "COALESCE(books.sort_title, books.title)",
                false,
                None,
                Text,
            )),
            id(false),
        ],
        (Scope::Items, QuerySort::Progress) => vec![
            key(
                "CAST(cur.current_page AS REAL) / NULLIF(books.page_count, 0)",
                true,
                Some(true),
                Real,
            ),
            id(false),
        ],
        (Scope::Items, QuerySort::Author) => {
            vec![
                key("books.sort_author", false, Some(false), Text),
                id(false),
            ]
        }
        (Scope::Items, QuerySort::Year) => {
            vec![key(year_sql("books"), true, Some(true), Int), id(true)]
        }
        (Scope::Items | Scope::Notes, QuerySort::Changed) => {
            vec![key(format!("{a}.last_modified"), true, None, Int), id(true)]
        }
        (Scope::Passages, QuerySort::Marked) => {
            vec![key(marked_sql("h"), true, None, Int), id(true)]
        }
        (Scope::Passages, QuerySort::Item) => vec![
            nocase(key("COALESCE(pb.sort_title, pb.title)", false, None, Text)),
            key("pb.id", false, None, Int),
            key("h.page", false, Some(true), Int),
            id(false),
        ],
        (Scope::Passages, QuerySort::Page) => {
            vec![key("h.page", false, Some(true), Int), id(false)]
        }
        (Scope::Notes, QuerySort::Created) => {
            vec![key("n.created_at", true, None, Int), id(true)]
        }
        (Scope::Notes, QuerySort::Title) => {
            vec![nocase(key("n.title", false, None, Text)), id(false)]
        }
        _ => unreachable!("the caller checks the sort against QuerySort::of"),
    }
}

fn collated(k: &Key) -> String {
    if k.nocase {
        format!("{} COLLATE NOCASE", k.expr)
    } else {
        k.expr.clone()
    }
}

pub(crate) fn order_by(keys: &[Key]) -> String {
    keys.iter()
        .map(|k| {
            let dir = if k.desc { "DESC" } else { "ASC" };
            match k.nulls_last {
                None => format!("{} {dir}", collated(k)),
                Some(last) => format!(
                    "{} {dir} NULLS {}",
                    collated(k),
                    if last { "LAST" } else { "FIRST" }
                ),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn bind_value(c: &mut Compiler, v: &KeyValue) -> String {
    c.bind(match v {
        KeyValue::Int(i) => Bind::Int(*i),
        KeyValue::Real(r) => Bind::Real(*r),
        KeyValue::Text(t) => Bind::Text(t.clone()),
        KeyValue::Null => unreachable!("a NULL key is compared with IS NULL"),
    })
}

/// Rows strictly after the row whose keys were `values`, in the order of `keys`.
pub(crate) fn after(keys: &[Key], values: &[KeyValue], c: &mut Compiler) -> String {
    let uniform = keys
        .iter()
        .all(|k| k.nulls_last.is_none() && k.desc == keys[0].desc);
    if uniform {
        let cols: Vec<String> = keys.iter().map(collated).collect();
        let params: Vec<String> = values.iter().map(|v| bind_value(c, v)).collect();
        let op = if keys[0].desc { "<" } else { ">" };
        return format!("({}) {op} ({})", cols.join(", "), params.join(", "));
    }
    after_from(keys, values, c)
}

fn after_from(keys: &[Key], values: &[KeyValue], c: &mut Compiler) -> String {
    let (k, v) = (&keys[0], &values[0]);
    let strict = strictly_after(k, v, c);
    if keys.len() == 1 {
        return strict;
    }
    let same = match v {
        KeyValue::Null => format!("{} IS NULL", k.expr),
        v => format!("{} = {}", collated(k), bind_value(c, v)),
    };
    let rest = after_from(&keys[1..], &values[1..], c);
    format!("(({strict}) OR ({same} AND ({rest})))")
}

fn strictly_after(k: &Key, v: &KeyValue, c: &mut Compiler) -> String {
    let op = if k.desc { "<" } else { ">" };
    let col = collated(k);
    match (v, k.nulls_last) {
        (KeyValue::Null, Some(true)) => "0".into(),
        (KeyValue::Null, _) => format!("{} IS NOT NULL", k.expr),
        (v, Some(true)) => format!("({col} {op} {} OR {} IS NULL)", bind_value(c, v), k.expr),
        (v, _) => format!("{col} {op} {}", bind_value(c, v)),
    }
}

/// What a cursor is valid for: the scope, the canonical text and the sort it pages.
pub(crate) fn fingerprint(scope: Scope, canonical: &str, sort: QuerySort) -> String {
    let mut h = Sha256::new();
    for part in [scope.as_str(), sort.as_str(), canonical] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A real key is its bits in hex: a decimal can read back as the number beside it, and "strictly
/// after" that one repeats or skips a row. Version 1 wrote decimals.
const CURSOR_VERSION: i64 = 2;

fn real_text(r: f64) -> String {
    format!("{:016x}", r.to_bits())
}

fn real_of(text: &str) -> Option<f64> {
    if text.len() != 16 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = f64::from_bits(u64::from_str_radix(text, 16).ok()?);
    (!r.is_nan()).then_some(r)
}

pub(crate) fn encode_cursor(fingerprint: &str, values: &[KeyValue]) -> String {
    let keys: Vec<serde_json::Value> = values
        .iter()
        .map(|v| match v {
            KeyValue::Int(i) => serde_json::Value::from(*i),
            KeyValue::Real(r) => serde_json::Value::from(real_text(*r)),
            KeyValue::Text(t) => serde_json::Value::from(t.as_str()),
            KeyValue::Null => serde_json::Value::Null,
        })
        .collect();
    let json = serde_json::json!({ "v": CURSOR_VERSION, "q": fingerprint, "k": keys });
    base64url(json.to_string().as_bytes())
}

pub(crate) fn decode_cursor(
    cursor: &str,
    fingerprint: &str,
    keys: &[Key],
) -> Result<Vec<KeyValue>, QueryError> {
    let bad = || QueryError::request(QueryErrorKind::BadCursor);
    let bytes = unbase64url(cursor).ok_or_else(bad)?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    if json["v"] != CURSOR_VERSION || json["q"] != fingerprint {
        return Err(bad());
    }
    let values = json["k"].as_array().ok_or_else(bad)?;
    if values.len() != keys.len() {
        return Err(bad());
    }
    keys.iter()
        .zip(values)
        .map(|(k, v)| {
            if v.is_null() {
                return if k.nulls_last.is_some() {
                    Ok(KeyValue::Null)
                } else {
                    Err(bad())
                };
            }
            match k.ty {
                KeyTy::Int => v.as_i64().map(KeyValue::Int),
                KeyTy::Real => v.as_str().and_then(real_of).map(KeyValue::Real),
                KeyTy::Text => v.as_str().map(|s| KeyValue::Text(s.to_string())),
            }
            .ok_or_else(bad)
        })
        .collect()
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn unbase64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for chunk in text.as_bytes().chunks(4) {
        if chunk.len() < 2 {
            return None;
        }
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            let v = ALPHABET.iter().position(|a| a == c)? as u32;
            n |= v << (18 - 6 * i);
        }
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_round_trips_every_length() {
        for len in 0..40 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let text = base64url(&bytes);
            assert!(text.bytes().all(|b| ALPHABET.contains(&b)));
            assert_eq!(unbase64url(&text), Some(bytes));
        }
        assert_eq!(unbase64url("a"), None);
        assert_eq!(unbase64url("a=b="), None);
    }

    #[test]
    fn a_cursor_reads_back_only_for_its_own_query() {
        let keys = keys(Scope::Items, QuerySort::Progress);
        let values = vec![KeyValue::Real(0.25), KeyValue::Int(7)];
        let fp = fingerprint(Scope::Items, "kind:paper", QuerySort::Progress);
        let c = encode_cursor(&fp, &values);
        assert_eq!(decode_cursor(&c, &fp, &keys), Ok(values));
        let other = fingerprint(Scope::Items, "kind:book", QuerySort::Progress);
        assert!(decode_cursor(&c, &other, &keys).is_err());
        assert!(decode_cursor("not a cursor", &fp, &keys).is_err());
        let null = encode_cursor(&fp, &[KeyValue::Null, KeyValue::Int(7)]);
        assert_eq!(
            decode_cursor(&null, &fp, &keys),
            Ok(vec![KeyValue::Null, KeyValue::Int(7)])
        );
    }

    #[test]
    fn a_real_key_reads_back_bit_for_bit() {
        let keys = keys(Scope::Items, QuerySort::Progress);
        let mut reals = vec![0.0, -0.0, f64::MIN_POSITIVE, 5e-324, f64::MAX, -7.25e-6];
        for q in 1..200u32 {
            for p in 1..=q {
                let r = f64::from(p) / f64::from(q);
                reals.extend([r, r.next_up(), r.next_down()]);
            }
        }
        for r in reals {
            let c = encode_cursor("q", &[KeyValue::Real(r), KeyValue::Int(7)]);
            let Ok(back) = decode_cursor(&c, "q", &keys) else {
                panic!("{r:?} is refused")
            };
            let KeyValue::Real(b) = back[0] else {
                panic!("{:?}", back[0])
            };
            assert_eq!(b.to_bits(), r.to_bits(), "{r:?} came back as {b:?}");
        }
    }

    #[test]
    fn a_cursor_of_another_form_is_refused() {
        let keys = keys(Scope::Items, QuerySort::Progress);
        for json in [
            r#"{"v":1,"q":"q","k":[0.25,7]}"#,
            r#"{"v":1,"q":"q","k":["3fd0000000000000",7]}"#,
            r#"{"v":2,"q":"q","k":[0.25,7]}"#,
            r#"{"v":2,"q":"q","k":["0.25",7]}"#,
            r#"{"v":2,"q":"q","k":["+fd0000000000000",7]}"#,
            r#"{"v":2,"q":"q","k":["7ff8000000000000",7]}"#,
        ] {
            assert_eq!(
                decode_cursor(&base64url(json.as_bytes()), "q", &keys),
                Err(QueryError::request(QueryErrorKind::BadCursor)),
                "{json}"
            );
        }
        let good = r#"{"v":2,"q":"q","k":["3fd0000000000000",7]}"#;
        assert_eq!(
            decode_cursor(&base64url(good.as_bytes()), "q", &keys),
            Ok(vec![KeyValue::Real(0.25), KeyValue::Int(7)])
        );
    }

    #[test]
    fn every_sort_of_every_scope_ends_in_the_id() {
        for scope in Scope::ALL {
            for sort in QuerySort::of(scope) {
                let ks = keys(scope, *sort);
                let a = Compiler::top_alias(scope);
                assert_eq!(
                    ks.last().unwrap().expr,
                    format!("{a}.id"),
                    "{scope} {sort:?}"
                );
            }
        }
    }

    #[test]
    fn the_item_sorts_order_as_the_library_list_does() {
        // `Year` files by the year the `year:` field matches, not the edition's.
        assert_eq!(
            order_by(&keys(Scope::Items, QuerySort::Changed)),
            "books.last_modified DESC, books.id DESC"
        );
        assert_eq!(
            order_by(&keys(Scope::Items, QuerySort::Title)),
            "COALESCE(books.sort_title, books.title) COLLATE NOCASE ASC, books.id ASC"
        );
        assert_eq!(
            order_by(&keys(Scope::Items, QuerySort::Progress)),
            "CAST(cur.current_page AS REAL) / NULLIF(books.page_count, 0) DESC NULLS LAST, \
             books.id ASC"
        );
        assert_eq!(
            order_by(&keys(Scope::Items, QuerySort::Author)),
            "books.sort_author ASC NULLS FIRST, books.id ASC"
        );
    }
}
