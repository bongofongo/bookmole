//! Ties between two items (`item_relations`). The one read is `part-of`: a chapter of an edited
//! volume, a paper of an issue or proceedings, a poem of a collection.
//!
//! Each source states its own row for a pair, so no source's statement overwrites another's on
//! any device. What is shown of a pair is the reader's row; where the reader has said nothing,
//! a provider's, in the order of `PRECEDENCE`. A tie the reader removes gets a row of theirs
//! under `not-part-of`, which hides every provider's row for the pair, stated before or after,
//! and never the reader's own.
//!
//! The reader's word also stands over a provider's tie that would close a ring with the reader's
//! ties: the provider's row is kept as stated and not shown.
//!
//! The table cannot hold what the engine promises of parts, since two devices write it apart: no
//! item is a part of itself, and no walk from a part to its wholes comes back round. Writes
//! refuse both; reads never follow a tie twice.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;

use sqlx::{Row, SqliteConnection};

use super::begin;
use super::field_provenance::USER;
use super::{Source, Storage, now_unix, present_sql};
use crate::error::{EngineError, Result};

/// `book_id` is a part of `other_id`.
pub const PART_OF: &str = "part-of";
/// The reader says `book_id` is not a part of `other_id`, whatever a provider states.
pub const NOT_PART_OF: &str = "not-part-of";
/// The longest locator accepted, in bytes.
pub const MAX_LOCATOR_LEN: usize = 128;
/// The most items a walk up from a part visits before it gives up.
const MAX_WALK: usize = 4096;

/// One end of a tie between a part and a whole: the item at the other end, and what the tie says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemPart {
    /// The part where wholes' parts were asked for, the whole where a part's wholes were.
    pub book_id: i64,
    /// The part's place among the whole's parts, where a source gave one.
    pub position: Option<i64>,
    /// Where in the whole the part sits, as printed.
    pub locator: Option<String>,
    /// Who said so. Text, since a newer build may write a source this one does not name.
    pub source: String,
    /// Unix seconds, when this source first said so.
    pub created_at: i64,
}

/// A provider's tie that is not shown, since it closes a ring with the reader's ties, and that a
/// tie the reader asked for would close a ring through. Nothing lists it; where `alone`, the
/// reader taking it back lets the asked tie be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenTie {
    /// The part, as the provider states it.
    pub part: i64,
    /// Its title, or `untitled`.
    pub part_title: String,
    /// The whole, as the provider states it.
    pub whole: i64,
    /// Its title, or `untitled`.
    pub whole_title: String,
    /// The provider whose statement it is: of several, the one first in `PRECEDENCE`.
    pub provider: String,
    /// Whether taking this tie back is enough by itself, nothing else changing meanwhile. Where
    /// no one hidden tie is, this is one of those in the way.
    pub alone: bool,
}

impl fmt::Display for HiddenTie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let then = if self.alone {
            "Taking that tie back lets this one be made"
        } else {
            "Other ties that are not shown stand in the way too, so taking that one back is not \
             enough by itself"
        };
        write!(
            f,
            "that would close a ring through a tie {} states, which is not shown: book id {} \
             ({}) as a part of book id {} ({}). {then}",
            self.provider, self.part, self.part_title, self.whole, self.whole_title
        )
    }
}

fn clean_locator(locator: Option<&str>) -> Result<Option<&str>> {
    let Some(locator) = locator.map(str::trim).filter(|l| !l.is_empty()) else {
        return Ok(None);
    };
    if locator.len() > MAX_LOCATOR_LEN {
        return Err(EngineError::InvalidInput(format!(
            "a locator is at most {MAX_LOCATOR_LEN} bytes"
        )));
    }
    if locator.chars().any(char::is_control) {
        return Err(EngineError::InvalidInput(
            "a locator holds no control characters".into(),
        ));
    }
    Ok(Some(locator))
}

/// Whether the row `r` says its pair is tied: a `part-of` row of the reader's, or of a provider
/// the reader has not taken back.
const STANDS: &str = "r.relation = 'part-of'
    AND (r.source = 'user' OR NOT EXISTS (
        SELECT 1 FROM item_relations d
         WHERE d.book_id = r.book_id AND d.other_id = r.other_id
           AND d.relation = 'not-part-of' AND d.source = 'user'))";

/// The standing ties from an item above `?1` (`?1` too) to one below `?2` (`?2` too), at most
/// `?3` of each, ordered by pair and then as [`shown`] ranks them.
fn on_the_way_sql() -> String {
    format!(
        "WITH RECURSIVE
           above(id) AS (
             SELECT ?1
             UNION
             SELECT r.other_id FROM item_relations r JOIN above ON r.book_id = above.id
              WHERE {STANDS}
             LIMIT ?3),
           below(id) AS (
             SELECT ?2
             UNION
             -- Named, or SQLite may build an index of its own at every step of the walk down:
             -- seconds on a long chain.
             SELECT r.book_id FROM item_relations r INDEXED BY idx_item_relations_other
               JOIN below ON r.other_id = below.id
              WHERE {STANDS}
             LIMIT ?3)
         SELECT r.book_id, r.other_id, r.source FROM item_relations r
          WHERE r.book_id IN (SELECT id FROM above)
            -- The `+` keeps SQLite from probing the key for every pair of an item above and one
            -- below: seconds on a long chain, inside the write's transaction.
            AND +r.other_id IN (SELECT id FROM below)
            AND {STANDS}
          ORDER BY r.book_id, r.other_id, {}, r.source
          LIMIT ?3",
        rank("r.source")
    )
}

/// Whose statement of a pair shows where several state it: the reader's, then the reader's own
/// library kept elsewhere, then a public registry, then any other source by its name. Every
/// device orders alike.
const PRECEDENCE: [&str; 3] = [USER, "zotero", "crossref"];

/// Where the source in `column` stands in `PRECEDENCE`, as SQL.
fn rank(column: &str) -> String {
    let mut sql = format!("CASE {column}");
    for (i, source) in PRECEDENCE.iter().enumerate() {
        sql.push_str(&format!(" WHEN '{source}' THEN {i}"));
    }
    sql.push_str(&format!(" ELSE {} END", PRECEDENCE.len()));
    sql
}

/// Whether the row `r` is the one shown of its pair: it stands, ties two items, and no other
/// source's row for the pair comes before it in `PRECEDENCE`.
fn shown() -> String {
    let (o, r) = (rank("o.source"), rank("r.source"));
    format!(
        "{STANDS} AND r.book_id != r.other_id
         AND NOT EXISTS (
            SELECT 1 FROM item_relations o
             WHERE o.book_id = r.book_id AND o.other_id = r.other_id AND o.relation = r.relation
               AND o.source != r.source
               AND ({o} < {r} OR ({o} = {r} AND o.source < r.source)))"
    )
}

/// The value of a lower-case roman numeral written the usual way, as front matter is numbered.
fn roman(text: &str) -> Option<u32> {
    let digit = |c| {
        Some(match c {
            'i' => 1,
            'v' => 5,
            'x' => 10,
            'l' => 50,
            'c' => 100,
            'd' => 500,
            'm' => 1000,
            _ => return None,
        })
    };
    let values: Vec<u32> = text.chars().map(digit).collect::<Option<_>>()?;
    let mut total = 0;
    for (i, v) in values.iter().enumerate() {
        if values.get(i + 1).is_some_and(|next| next > v) {
            total -= *v as i64;
        } else {
            total += *v as i64;
        }
    }
    let total = u32::try_from(total).ok().filter(|t| *t > 0)?;
    // Only the usual spelling counts: `iiii` and `vx` are words, not numbers.
    let mut usual = String::new();
    let mut left = total;
    for (value, letters) in [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ] {
        while left >= value {
            usual.push_str(letters);
            left -= value;
        }
    }
    (usual == text).then_some(total)
}

