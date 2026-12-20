//! `bookmole events`: what changed in the library, oldest first, from a cursor on.

use std::time::Duration;

use anyhow::{Result, bail};
use bookmole::{EVENTS_PAGE_MAX, Engine, EngineError, Event, EventKind, EventPage};
use bookmole_api::EventPageDto;

pub const DEFAULT_LIMIT: usize = 50;

/// How long one wait of `--follow` lasts before it asks again.
const FOLLOW_WAIT: Duration = Duration::from_secs(30);

pub struct Args {
    pub after: Option<String>,
    pub follow: bool,
    pub limit: usize,
    pub json: bool,
    pub quiet: bool,
}

pub async fn run(engine: &Engine, args: Args) -> Result<()> {
    if args.limit == 0 || args.limit > EVENTS_PAGE_MAX {
        bail!("--limit takes 1 to {EVENTS_PAGE_MAX}, not {}", args.limit);
    }
    if args.follow {
        let interrupts = Interrupts::listen()?;
        let first = first_page(engine, &args).await?;
        return follow(engine, &args, first, interrupts).await;
    }
    let page = first_page(engine, &args).await?;
    print_page(&page, args.json)?;
    if !args.quiet {
        if page.events.is_empty() {
            eprintln!("{}", nothing(args.after.is_some(), &page.next));
        } else {
            eprintln!("{}", more(&page.next));
        }
    }
    Ok(())
}

async fn first_page(engine: &Engine, args: &Args) -> Result<EventPage> {
    match engine.events_after(args.after.as_deref(), args.limit).await {
        Ok(page) => Ok(page),
        Err(EngineError::CursorExpired { oldest }) => bail!("{}", expired(&oldest)),
        Err(e) => Err(e.into()),
    }
}

async fn follow(
    engine: &Engine,
    args: &Args,
    mut page: EventPage,
    mut interrupts: Interrupts,
) -> Result<()> {
    loop {
        if !page.events.is_empty() {
            print_page(&page, args.json)?;
            if !args.quiet {
                eprintln!("{}", more(&page.next));
            }
        }
        let next = page.next.clone();
        let waited = tokio::select! {
            biased;
            () = interrupts.next() => {
                if !args.quiet {
                    eprintln!("{}", stopped(&next));
                }
                return Ok(());
            }
            waited = engine.wait_for_events(Some(&next), args.limit, FOLLOW_WAIT) => waited,
        };
        page = match waited {
            Ok(page) => page,
            Err(EngineError::CursorExpired { oldest }) => bail!("{}", expired(&oldest)),
            Err(e) => return Err(e.into()),
        };
    }
}

/// Ctrl-C, listened for from the start of `--follow`, so one that comes while a page is read or
/// printed is seen once it is.
struct Interrupts {
    #[cfg(unix)]
    signal: tokio::signal::unix::Signal,
    #[cfg(windows)]
    signal: tokio::signal::windows::CtrlC,
}

impl Interrupts {
    fn listen() -> Result<Interrupts> {
        Ok(Interrupts {
            #[cfg(unix)]
            signal: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
            #[cfg(windows)]
            signal: tokio::signal::windows::ctrl_c()?,
        })
    }

    async fn next(&mut self) {
        self.signal.recv().await;
    }
}

fn print_page(page: &EventPage, json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string(&EventPageDto::from(page.clone()))?
        );
    } else {
        for event in &page.events {
            println!("{}", line(event));
        }
    }
    Ok(())
}

/// One event as a line: its place, when, what, which, and the columns it changed. Pure so the
/// wording is testable.
fn line(e: &Event) -> String {
    let when = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(e.at_ms) * 1_000_000)
        .ok()
        .map_or_else(
            || e.at_ms.to_string(),
            |t| {
                format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}Z",
                    t.year(),
                    t.month() as u8,
                    t.day(),
                    t.hour(),
                    t.minute(),
                    t.second()
                )
            },
        );
    let mut out = format!("{:>6}  {when}  {:<30}", e.seq, kind_word(e));
    match &e.kind {
        EventKind::SyncApplied {
            first_seq,
            last_seq,
            entities,
            uncertain,
        } => {
            out.push_str(&format!(
                "events {first_seq} to {last_seq}: {}",
                entities.join(", ")
            ));
            if *uncertain {
                out.push_str("; ended part-way, so some marked local may be from another device");
            }
        }
        EventKind::LibraryUpgraded {
            from_version,
            to_version,
        } => {
            out.push_str(&format!(
                "schema {from_version} to {to_version}: what the update rewrote is not listed"
            ));
        }
        _ => {
            out.push_str(&e.entity);
            if let Some(id) = e.id {
                out.push_str(&format!(" #{id}"));
            } else if let Some(key) = &e.key {
                out.push_str(&format!(" {key}"));
            }
            out.push_str(&format!(" ({})", e.table));
            if !e.fields.is_empty() {
                out.push_str(&format!("  {}", e.fields.join(", ")));
            }
        }
    }
    if e.remote {
        out.push_str("  [from another device]");
    }
    out.trim_end().to_owned()
}

