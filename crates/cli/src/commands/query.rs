//! `bookmole query`: the query language over items, passages or notes, one page at a time.

use anyhow::{Result, bail};
use bookmole::query::{
    PassageRow, QueryError, QueryInput, QueryPage, QueryRequest, QueryRows, QuerySort, Scope,
};
use bookmole::{Engine, EngineError};
use bookmole_api::QueryPageDto;
use time::{Duration, OffsetDateTime};

use crate::render;

pub const DEFAULT_LIMIT: i64 = 25;

pub struct Args {
    pub scope: Scope,
    pub text: String,
    pub sort: Option<String>,
    pub limit: i64,
    pub cursor: Option<String>,
    pub utc_offset_minutes: i32,
    pub json: bool,
    pub quiet: bool,
}

pub async fn run(engine: &Engine, args: Args) -> Result<()> {
    if args.scope == Scope::Notes {
        super::catch_up(engine, args.quiet).await;
    }
    if let Err(e) = engine.parse_query(args.scope, &args.text) {
        bail!("{}", pointed(&args.text, &e));
    }
    let sort = match args.sort.as_deref() {
        None => None,
        Some(word) => Some(sort_for(args.scope, word)?),
    };
    let request = QueryRequest {
        scope: args.scope,
        input: QueryInput::Text(args.text.clone()),
        sort,
        limit: args.limit,
        cursor: args.cursor.clone(),
        today: today(args.utc_offset_minutes),
        utc_offset_minutes: args.utc_offset_minutes,
    };
    let page = match engine.query(&request).await {
        Ok(page) => page,
        Err(EngineError::Query(e)) => bail!("{}", pointed(&args.text, &e)),
        Err(e) => return Err(e.into()),
    };
    let next = page.next.clone();

    if args.json {
        println!("{}", serde_json::to_string(&QueryPageDto::from(page))?);
    } else if page.rows.is_empty() {
        println!(
            "{}",
            nothing(args.scope, &page.canonical, args.cursor.is_some())
        );
    } else {
        print_rows(&page);
    }
    if let Some(cursor) = next
        && !args.quiet
        && !args.json
    {
        eprintln!("{}", more(&cursor));
    }
    Ok(())
}

fn sort_for(scope: Scope, word: &str) -> Result<QuerySort> {
    match QuerySort::parse(word) {
        Some(sort) if QuerySort::of(scope).contains(&sort) => Ok(sort),
        _ => {
            let words: Vec<&str> = QuerySort::of(scope).iter().map(|s| s.as_str()).collect();
            bail!(
                "{} cannot be sorted by {word}; try one of: {}",
                scope.as_str(),
                words.join(", ")
            )
        }
    }
}

/// The reader's day in the zone given. The CLI does not read the machine's zone: `--utc-offset`
/// says it.
fn today(offset_minutes: i32) -> String {
    let now = OffsetDateTime::now_utc() + Duration::minutes(i64::from(offset_minutes));
    let d = now.date();
    format!("{:04}-{:02}-{:02}", d.year(), d.month() as u8, d.day())
}

fn print_rows(page: &QueryPage) {
    match &page.rows {
        QueryRows::Items(books) => {
            for b in books {
                println!("{}", render::book_line(b));
            }
        }
        QueryRows::Passages(passages) => {
            for p in passages {
                println!("{}", passage_line(p));
                println!("      {}", one_line(&p.text));
                if let Some(a) = p.annotation.as_deref().filter(|a| !a.trim().is_empty()) {
                    println!("      note: {}", one_line(a));
                }
            }
        }
        QueryRows::Notes(notes) => {
            for row in notes {
                let mut about = row.note.kind.clone();
                if let Some(book) = &row.book {
                    about.push_str(", ");
                    about.push_str(book.display_title());
                }
                println!("#{:<5} {}  ({about})", row.note.id, row.note.title);
                if !row.excerpt.trim().is_empty() {
                    println!("      {}", one_line(&row.excerpt));
                }
            }
        }
    }
}

fn passage_line(p: &PassageRow) -> String {
    let mut line = format!("#{:<5}", p.id);
    if let Some(book) = &p.book {
        line.push(' ');
        line.push_str(book.display_title());
    }
    if let Some(page) = p.page {
        line.push_str(&format!(" — p.{page}"));
    }
    if let Some(colour) = &p.colour {
        line.push_str(&format!("  [{colour}]"));
    }
    line.push_str(&format!("  {}", render::date(p.marked_at)));
    line
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Pure so the wording is testable. Never counts: an empty answer names what to do next.
fn nothing(scope: Scope, canonical: &str, paged: bool) -> String {
    if paged {
        return "nothing after this page — run it again without `--cursor` to start over".into();
    }
    if canonical.is_empty() {
        return match scope {
            Scope::Items => "no items yet — add one with `bookmole add <isbn>`".into(),
            Scope::Passages => {
                "no passages yet — bring them in with `bookmole ko import <path>`".into()
            }
            Scope::Notes => "no notes yet — write one with `bookmole note`".into(),
        };
    }
    format!(
        "nothing among {} matches `{canonical}` — `bookmole query{}` lists them all",
        scope.as_str(),
        flag(scope)
    )
}

fn flag(scope: Scope) -> &'static str {
    match scope {
        Scope::Items => "",
        Scope::Passages => " --passages",
        Scope::Notes => " --notes",
    }
}

fn more(cursor: &str) -> String {
    format!("more after this page: run it again with `--cursor {cursor}`")
}

/// The error, then the query with a caret line under the part it is about.
fn pointed(text: &str, e: &QueryError) -> String {
    let Some(span) = e.span else {
        return e.to_string();
    };
    let start = text.get(..span.start).map_or(0, |s| s.chars().count());
    let width = text
        .get(span.start..span.end)
        .map_or(1, |s| s.chars().count())
        .max(1);
    let line = one_line_keeping_columns(text);
    format!(
        "{e}\n  {line}\n  {}{}",
        " ".repeat(start),
        "^".repeat(width)
    )
}

fn one_line_keeping_columns(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_points_at_the_part_it_is_about() {
        let text = "grief shelf:read";
        let e = bookmole::query::parse(Scope::Items, text).unwrap_err();
        assert_eq!(
            pointed(text, &e),
            "there is no field `shelf`\n  grief shelf:read\n        ^^^^^"
        );
    }

    #[test]
    fn an_empty_answer_names_the_next_command() {
        assert_eq!(
            nothing(Scope::Passages, "colour:blue", false),
            "nothing among passages matches `colour:blue` — `bookmole query --passages` lists them all"
        );
        assert!(nothing(Scope::Items, "", false).contains("bookmole add"));
        assert!(nothing(Scope::Notes, "", true).contains("--cursor"));
    }

    #[test]
    fn a_sort_another_scope_owns_is_refused_with_the_ones_it_takes() {
        let e = sort_for(Scope::Notes, "page").unwrap_err().to_string();
        assert_eq!(
            e,
            "notes cannot be sorted by page; try one of: relevance, changed, created, title"
        );
        assert_eq!(sort_for(Scope::Passages, "page").unwrap(), QuerySort::Page);
    }
}