/// Where a locator sorts: roman front matter by its number, then pages by theirs, then any other
/// text (an article number, a section letter) as text. Only what stands before a range's dash is
/// read.
fn locator_key(locator: &str) -> (u8, u64, String) {
    let first = locator
        .split(|c: char| c == '-' || c == '\u{2013}' || c == '\u{2014}' || c.is_whitespace())
        .next()
        .unwrap_or("");
    if let Some(n) = roman(first) {
        return (0, u64::from(n), String::new());
    }
    if !first.is_empty()
        && first.bytes().all(|b| b.is_ascii_digit())
        && let Ok(n) = first.parse::<u64>()
    {
        return (1, n, String::new());
    }
    (2, 0, locator.to_lowercase())
}

/// A tie as read, with what orders it. Every value here is the same on every device.
struct Listed {
    part: ItemPart,
    title: String,
    /// The end's id in sync, looked up only where everything else is equal.
    gid: Option<String>,
}

impl Listed {
    fn read(r: &sqlx::sqlite::SqliteRow) -> Result<Listed> {
        Ok(Listed {
            part: ItemPart {
                book_id: r.try_get("end")?,
                position: r.try_get("position")?,
                locator: r.try_get("locator")?,
                source: r.try_get("source")?,
                created_at: r.try_get("created_at")?,
            },
            title: r
                .try_get::<Option<String>, _>("title")?
                .unwrap_or_default()
                .to_lowercase(),
            gid: None,
        })
    }

    /// By position where one was given, then by where the locator sorts, then by title and by
    /// when the tie was first said.
    fn by_place(&self, other: &Listed) -> Ordering {
        let place = |l: &Listed| {
            (
                l.part.position.is_none(),
                l.part.position,
                l.part.locator.is_none(),
                l.part.locator.as_deref().map(locator_key),
            )
        };
        place(self)
            .cmp(&place(other))
            .then_with(|| self.by_title(other))
    }

    fn by_title(&self, other: &Listed) -> Ordering {
        self.title
            .cmp(&other.title)
            .then(self.part.created_at.cmp(&other.part.created_at))
    }
}

/// Sorts `rows` by `order`, and those it leaves equal by their ids in sync, which every device
/// holds alike. A library that does not sync has one device to agree with.
async fn in_order(
    conn: &mut SqliteConnection,
    mut rows: Vec<Listed>,
    order: fn(&Listed, &Listed) -> Ordering,
) -> Result<Vec<ItemPart>> {
    rows.sort_by(order);
    let mut groups = Vec::new();
    let mut at = 0;
    while at < rows.len() {
        let mut end = at + 1;
        while end < rows.len() && order(&rows[at], &rows[end]) == Ordering::Equal {
            end += 1;
        }
        if end - at > 1 {
            groups.push(at..end);
        }
        at = end;
    }
    if groups.is_empty() {
        return Ok(rows.into_iter().map(|l| l.part).collect());
    }
    let ids: Vec<i64> = groups
        .iter()
        .flat_map(|g| rows[g.clone()].iter().map(|l| l.part.book_id))
        .collect();
    let mut gids = crate::sync::book_gids(&mut *conn, &ids).await?;
    for group in groups {
        for row in &mut rows[group.clone()] {
            row.gid = gids.remove(&row.part.book_id);
        }
        rows[group].sort_by(|a, b| a.gid.cmp(&b.gid));
    }
    Ok(rows.into_iter().map(|l| l.part).collect())
}

/// What a walk up from a part found.
enum Walk {
    Reaches,
    Apart,
    /// More than [`MAX_WALK`] items were met, so nothing is known.
    TooFar,
}

/// Which way a walk goes: up to the items an item is a part of, or down to its parts.
#[derive(Debug, Clone, Copy)]
enum Way {
    Up,
    Down,
}

/// Which ties a walk follows.
#[derive(Debug, Clone, Copy)]
enum Ties {
    /// Every tie that stands: the reader's, and those of providers the reader has not taken back.
    Standing,
    /// Those of providers alone.
    Providers,
}

impl Storage {
    /// Those of `ids` that some tie names as a part of another item.
    pub(crate) async fn parts_among(&self, ids: &[i64]) -> Result<std::collections::HashSet<i64>> {
        let mut out = std::collections::HashSet::new();
        for chunk in ids.chunks(super::IDS_PER_QUERY) {
            let found: Vec<i64> = sqlx::query_scalar(
                "SELECT DISTINCT book_id FROM item_relations
                  WHERE relation = 'part-of' AND book_id IN (SELECT value FROM json_each(?))",
            )
            .bind(serde_json::to_string(chunk)?)
            .fetch_all(self.pool())
            .await?;
            out.extend(found);
        }
        Ok(out)
    }