fn kind_word(e: &Event) -> String {
    let word = match &e.kind {
        EventKind::ItemAdded => "item added",
        EventKind::ItemChanged => "item changed",
        EventKind::ItemRemoved => "item removed",
        EventKind::ItemRestored => "item restored",
        EventKind::ReadingStarted => "reading started",
        EventKind::ReadingPutDown => "reading put down",
        EventKind::ReadingPickedUp => "reading picked up",
        EventKind::ReadingFinished => "reading finished",
        EventKind::ReadingChanged => "reading changed",
        EventKind::ReadingRemoved => "reading removed",
        EventKind::PassageAdded => "passage added",
        EventKind::PassageChanged => "passage changed",
        EventKind::PassageRemoved => "passage removed",
        EventKind::NoteCreated => "note created",
        EventKind::NoteChanged => "note changed",
        EventKind::NoteRemoved => "note removed",
        EventKind::ListChanged => "list changed",
        EventKind::CopyChanged => "copy changed",
        EventKind::FlashcardChanged => "flashcard changed",
        EventKind::IdentifierChanged => "identifier changed",
        EventKind::TagChanged => "tag changed",
        EventKind::AnnotationAlternativeChanged => "set-aside annotation changed",
        EventKind::RefChanged => "reference changed",
        EventKind::SyncApplied { .. } => "sync applied",
        EventKind::LibraryUpgraded { .. } => "library upgraded",
        EventKind::Other => return format!("{} {}", e.table, e.change.as_str()),
    };
    word.to_owned()
}

/// Pure so the wording is testable. Never counts: an empty answer names what to do next.
fn nothing(from_cursor: bool, next: &str) -> String {
    if from_cursor {
        format!("nothing new — `bookmole events --after {next} --follow` waits for the next")
    } else {
        "no events yet — they are written as the library changes; \
         `bookmole events --follow` waits for them"
            .into()
    }
}

fn more(next: &str) -> String {
    format!("next: `bookmole events --after {next}`")
}

fn stopped(next: &str) -> String {
    format!("stopped — `bookmole events --after {next} --follow` carries on from here")
}

fn expired(oldest: &str) -> String {
    format!(
        "the events after that cursor are no longer kept, or it is another library's — \
         `bookmole events --after {oldest}` reads all that is kept"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bookmole::EventChange;

    fn event(kind: EventKind) -> Event {
        Event {
            seq: 42,
            at_ms: 1_796_424_647_378,
            kind,
            entity: "item".into(),
            id: Some(3),
            key: None,
            reference: None,
            table: "books".into(),
            change: EventChange::Changed,
            fields: vec!["title".into(), "authors".into()],
            remote: true,
        }
    }

    #[test]
    fn a_line_says_what_changed_and_where_it_came_from() {
        assert_eq!(
            line(&event(EventKind::ItemChanged)),
            "    42  2026-12-04 22:50:47Z  item changed                  item #3 (books)  title, \
             authors  [from another device]"
        );
        let mut tag = event(EventKind::TagChanged);
        tag.table = "book_tags".into();
        tag.fields.clear();
        tag.remote = false;
        assert_eq!(
            line(&tag),
            "    42  2026-12-04 22:50:47Z  tag changed                   item #3 (book_tags)"
        );
    }

    #[test]
    fn an_empty_answer_names_the_next_command() {
        assert!(nothing(false, "e.0").contains("bookmole events --follow"));
        assert_eq!(
            nothing(true, "e.7"),
            "nothing new — `bookmole events --after e.7 --follow` waits for the next"
        );
    }
}