    /// `source` says `part` is a part of `whole`, at `position` among its parts and at `locator`
    /// in it, where known: its own statement, beside any other source's. Said by the reader, it
    /// also ends the reader's taking back of the tie. Returns whether anything was written;
    /// saying again what the source already says writes nothing.
    ///
    /// Refuses an item as a part of itself, and a new tie that would make `whole` a part,
    /// however far down, of `part`. A pair already shown is not walked, so what is said of it
    /// can be changed even inside a ring that arrived from two devices.
    ///
    /// A provider's statement is refused only where providers' ties alone would make `whole` a
    /// part of `part`, and a provider's run skips that statement and goes on. Where the ring
    /// would pass through the reader's ties, or the reader took the pair back, the statement is
    /// written as stated and not shown.
    pub async fn set_part_of(
        &self,
        part: i64,
        whole: i64,
        position: Option<i64>,
        locator: Option<&str>,
        source: Source,
    ) -> Result<bool> {
        let locator = clean_locator(locator)?;
        if position.is_some_and(|p| p < 0) {
            return Err(EngineError::InvalidInput("a position is 0 or more".into()));
        }
        if part == whole {
            return Err(EngineError::InvalidInput(
                "an item is not a part of itself".into(),
            ));
        }
        let mut tx = begin::write(self.pool()).await?;
        for id in [part, whole] {
            let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM books WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
            if exists.is_none() {
                return Err(EngineError::NotFound(format!("book id {id}")));
            }
        }
        let said: Vec<(String, String)> = sqlx::query_as(
            "SELECT relation, source FROM item_relations WHERE book_id = ? AND other_id = ?",
        )
        .bind(part)
        .bind(whole)
        .fetch_all(&mut *tx)
        .await?;
        let has = |relation: &str, readers: bool| {
            said.iter()
                .any(|(r, s)| r == relation && (s == USER) == readers)
        };
        let by_reader = source.as_str() == USER;
        let taken_back = has(NOT_PART_OF, true);
        let walk = if by_reader {
            let shown = has(PART_OF, true)
                || (has(PART_OF, false)
                    && !taken_back
                    && closing(&mut tx, whole, &[part]).await?.is_empty());
            !shown
        } else {
            !(has(PART_OF, false) || taken_back)
        };
        if walk {
            let ring = || {
                EngineError::InvalidInput(
                    "that would make each of the two a part of the other".into(),
                )
            };
            let far = || {
                EngineError::InvalidInput(format!(
                    "the second item is a part of more than {MAX_WALK} items, one inside \
                     another, which is further than a new part is checked"
                ))
            };
            match reaches(&mut tx, whole, part, Ties::Standing).await? {
                Walk::Apart => {}
                Walk::TooFar => return Err(far()),
                Walk::Reaches if by_reader => {
                    return Err(match in_the_way(&mut tx, whole, part).await? {
                        Some(tie) => EngineError::TiedThroughHidden(tie),
                        None => ring(),
                    });
                }
                Walk::Reaches => match reaches(&mut tx, whole, part, Ties::Providers).await? {
                    Walk::Apart => {}
                    Walk::Reaches => return Err(ring()),
                    Walk::TooFar => return Err(far()),
                },
            }
        }
        let mut written = 0;
        if by_reader {
            written += sqlx::query(
                "DELETE FROM item_relations
                  WHERE book_id = ? AND relation = ? AND other_id = ? AND source = ?",
            )
            .bind(part)
            .bind(NOT_PART_OF)
            .bind(whole)
            .bind(USER)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        written += sqlx::query(
            "INSERT INTO item_relations
                 (book_id, relation, other_id, position, locator, source, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (book_id, relation, other_id, source) DO UPDATE
                SET position = excluded.position, locator = excluded.locator
              WHERE item_relations.position IS NOT excluded.position
                 OR item_relations.locator IS NOT excluded.locator",
        )
        .bind(part)
        .bind(PART_OF)
        .bind(whole)
        .bind(position)
        .bind(locator)
        .bind(source.as_str())
        .bind(now_unix())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(written > 0)
    }

    /// The reader says `part` is not a part of `whole`. Their own tie is removed, and a row of
    /// theirs under `not-part-of` is written whoever stated the tie, or if nobody did: a tie a
    /// provider states, now or later, here or on another device, stays as that provider's and is
    /// hidden by it, so the provider saying it changes nothing. Returns whether `part` was shown
    /// as a part of `whole`.
    pub async fn remove_part_of(&self, part: i64, whole: i64) -> Result<bool> {
        let mut tx = begin::write(self.pool()).await?;
        let shown: Option<i64> = sqlx::query_scalar(&format!(
            "SELECT 1 FROM item_relations r WHERE r.book_id = ? AND r.other_id = ? AND {}",
            shown()
        ))
        .bind(part)
        .bind(whole)
        .fetch_optional(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM item_relations
              WHERE book_id = ? AND relation = ? AND other_id = ? AND source = ?",
        )
        .bind(part)
        .bind(PART_OF)
        .bind(whole)
        .bind(USER)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5
              WHERE ?1 != ?3
                AND EXISTS (SELECT 1 FROM books WHERE id = ?1)
                AND EXISTS (SELECT 1 FROM books WHERE id = ?3)
             ON CONFLICT (book_id, relation, other_id, source) DO NOTHING",
        )
        .bind(part)
        .bind(NOT_PART_OF)
        .bind(whole)
        .bind(USER)
        .bind(now_unix())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(shown.is_some())
    }

    /// The parts of `whole` not in Recently deleted, in an order every device agrees on: by
    /// position where one was given, then by locator (roman front matter, then pages by number,
    /// then other text), then by title.
    pub async fn parts_of(&self, whole: i64) -> Result<Vec<ItemPart>> {
        let mut conn = self.pool().acquire().await?;
        let rows = sqlx::query(&format!(
            "SELECT r.book_id AS end, r.position, r.locator, r.source, r.created_at, b.title
               FROM item_relations r JOIN books b ON b.id = r.book_id
              WHERE r.other_id = ? AND {} AND {}",
            shown(),
            present_sql("b.id")
        ))
        .bind(whole)
        .fetch_all(&mut *conn)
        .await?;
        let mut rows: Vec<Listed> = rows.iter().map(Listed::read).collect::<Result<_>>()?;
        let theirs: Vec<i64> = rows
            .iter()
            .filter(|l| l.part.source != USER)
            .map(|l| l.part.book_id)
            .collect();
        if !theirs.is_empty() {
            let closing = closing(&mut conn, whole, &theirs).await?;
            rows.retain(|l| l.part.source == USER || !closing.contains(&l.part.book_id));
        }
        in_order(&mut conn, rows, Listed::by_place).await
    }

    /// The items `part` is a part of, not in Recently deleted, by title.
    pub async fn wholes_of(&self, part: i64) -> Result<Vec<ItemPart>> {
        let mut conn = self.pool().acquire().await?;
        let rows = sqlx::query(&format!(
            "SELECT r.other_id AS end, r.position, r.locator, r.source, r.created_at, b.title
               FROM item_relations r JOIN books b ON b.id = r.other_id
              WHERE r.book_id = ? AND {} AND {}",
            shown(),
            present_sql("b.id")
        ))
        .bind(part)
        .fetch_all(&mut *conn)
        .await?;
        let mut kept = Vec::with_capacity(rows.len());
        for row in &rows {
            let row = Listed::read(row)?;
            if row.part.source == USER
                || closing(&mut conn, row.part.book_id, &[part])
                    .await?
                    .is_empty()
            {
                kept.push(row);
            }
        }
        in_order(&mut conn, kept, Listed::by_title).await
    }
}

/// The items met walking `way` from `from`, `from` among them, each once however the ties run;
/// `None` where that is more than [`MAX_WALK`]. Which items are met, and whether there are too
/// many, is the same on every device that holds the same rows.
async fn walked(
    conn: &mut SqliteConnection,
    from: i64,
    way: Way,
    ties: Ties,
) -> Result<Option<HashSet<i64>>> {
    let (near, far) = match way {
        Way::Up => ("book_id", "other_id"),
        Way::Down => ("other_id", "book_id"),
    };
    let whose = match ties {
        Ties::Standing => "",
        Ties::Providers => "AND r.source != 'user'",
    };
    let met: Vec<i64> = sqlx::query_scalar(&format!(
        "WITH RECURSIVE met(id) AS (
             SELECT ?1
             UNION
             SELECT r.{far} FROM item_relations r JOIN met ON r.{near} = met.id
              WHERE {STANDS} {whose}
             LIMIT ?2)
         SELECT id FROM met"
    ))
    .bind(from)
    .bind(MAX_WALK as i64 + 1)
    .fetch_all(conn)
    .await?;
    Ok((met.len() <= MAX_WALK).then(|| met.into_iter().collect()))
}

/// Whether a walk from `from` up through the items it is a part of comes to `to`. Ties the
/// reader took back are not walked.
async fn reaches(conn: &mut SqliteConnection, from: i64, to: i64, ties: Ties) -> Result<Walk> {
    Ok(match walked(conn, from, Way::Up, ties).await? {
        None => Walk::TooFar,
        Some(met) if met.contains(&to) => Walk::Reaches,
        Some(_) => Walk::Apart,
    })
}

/// Of `parts`, those whose providers' tie to `whole` closes a ring with the reader's ties: a walk
/// up from `whole` comes to the part, and not through providers' ties alone. The reader's word
/// stands over such a tie, so it is kept and not shown. A ring among providers' ties alone,
/// refused where it is written, shows where it arrives; so does any tie where the walk meets more
/// than [`MAX_WALK`] items.
async fn closing(conn: &mut SqliteConnection, whole: i64, parts: &[i64]) -> Result<HashSet<i64>> {
    let Some(met) = walked(conn, whole, Way::Up, Ties::Standing).await? else {
        return Ok(HashSet::new());
    };
    let ringed: Vec<i64> = parts.iter().copied().filter(|p| met.contains(p)).collect();
    if ringed.is_empty() {
        return Ok(HashSet::new());
    }
    let Some(by_providers) = walked(conn, whole, Way::Up, Ties::Providers).await? else {
        return Ok(HashSet::new());
    };
    Ok(ringed
        .into_iter()
        .filter(|p| !by_providers.contains(p))
        .collect())
}

/// A tie on the ways up from one item to another.
struct OnTheWay {
    part: i64,
    whole: i64,
    /// `None` where the reader states it, else the provider first in `PRECEDENCE` of those that do.
    provider: Option<String>,
    hidden: bool,
}

/// Whether `ties`, but those `left_out`, lead up from `from` to `to`. `by_part` holds the index
/// of each tie under its part.
fn leads(
    ties: &[OnTheWay],
    by_part: &HashMap<i64, Vec<usize>>,
    from: i64,
    to: i64,
    left_out: impl Fn(usize) -> bool,
) -> bool {
    let mut seen = HashSet::from([from]);
    let mut next = vec![from];
    while let Some(at) = next.pop() {
        for &i in by_part.get(&at).map(Vec::as_slice).unwrap_or_default() {
            let whole = ties[i].whole;
            if !left_out(i) && seen.insert(whole) {
                if whole == to {
                    return true;
                }
                next.push(whole);
            }
        }
    }
    false
}

/// Where the ties that stand lead up from `from` to `to` and those shown do not by themselves,
/// a provider's tie on the way that is not shown: one whose taking back alone leaves no way, where
/// one does, else the first. `None` where the shown ties lead there, or the ways are more than
/// [`MAX_WALK`] items or ties.
async fn in_the_way(conn: &mut SqliteConnection, from: i64, to: i64) -> Result<Option<HiddenTie>> {
    if walked(conn, from, Way::Up, Ties::Standing).await?.is_none()
        || walked(conn, to, Way::Down, Ties::Standing).await?.is_none()
    {
        return Ok(None);
    }
    // Every way up from `from` to `to` is made of ties from an item above `from` to one below `to`.
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(&on_the_way_sql())
        .bind(from)
        .bind(to)
        .bind(MAX_WALK as i64 + 1)
        .fetch_all(&mut *conn)
        .await?;
    if rows.len() > MAX_WALK {
        return Ok(None);
    }
    let mut ties: Vec<OnTheWay> = Vec::new();
    for (part, whole, source) in rows {
        if ties
            .last()
            .is_some_and(|t| (t.part, t.whole) == (part, whole))
        {
            continue;
        }
        ties.push(OnTheWay {
            part,
            whole,
            provider: (source != USER).then_some(source),
            hidden: false,
        });
    }
    let mut theirs: HashMap<i64, Vec<i64>> = HashMap::new();
    for tie in ties.iter().filter(|t| t.provider.is_some()) {
        theirs.entry(tie.whole).or_default().push(tie.part);
    }
    let mut hidden: HashSet<(i64, i64)> = HashSet::new();
    for (whole, parts) in theirs {
        hidden.extend(
            closing(conn, whole, &parts)
                .await?
                .into_iter()
                .map(|part| (part, whole)),
        );
    }
    let mut by_part: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, tie) in ties.iter_mut().enumerate() {
        tie.hidden = tie.provider.is_some() && hidden.contains(&(tie.part, tie.whole));
        by_part.entry(tie.part).or_default().push(i);
    }
    if leads(&ties, &by_part, from, to, |i| ties[i].hidden) {
        return Ok(None);
    }
    let in_the_way: Vec<usize> = (0..ties.len()).filter(|&i| ties[i].hidden).collect();
    let alone = in_the_way
        .iter()
        .copied()
        .find(|&i| !leads(&ties, &by_part, from, to, |j| j == i));
    let Some(tie) = alone.or(in_the_way.first().copied()).map(|i| &ties[i]) else {
        return Ok(None);
    };
    let Some(provider) = tie.provider.clone() else {
        return Ok(None);
    };
    Ok(Some(HiddenTie {
        part: tie.part,
        part_title: title_of(conn, tie.part).await?,
        whole: tie.whole,
        whole_title: title_of(conn, tie.whole).await?,
        provider,
        alone: alone.is_some(),
    }))
}

async fn title_of(conn: &mut SqliteConnection, id: i64) -> Result<String> {
    let title: Option<Option<String>> = sqlx::query_scalar("SELECT title FROM books WHERE id = ?")
        .bind(id)
        .fetch_optional(conn)
        .await?;
    Ok(title.flatten().unwrap_or_else(|| "untitled".to_owned()))
}

/// Removes every tie of an item to itself. A fold makes one of a tie between the two items it
/// joins, here or where the fold arrives while another device was writing the tie.
pub(crate) async fn drop_self_ties(conn: &mut SqliteConnection) -> Result<u64> {
    Ok(
        sqlx::query("DELETE FROM item_relations WHERE book_id = other_id")
            .execute(conn)
            .await?
            .rows_affected(),
    )
}

/// A fold of `goes` into `stays` moves the ties of `goes`, before `goes` is deleted. A tie
/// between the two is dropped: it would tie `stays` to itself. Where both held a tie to a third
/// item from one source, the one `stays` held is kept; ties from different sources stay side by
/// side.
pub(super) async fn repoint(conn: &mut SqliteConnection, goes: i64, stays: i64) -> Result<()> {
    for mine in ["book_id", "other_id"] {
        sqlx::query(&format!(
            "UPDATE OR IGNORE item_relations SET {mine} = ? WHERE {mine} = ?"
        ))
        .bind(stays)
        .bind(goes)
        .execute(&mut *conn)
        .await?;
        sqlx::query(&format!("DELETE FROM item_relations WHERE {mine} = ?"))
            .bind(goes)
            .execute(&mut *conn)
            .await?;
    }
    drop_self_ties(conn).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Book;

    async fn library() -> Storage {
        Storage::open("sqlite::memory:").await.unwrap()
    }

    async fn item(s: &Storage, title: &str) -> i64 {
        s.upsert_book(
            &Book {
                title: Some(title.into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
    }

    async fn part(s: &Storage, part: i64, whole: i64) {
        assert!(
            s.set_part_of(part, whole, None, None, Source::User)
                .await
                .unwrap()
        );
    }

    fn ids(parts: &[ItemPart]) -> Vec<i64> {
        parts.iter().map(|p| p.book_id).collect()
    }

    #[tokio::test]
    async fn parts_are_listed_by_position_then_locator_then_title() {
        let s = library().await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let late = item(&s, "Eliot and politics").await;
        let early = item(&s, "Eliot and science").await;
        let front = item(&s, "Chronology").await;
        let unplaced_b = item(&s, "Works cited").await;
        let unplaced_a = item(&s, "Further reading").await;
        let first = item(&s, "A woman of many names").await;
        s.set_part_of(late, volume, None, Some("138-158"), Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(early, volume, None, Some(" 98-118 "), Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(front, volume, None, Some("xi-xiv"), Source::User)
            .await
            .unwrap();
        part(&s, unplaced_b, volume).await;
        part(&s, unplaced_a, volume).await;
        s.set_part_of(first, volume, Some(1), Some("20-37"), Source::User)
            .await
            .unwrap();

        let parts = s.parts_of(volume).await.unwrap();
        assert_eq!(
            ids(&parts),
            [first, front, early, late, unplaced_a, unplaced_b]
        );
        assert_eq!(parts[2].locator.as_deref(), Some("98-118"));
        assert_eq!(parts[2].source, "crossref");
        assert_eq!(ids(&s.wholes_of(early).await.unwrap()), [volume]);
        assert!(s.wholes_of(volume).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_item_is_a_part_of_several_wholes() {
        let s = library().await;
        let poem = item(&s, "O May I Join the Choir Invisible").await;
        let collected = item(&s, "The Legend of Jubal and Other Poems").await;
        let anthology = item(&s, "Victorian Women Poets").await;
        s.set_part_of(poem, collected, Some(4), Some("301-303"), Source::User)
            .await
            .unwrap();
        s.set_part_of(poem, anthology, None, Some("77"), Source::User)
            .await
            .unwrap();
        let wholes = s.wholes_of(poem).await.unwrap();
        assert_eq!(ids(&wholes), [collected, anthology]);
        assert_eq!(wholes[0].locator.as_deref(), Some("301-303"));
        assert_eq!(wholes[1].locator.as_deref(), Some("77"));

        assert!(s.remove_part_of(poem, anthology).await.unwrap());
        assert!(!s.remove_part_of(poem, anthology).await.unwrap());
        assert_eq!(ids(&s.wholes_of(poem).await.unwrap()), [collected]);
    }

    /// A tie the reader made and removed, which no provider stated then, stays removed when a
    /// provider states it afterwards; so does one the reader removed without it being shown.
    /// Stating it themselves shows it again.
    #[tokio::test]
    async fn a_tie_the_reader_removed_stays_removed_whatever_a_provider_states_after() {
        let s = library().await;
        let chapter = item(&s, "Middlemarch and the Woman Question").await;
        let volume = item(&s, "Critical Essays on Middlemarch").await;
        let other = item(&s, "Middlemarch and Science").await;
        part(&s, chapter, volume).await;
        assert!(s.remove_part_of(chapter, volume).await.unwrap());
        assert!(!s.remove_part_of(other, volume).await.unwrap());
        for p in [chapter, other] {
            s.set_part_of(p, volume, Some(3), None, Source::Crossref)
                .await
                .unwrap();
        }
        assert!(s.parts_of(volume).await.unwrap().is_empty());
        assert!(s.wholes_of(chapter).await.unwrap().is_empty());

        part(&s, chapter, volume).await;
        assert_eq!(ids(&s.parts_of(volume).await.unwrap()), [chapter]);

        // Nothing is written for an item that is not there, or for an item and itself.
        assert!(!s.remove_part_of(chapter, volume + 100).await.unwrap());
        assert!(!s.remove_part_of(chapter, chapter).await.unwrap());
        let not: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_relations WHERE relation = 'not-part-of'",
        )
        .fetch_one(s.pool())
        .await
        .unwrap();
        assert_eq!(
            not, 1,
            "only the one for the item removed and never stated again"
        );
    }

    #[tokio::test]
    async fn a_ring_of_parts_is_refused_however_long() {
        let s = library().await;
        let a = item(&s, "Scenes of Clerical Life").await;
        let b = item(&s, "Janet's Repentance").await;
        let c = item(&s, "Chapter 1").await;
        assert!(matches!(
            s.set_part_of(a, a, None, None, Source::User).await,
            Err(EngineError::InvalidInput(_))
        ));
        part(&s, b, a).await;
        part(&s, c, b).await;
        for (p, w) in [(a, b), (a, c), (b, c)] {
            assert!(
                matches!(
                    s.set_part_of(p, w, None, None, Source::User).await,
                    Err(EngineError::InvalidInput(_))
                ),
                "{p} part of {w}"
            );
        }
        // Saying again what is already so is no ring, and writes nothing.
        assert!(!s.set_part_of(c, b, None, None, Source::User).await.unwrap());
        assert!(matches!(
            s.set_part_of(c, 999, None, None, Source::User).await,
            Err(EngineError::NotFound(_))
        ));
    }

    /// Two devices each wrote half of a ring before they synced: the rows are there, and every
    /// read and write still ends.
    #[tokio::test]
    async fn a_ring_that_arrived_is_read_once_round_and_never_extended() {
        let s = library().await;
        let a = item(&s, "Scenes of Clerical Life").await;
        let b = item(&s, "Janet's Repentance").await;
        let c = item(&s, "Chapter 1").await;
        for (p, w) in [(a, b), (b, a), (a, a)] {
            sqlx::query(
                "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
                 VALUES (?, 'part-of', ?, 'user', 0)",
            )
            .bind(p)
            .bind(w)
            .execute(s.pool())
            .await
            .unwrap();
        }
        assert_eq!(ids(&s.parts_of(a).await.unwrap()), [b]);
        assert_eq!(ids(&s.wholes_of(a).await.unwrap()), [b]);
        part(&s, c, a).await;
        assert!(s.set_part_of(a, c, None, None, Source::User).await.is_err());

        // What is said of a tie in the ring can still be changed, and the tie taken back.
        assert!(
            s.set_part_of(b, a, Some(2), Some("45-90"), Source::User)
                .await
                .unwrap()
        );
        assert_eq!(s.parts_of(a).await.unwrap()[0].position, Some(2));
        assert!(s.remove_part_of(a, b).await.unwrap());
        assert!(s.wholes_of(a).await.unwrap().is_empty());
    }

    /// A chain deeper than a walk goes is refused as too deep, not as a ring.
    #[tokio::test]
    async fn a_chain_deeper_than_the_walk_is_refused_in_its_own_words() {
        let s = library().await;
        let mut tx = s.pool().begin().await.unwrap();
        let mut ids = Vec::new();
        for n in 0..MAX_WALK + 3 {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO books (title, created_at, last_modified) VALUES (?, 0, 0)
                 RETURNING id",
            )
            .bind(format!("Level {n}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            if let Some(&inner) = ids.last() {
                sqlx::query(
                    "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
                     VALUES (?, 'part-of', ?, 'user', 0)",
                )
                .bind(inner)
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            ids.push(id);
        }
        tx.commit().await.unwrap();
        let apart = item(&s, "Apart").await;
        let Err(EngineError::InvalidInput(said)) =
            s.set_part_of(apart, ids[0], None, None, Source::User).await
        else {
            panic!("a walk past the cap must refuse");
        };
        assert!(said.contains("further than"), "{said}");
        assert!(!said.contains("each of the two"), "{said}");
        // The innermost is a part of nothing through `apart`, and a short walk still answers.
        part(&s, apart, *ids.last().unwrap()).await;
    }

    /// Saying what a source already says writes nothing, and a change keeps when it was first
    /// said.
    #[tokio::test]
    async fn saying_a_tie_again_writes_nothing() {
        let s = library().await;
        let chapter = item(&s, "Eliot and science").await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let said =
            |position| s.set_part_of(chapter, volume, position, Some("98-118"), Source::Crossref);
        assert!(said(Some(6)).await.unwrap());
        sqlx::query("UPDATE item_relations SET created_at = 7")
            .execute(s.pool())
            .await
            .unwrap();
        let changes: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert!(!said(Some(6)).await.unwrap());
        let after: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(after, changes);
        assert!(said(Some(7)).await.unwrap());
        let part = &s.parts_of(volume).await.unwrap()[0];
        assert_eq!((part.position, part.created_at), (Some(7), 7));
    }

    #[test]
    fn a_locator_sorts_as_the_page_it_names() {
        assert_eq!(roman("xiv"), Some(14));
        assert_eq!(roman("mcmxciv"), Some(1994));
        for word in ["", "iiii", "vx", "mix-up", "XI", "civic"] {
            assert_eq!(roman(word), None, "{word}");
        }
        let mut locators = vec![
            "e0123456",
            "138-158",
            "xi-xiv",
            "98",
            "ix",
            "9\u{2013}12",
            "Appendix B",
            "xl",
            "appendix a",
        ];
        locators.sort_by_key(|l| locator_key(l));
        assert_eq!(
            locators,
            [
                "ix",
                "xi-xiv",
                "xl",
                "9\u{2013}12",
                "98",
                "138-158",
                "appendix a",
                "Appendix B",
                "e0123456"
            ]
        );
    }

    /// Parts that nothing else tells apart are listed in one order however they are numbered
    /// here: a device that does not sync has no other to differ from, and one that does orders
    /// them by their ids in sync.
    #[tokio::test]
    async fn parts_alike_in_everything_are_listed_the_same_whatever_their_local_ids() {
        let s = library().await;
        let replica = crate::sync::replica().unwrap();
        replica
            .install(&mut s.pool().acquire().await.unwrap())
            .await
            .unwrap();
        let volume = item(&s, "Poems").await;
        let mut parts = Vec::new();
        for _ in 0..6 {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO books (title, created_at, last_modified) VALUES ('Song', 0, 0)
                 RETURNING id",
            )
            .fetch_one(s.pool())
            .await
            .unwrap();
            part(&s, id, volume).await;
            parts.push(id);
        }
        sqlx::query("UPDATE item_relations SET created_at = 0")
            .execute(s.pool())
            .await
            .unwrap();
        let mut conn = s.pool().acquire().await.unwrap();
        replica.collect(&mut conn).await.unwrap();
        let mut by_gid = Vec::new();
        for &id in &parts {
            by_gid.push((
                crate::sync::book_gid(&mut conn, id).await.unwrap().unwrap(),
                id,
            ));
        }
        drop(conn);
        by_gid.sort();
        let expected: Vec<i64> = by_gid.into_iter().map(|(_, id)| id).collect();
        assert_ne!(
            expected, parts,
            "ids in sync are not in the order of local ids"
        );
        assert_eq!(ids(&s.parts_of(volume).await.unwrap()), expected);
    }

    /// Each source's statement is its own row. The reader's is the one shown; taken back, it
    /// hides what a provider states, however often the provider says it again.
    #[tokio::test]
    async fn the_readers_word_on_a_tie_stands_beside_a_providers_and_over_it() {
        let s = library().await;
        let chapter = item(&s, "Eliot and science").await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let shown = || async { s.parts_of(volume).await.unwrap() };
        let provider = |position| {
            s.set_part_of(
                chapter,
                volume,
                Some(position),
                Some("99"),
                Source::Crossref,
            )
        };
        assert!(
            s.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::User)
                .await
                .unwrap()
        );
        assert!(provider(7).await.unwrap());
        assert_eq!(shown().await[0].position, Some(6));
        assert_eq!(shown().await[0].source, "user");
        assert!(
            s.set_part_of(chapter, volume, None, Some("98-119"), Source::User)
                .await
                .unwrap()
        );
        assert_eq!(shown().await[0].position, None);
        assert_eq!(shown().await[0].locator.as_deref(), Some("98-119"));

        // Two providers of no stated precedence: the one whose name sorts first, on every device.
        s.set_part_of(chapter, volume, Some(8), None, Source::OpenLibrary)
            .await
            .unwrap();
        assert!(s.remove_part_of(chapter, volume).await.unwrap());
        assert!(shown().await.is_empty());
        assert!(s.wholes_of(chapter).await.unwrap().is_empty());
        assert!(!s.remove_part_of(chapter, volume).await.unwrap());
        assert!(!provider(7).await.unwrap());
        assert!(provider(9).await.unwrap());
        assert!(
            shown().await.is_empty(),
            "taken back, whatever a provider says"
        );
        // Taken back, the tie closes no ring either; so stating it again is checked as new.
        assert!(
            s.set_part_of(volume, chapter, None, None, Source::User)
                .await
                .unwrap()
        );
        assert!(matches!(
            s.set_part_of(chapter, volume, Some(1), None, Source::User)
                .await,
            Err(EngineError::InvalidInput(_))
        ));
        assert!(s.remove_part_of(volume, chapter).await.unwrap());

        assert!(
            s.set_part_of(chapter, volume, Some(1), None, Source::User)
                .await
                .unwrap()
        );
        assert_eq!(shown().await[0].source, "user");
        assert!(s.remove_part_of(chapter, volume).await.unwrap());

        // With no reader's word, a provider's shows.
        let other = item(&s, "Eliot and politics").await;
        s.set_part_of(other, volume, Some(2), None, Source::OpenLibrary)
            .await
            .unwrap();
        s.set_part_of(other, volume, Some(3), None, Source::Crossref)
            .await
            .unwrap();
        let parts = shown().await;
        assert_eq!(ids(&parts), [other]);
        assert_eq!(parts[0].source, "crossref");
    }

    /// Of providers stating one pair, the reader's own library kept elsewhere (Zotero) shows
    /// over a public registry (Crossref), whichever said it first, and both over any other.
    #[tokio::test]
    async fn zotero_shows_over_crossref_and_both_over_others_whichever_said_it_first() {
        for zotero_first in [true, false] {
            let s = library().await;
            let chapter = item(&s, "Eliot and science").await;
            let volume = item(&s, "The Cambridge Companion to George Eliot").await;
            // No build here writes `zotero`; the row is as one that does writes it.
            let zotero = || {
                sqlx::query(
                    "INSERT INTO item_relations
                         (book_id, relation, other_id, locator, source, created_at)
                     VALUES (?, 'part-of', ?, '98-118', 'zotero', 0)",
                )
                .bind(chapter)
                .bind(volume)
                .execute(s.pool())
            };
            let crossref = || s.set_part_of(chapter, volume, None, Some("99"), Source::Crossref);
            if zotero_first {
                zotero().await.unwrap();
                crossref().await.unwrap();
            } else {
                crossref().await.unwrap();
                zotero().await.unwrap();
            }
            s.set_part_of(chapter, volume, None, Some("1"), Source::Arxiv)
                .await
                .unwrap();
            let said = |ties: Vec<ItemPart>| {
                ties.into_iter()
                    .map(|t| (t.source, t.locator))
                    .collect::<Vec<_>>()
            };
            let zotero_row = vec![("zotero".to_owned(), Some("98-118".to_owned()))];
            assert_eq!(said(s.parts_of(volume).await.unwrap()), zotero_row);
            assert_eq!(said(s.wholes_of(chapter).await.unwrap()), zotero_row);

            sqlx::query("DELETE FROM item_relations WHERE source = 'zotero'")
                .execute(s.pool())
                .await
                .unwrap();
            assert_eq!(
                said(s.parts_of(volume).await.unwrap()),
                [("crossref".to_owned(), Some("99".to_owned()))]
            );
        }
    }

    /// The reader took back a provider's tie and tied the two the other way round. The provider
    /// saying its tie again is written as said, not shown, and never refused.
    #[tokio::test]
    async fn a_provider_saying_again_a_tie_the_reader_turned_round_is_kept_and_not_shown() {
        let s = library().await;
        let scenes = item(&s, "Scenes of Clerical Life").await;
        let janet = item(&s, "Janet's Repentance").await;
        let provider = |pages| s.set_part_of(scenes, janet, None, Some(pages), Source::Crossref);
        assert!(provider("1-2").await.unwrap());
        assert!(s.remove_part_of(scenes, janet).await.unwrap());
        part(&s, janet, scenes).await;

        assert!(!provider("1-2").await.unwrap());
        assert!(provider("1-3").await.unwrap());
        let kept: Vec<(i64, i64, Option<String>)> = sqlx::query_as(
            "SELECT book_id, other_id, locator FROM item_relations WHERE source = 'crossref'",
        )
        .fetch_all(s.pool())
        .await
        .unwrap();
        assert_eq!(kept, [(scenes, janet, Some("1-3".to_owned()))]);
        assert_eq!(ids(&s.parts_of(scenes).await.unwrap()), [janet]);
        assert_eq!(ids(&s.wholes_of(janet).await.unwrap()), [scenes]);
        assert!(s.parts_of(janet).await.unwrap().is_empty());
        assert!(s.wholes_of(scenes).await.unwrap().is_empty());
        assert!(!s.remove_part_of(scenes, janet).await.unwrap());
    }

    /// A provider's tie that would close a ring with the reader's ties is written and not shown
    /// while the reader's stand, and shows once they are gone. A provider's tie that shows is
    /// turned round by the reader only by taking it back first, as before.
    #[tokio::test]
    async fn a_providers_tie_closing_a_ring_with_the_readers_is_kept_and_not_shown() {
        let s = library().await;
        let scenes = item(&s, "Scenes of Clerical Life").await;
        let janet = item(&s, "Janet's Repentance").await;
        let chapter = item(&s, "Chapter 1").await;
        let refused = |p, w| {
            let s = &s;
            async move {
                matches!(
                    s.set_part_of(p, w, None, None, Source::User).await,
                    Err(EngineError::InvalidInput(_))
                )
            }
        };
        part(&s, chapter, janet).await;
        part(&s, janet, scenes).await;
        assert!(
            s.set_part_of(scenes, chapter, None, None, Source::Crossref)
                .await
                .unwrap()
        );
        assert!(s.wholes_of(scenes).await.unwrap().is_empty());
        assert!(s.parts_of(chapter).await.unwrap().is_empty());
        assert!(
            refused(scenes, chapter).await,
            "the reader's own ties would close the ring"
        );

        assert!(s.remove_part_of(janet, scenes).await.unwrap());
        assert_eq!(ids(&s.wholes_of(scenes).await.unwrap()), [chapter]);
        assert_eq!(ids(&s.parts_of(chapter).await.unwrap()), [scenes]);
        assert!(refused(janet, scenes).await);
        assert!(s.remove_part_of(scenes, chapter).await.unwrap());
        part(&s, janet, scenes).await;
        assert!(
            !s.set_part_of(scenes, chapter, None, None, Source::Crossref)
                .await
                .unwrap()
        );
        assert!(s.wholes_of(scenes).await.unwrap().is_empty());

        // Another provider's tie against the reader's word is hidden too.
        assert!(
            s.set_part_of(scenes, janet, None, None, Source::OpenLibrary)
                .await
                .unwrap()
        );
        assert!(s.wholes_of(scenes).await.unwrap().is_empty());
    }

    /// Two providers' ties that close a ring with one of the reader's are both hidden, the one
    /// written first too: nothing says which provider is wrong.
    #[tokio::test]
    async fn every_providers_tie_in_a_ring_with_the_readers_is_hidden() {
        let s = library().await;
        let scenes = item(&s, "Scenes of Clerical Life").await;
        let janet = item(&s, "Janet's Repentance").await;
        let chapter = item(&s, "Chapter 1").await;
        part(&s, chapter, janet).await;
        s.set_part_of(janet, scenes, None, None, Source::Crossref)
            .await
            .unwrap();
        assert_eq!(ids(&s.wholes_of(janet).await.unwrap()), [scenes]);
        assert!(
            s.set_part_of(scenes, chapter, None, None, Source::OpenLibrary)
                .await
                .unwrap()
        );
        assert!(s.wholes_of(janet).await.unwrap().is_empty());
        assert!(s.parts_of(scenes).await.unwrap().is_empty());
        assert!(s.wholes_of(scenes).await.unwrap().is_empty());
        assert_eq!(ids(&s.wholes_of(chapter).await.unwrap()), [janet]);

        assert!(s.remove_part_of(chapter, janet).await.unwrap());
        assert_eq!(ids(&s.wholes_of(janet).await.unwrap()), [scenes]);
        assert_eq!(ids(&s.wholes_of(scenes).await.unwrap()), [chapter]);
    }

    /// A ring among providers' ties alone is refused where it is written, whichever provider
    /// writes the tie that would close it, and nothing of it is written. A tie the reader took
    /// back is no part of a ring.
    #[tokio::test]
    async fn a_ring_among_providers_ties_alone_is_refused() {
        let s = library().await;
        let scenes = item(&s, "Scenes of Clerical Life").await;
        let janet = item(&s, "Janet's Repentance").await;
        let chapter = item(&s, "Chapter 1").await;
        s.set_part_of(chapter, janet, None, None, Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(janet, scenes, None, None, Source::OpenLibrary)
            .await
            .unwrap();
        for source in [Source::Crossref, Source::OpenLibrary, Source::Arxiv] {
            for (p, w) in [(scenes, chapter), (janet, chapter), (scenes, janet)] {
                assert!(
                    matches!(
                        s.set_part_of(p, w, None, None, source).await,
                        Err(EngineError::InvalidInput(_))
                    ),
                    "{source:?}: {p} part of {w}"
                );
            }
        }
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM item_relations")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(rows, 2);

        assert!(s.remove_part_of(janet, scenes).await.unwrap());
        assert!(
            s.set_part_of(scenes, chapter, None, None, Source::Arxiv)
                .await
                .unwrap()
        );
        assert_eq!(ids(&s.wholes_of(scenes).await.unwrap()), [chapter]);
    }

    /// The ties on the way to a refused tie are read item by item from those above, not by
    /// probing the key for every pair of an item above and one below, and no step of either walk
    /// builds an index or a bloom filter of its own: each took seconds on a chain of 4096 items,
    /// inside the write's transaction. (The one bloom filter made of the items below, once, is
    /// no step.)
    #[tokio::test]
    async fn the_ties_in_the_way_are_not_looked_up_pair_by_pair() {
        let s = library().await;
        let plan: Vec<(i64, String)> =
            sqlx::query(&format!("EXPLAIN QUERY PLAN {}", on_the_way_sql()))
                .bind(1_i64)
                .bind(2_i64)
                .bind(MAX_WALK as i64 + 1)
                .fetch_all(s.pool())
                .await
                .unwrap()
                .iter()
                .map(|r| {
                    (
                        r.try_get::<i64, _>("parent").unwrap_or(-1),
                        r.try_get::<String, _>("detail").unwrap_or_default(),
                    )
                })
                .collect();
        let read: Vec<&String> = plan
            .iter()
            .filter(|(parent, d)| *parent == 0 && d.starts_with("SEARCH r "))
            .map(|(_, d)| d)
            .collect();
        assert!(!read.is_empty(), "{plan:#?}");
        assert!(read.iter().all(|d| !d.contains("other_id")), "{plan:#?}");
        assert!(
            plan.iter()
                .all(|(_, d)| !d.contains("AUTOMATIC") && !d.contains("BLOOM FILTER ON")),
            "{plan:#?}"
        );
    }

    /// The reader's tie that would close a ring only through a provider's hidden tie is refused
    /// naming that tie, since nothing lists it; taken back, it no longer counts.
    #[tokio::test]
    async fn a_readers_tie_across_a_hidden_providers_tie_is_refused_naming_it() {
        let s = library().await;
        let scenes = item(&s, "Scenes of Clerical Life").await;
        let janet = item(&s, "Janet's Repentance").await;
        let chapter = item(&s, "Chapter 1").await;
        part(&s, janet, scenes).await;
        s.set_part_of(scenes, janet, None, None, Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(scenes, janet, None, None, Source::OpenLibrary)
            .await
            .unwrap();
        s.set_part_of(janet, chapter, None, None, Source::Crossref)
            .await
            .unwrap();
        assert!(s.wholes_of(scenes).await.unwrap().is_empty());
        assert_eq!(ids(&s.wholes_of(janet).await.unwrap()), [chapter, scenes]);
        let Err(EngineError::TiedThroughHidden(tie)) = s
            .set_part_of(chapter, scenes, None, None, Source::User)
            .await
        else {
            panic!("the refusal names the hidden tie");
        };
        assert_eq!(
            tie,
            HiddenTie {
                part: scenes,
                part_title: "Scenes of Clerical Life".into(),
                whole: janet,
                whole_title: "Janet's Repentance".into(),
                provider: "crossref".into(),
                alone: true,
            }
        );
        let said = EngineError::TiedThroughHidden(tie).to_string();
        assert!(said.contains("crossref"), "{said}");
        assert!(said.contains("Janet's Repentance"), "{said}");

        // A ring of the reader's own ties names none.
        assert!(matches!(
            s.set_part_of(scenes, janet, None, None, Source::User).await,
            Err(EngineError::InvalidInput(_))
        ));
        assert!(s.remove_part_of(scenes, janet).await.unwrap());
        part(&s, chapter, scenes).await;
    }

    /// A provider stating a tie the reader states adds it to the providers' ties, so it is
    /// checked against them: here it would close a ring of providers' ties alone, all shown.
    #[tokio::test]
    async fn a_provider_agreeing_with_the_reader_closes_no_ring_of_providers() {
        let s = library().await;
        let chapter = item(&s, "Eliot and science").await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let series = item(&s, "Cambridge Companions to Literature").await;
        part(&s, chapter, volume).await;
        s.set_part_of(volume, series, None, None, Source::OpenLibrary)
            .await
            .unwrap();
        s.set_part_of(series, chapter, None, None, Source::Crossref)
            .await
            .unwrap();
        assert!(s.wholes_of(volume).await.unwrap().is_empty());
        assert!(s.wholes_of(series).await.unwrap().is_empty());
        assert!(matches!(
            s.set_part_of(chapter, volume, None, None, Source::Crossref)
                .await,
            Err(EngineError::InvalidInput(_))
        ));
        assert_eq!(ids(&s.wholes_of(chapter).await.unwrap()), [volume]);
        assert!(s.wholes_of(volume).await.unwrap().is_empty());
        assert!(s.wholes_of(series).await.unwrap().is_empty());
    }

    /// Where the ties that show close the ring by themselves, the refusal names no hidden tie,
    /// though the shortest way runs through one.
    #[tokio::test]
    async fn a_refusal_names_a_hidden_tie_only_where_every_way_runs_through_one() {
        let s = library().await;
        let p = item(&s, "Middlemarch").await;
        let q = item(&s, "Book I: Miss Brooke").await;
        let w = item(&s, "Chapter 1").await;
        let x = item(&s, "Book II: Old and Young").await;
        part(&s, p, q).await;
        s.set_part_of(q, p, None, None, Source::Crossref)
            .await
            .unwrap();
        part(&s, w, q).await;
        part(&s, w, x).await;
        part(&s, x, p).await;
        assert!(matches!(
            s.set_part_of(p, w, None, None, Source::User).await,
            Err(EngineError::InvalidInput(_))
        ));
    }

    /// Where no one hidden tie stands in the way alone, the refusal says so of the one it
    /// names; then it names the next, which is enough.
    #[tokio::test]
    async fn a_refusal_says_whether_taking_the_tie_it_names_back_is_enough() {
        let s = library().await;
        let x = item(&s, "Chapter 1").await;
        let y = item(&s, "Middlemarch").await;
        let m = item(&s, "Book I: Miss Brooke").await;
        let n = item(&s, "Book II: Old and Young").await;
        for (p, w) in [(m, y), (m, x), (n, y), (n, x)] {
            part(&s, p, w).await;
        }
        s.set_part_of(y, m, None, None, Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(y, n, None, None, Source::OpenLibrary)
            .await
            .unwrap();
        let refused = || async {
            match s.set_part_of(x, y, None, None, Source::User).await {
                Err(EngineError::TiedThroughHidden(tie)) => {
                    (tie.part, tie.whole, tie.provider, tie.alone)
                }
                other => panic!("{other:?}"),
            }
        };
        let first = refused().await;
        assert_eq!(first, (y, m, "crossref".to_owned(), false));
        assert!(s.remove_part_of(y, m).await.unwrap());
        let second = refused().await;
        assert_eq!(second, (y, n, "openlibrary".to_owned(), true));
        assert!(s.remove_part_of(y, n).await.unwrap());
        part(&s, x, y).await;
    }

    #[tokio::test]
    async fn a_locator_and_a_position_are_checked() {
        let s = library().await;
        let chapter = item(&s, "Eliot and science").await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let long = "1".repeat(MAX_LOCATOR_LEN + 1);
        for (position, locator) in [
            (None, Some(long.as_str())),
            (None, Some("1\n2")),
            (Some(-1), None),
        ] {
            assert!(
                matches!(
                    s.set_part_of(chapter, volume, position, locator, Source::User)
                        .await,
                    Err(EngineError::InvalidInput(_))
                ),
                "{position:?} {locator:?}"
            );
        }
        s.set_part_of(chapter, volume, Some(0), Some("  "), Source::User)
            .await
            .unwrap();
        assert_eq!(s.parts_of(volume).await.unwrap()[0].locator, None);
    }

    #[tokio::test]
    async fn a_removed_item_is_not_listed_and_one_gone_for_good_takes_its_ties() {
        let s = library().await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let chapter = item(&s, "Eliot and science").await;
        let other = item(&s, "Eliot and politics").await;
        part(&s, chapter, volume).await;
        part(&s, other, volume).await;
        s.remove_book(chapter, 1_000).await.unwrap();
        assert_eq!(ids(&s.parts_of(volume).await.unwrap()), [other]);
        s.restore_book(chapter).await.unwrap();
        assert_eq!(s.parts_of(volume).await.unwrap().len(), 2);

        s.delete_book(volume).await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item_relations")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert_eq!(left, 0);
        assert!(s.wholes_of(chapter).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_fold_moves_ties_and_drops_one_between_the_two() {
        let s = library().await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let volume_again = item(&s, "Cambridge Companion to George Eliot").await;
        let chapter = item(&s, "Eliot and science").await;
        let chapter_again = item(&s, "Eliot and science (chapter)").await;
        let other = item(&s, "Eliot and politics").await;
        s.set_part_of(chapter, volume, Some(6), Some("98-118"), Source::Crossref)
            .await
            .unwrap();
        s.set_part_of(chapter_again, volume, Some(5), Some("98"), Source::User)
            .await
            .unwrap();
        part(&s, other, volume_again).await;

        // The reader's tie stays over the provider's, whichever of the two items remains.
        let report = s.merge_books(chapter_again, chapter).await.unwrap();
        let parts = s.parts_of(volume).await.unwrap();
        assert_eq!(ids(&parts), [report.remains]);
        assert_eq!(parts[0].position, Some(5));
        assert_eq!(parts[0].source, "user");

        let report = s.merge_books(volume_again, volume).await.unwrap();
        assert_eq!(s.parts_of(report.remains).await.unwrap().len(), 2);

        // A part folded into its whole is tied to nothing.
        let whole = report.remains;
        let report = s.merge_books(other, whole).await.unwrap();
        let rows: Vec<(i64, i64, String)> =
            sqlx::query_as("SELECT book_id, other_id, source FROM item_relations ORDER BY source")
                .fetch_all(s.pool())
                .await
                .unwrap();
        // The chapter's two statements, the provider's and the reader's, and nothing else.
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().all(|r| r.1 == report.remains && r.0 != r.1));
        assert_eq!(s.parts_of(report.remains).await.unwrap().len(), 1);
    }

    /// A tie of an item to itself, as a fold that arrived can leave, does not outlive the next
    /// fold of that item; and what the reader took back goes with the item it was said of.
    #[tokio::test]
    async fn a_fold_drops_a_tie_of_an_item_to_itself_and_moves_what_was_taken_back() {
        let s = library().await;
        let volume = item(&s, "The Cambridge Companion to George Eliot").await;
        let chapter = item(&s, "Eliot and science").await;
        let again = item(&s, "Eliot and science (chapter)").await;
        sqlx::query(
            "INSERT INTO item_relations (book_id, relation, other_id, source, created_at)
             VALUES (?1, 'part-of', ?1, 'user', 0)",
        )
        .bind(again)
        .execute(s.pool())
        .await
        .unwrap();
        s.set_part_of(again, volume, None, None, Source::Crossref)
            .await
            .unwrap();
        assert!(s.remove_part_of(again, volume).await.unwrap());
        s.set_part_of(chapter, volume, None, None, Source::Crossref)
            .await
            .unwrap();

        let report = s.merge_books(again, chapter).await.unwrap();
        let selves: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item_relations WHERE book_id = other_id")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(selves, 0);
        assert!(s.parts_of(volume).await.unwrap().is_empty());
        assert!(s.wholes_of(report.remains).await.unwrap().is_empty());
    }
}

#[cfg(test)]
mod props {
    use super::*;
    use crate::book::Book;
    use proptest::prelude::*;

    const ITEMS: usize = 5;
    const SOURCES: [Source; 4] = [
        Source::User,
        Source::Crossref,
        Source::Arxiv,
        Source::OpenLibrary,
    ];

    /// Whether the ties, as (part, whole), hold a ring.
    fn ring(ties: &[(i64, i64)]) -> bool {
        let mut left: Vec<(i64, i64)> = ties.to_vec();
        // Peel off every item that is a whole of nothing left; what cannot be peeled is a ring.
        loop {
            let parts: HashSet<i64> = left.iter().map(|t| t.0).collect();
            let before = left.len();
            left.retain(|t| parts.contains(&t.1));
            if left.is_empty() {
                return false;
            }
            if left.len() == before {
                return true;
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// On one device, no run of the reader's and providers' ties and takings back shows a
        /// ring, and parts and wholes always list the same ties.
        #[test]
        fn no_ring_ever_shows_on_one_device(
            steps in proptest::collection::vec((0..ITEMS, 1..ITEMS, 0..SOURCES.len() + 1), 30),
        ) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let s = Storage::open("sqlite::memory:").await.unwrap();
                let mut items = Vec::new();
                for n in 0..ITEMS {
                    let book = Book { title: Some(format!("Item {n}")), ..Default::default() };
                    items.push(s.upsert_book(&book, None).await.unwrap());
                }
                for (at, &(a, shift, what)) in steps.iter().enumerate() {
                    let (p, w) = (items[a], items[(a + shift) % ITEMS]);
                    match SOURCES.get(what) {
                        Some(&source) => match s.set_part_of(p, w, None, None, source).await {
                            Ok(_)
                            | Err(EngineError::InvalidInput(_))
                            | Err(EngineError::TiedThroughHidden(_)) => {}
                            Err(other) => prop_assert!(false, "{other}"),
                        },
                        None => {
                            s.remove_part_of(p, w).await.unwrap();
                        }
                    }
                    let mut down = Vec::new();
                    let mut up = Vec::new();
                    for &id in &items {
                        down.extend(s.parts_of(id).await.unwrap().iter().map(|t| (t.book_id, id)));
                        up.extend(s.wholes_of(id).await.unwrap().iter().map(|t| (id, t.book_id)));
                    }
                    down.sort_unstable();
                    up.sort_unstable();
                    prop_assert_eq!(&down, &up);
                    prop_assert!(!ring(&down), "a ring shows after {:?}: {down:?}", &steps[..=at]);
                }
                Ok(())
            })?;
        }
    }
}
