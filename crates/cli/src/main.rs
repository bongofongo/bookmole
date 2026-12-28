// Everything this program prints goes through `render::shown`, so a title or note a file,
// a provider or another device brought in cannot move the cursor, recolour or retitle the
// terminal: these four shadow std's macros of the same names in every module below.
macro_rules! println {
    () => { ::std::println!() };
    ($($arg:tt)*) => { ::std::println!("{}", $crate::render::shown(&::std::format!($($arg)*))) };
}
macro_rules! print {
    ($($arg:tt)*) => { ::std::print!("{}", $crate::render::shown(&::std::format!($($arg)*))) };
}
macro_rules! eprintln {
    () => { ::std::eprintln!() };
    ($($arg:tt)*) => { ::std::eprintln!("{}", $crate::render::shown(&::std::format!($($arg)*))) };
}
#[allow(unused_macros, reason = "so a later `eprint!` is escaped too")]
macro_rules! eprint {
    ($($arg:tt)*) => { ::std::eprint!("{}", $crate::render::shown(&::std::format!($($arg)*))) };
}

mod commands;
mod config_file;
mod location;
mod logging;
mod prompt;
mod render;
mod repl;

use std::path::PathBuf;

use anyhow::Result;
use bookmole::{Engine, EngineConfig};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "bookmole",
    version,
    about = "Reading companion: search books, track progress, keep notes, import KOReader highlights"
)]
struct Cli {
    /// Data directory root. Defaults to BOOKMOLE_DATA_DIR, else the platform data directory.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Increase log verbosity: -v info, -vv debug, -vvv trace (to stderr).
    /// RUST_LOG overrides this.
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,

    /// Silence logging entirely.
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,

    /// Panic on purpose, to verify the crash hook. Hidden: a test affordance.
    #[arg(long, global = true, hide = true)]
    panic_now: bool,

    /// Google Books API key for this invocation (overrides the stored one;
    /// prefer `bookmole config set google-api-key` for persistence)
    #[arg(
        long,
        global = true,
        env = "GOOGLE_BOOKS_API_KEY",
        hide_env_values = true
    )]
    google_api_key: Option<String>,

    #[command(subcommand)]
    cmd: Cmd,
}

const QUERY_HELP: &str = "\
Examples:
  bookmole query 'author:eliot year:1850..1880'
  bookmole query --passages 'item:(middlemarch) marked:30d'
  bookmole query --notes 'kind:question -has:links'

Sorts: items take relevance, changed, title, progress, author, year; passages take relevance,
marked, item, page; notes take relevance, changed, created, title.

The whole language, every field and its values: docs/query.md in the source.";

const EVENTS_HELP: &str = "\
Examples:
  bookmole events
  bookmole events --after 3f2a9c0d1e4b5a67.120.2611714437 --follow
  bookmole events --follow --json

Events are kept for 30 days, and the newest 1,000 longer. The cursor to carry on from is
printed to stderr after each page, and when --follow is interrupted. The kinds and what each
carries: docs/events.md in the source.";

#[derive(Subcommand)]
enum Cmd {
    /// Search OpenLibrary + Google Books (fielded, merged, ranked)
    Search(commands::search::SearchArgs),
    /// Add a book by ISBN, or a paper by DOI or arXiv id
    Add {
        /// An ISBN, a DOI (bare, `doi:` or a doi.org link) or an arXiv id
        identifier: String,
        /// Skip downloading the cover image
        #[arg(long)]
        no_cover: bool,
    },
    /// Import a local .epub (ISBN lookup + embedded cover)
    Epub { path: PathBuf },
    /// Add a file as an item: a PDF, EPUB, MOBI, PRC, AZW, AZW3, KFX, DjVu, FB2, LIT, CBZ or
    /// CBR. Identified from the DOI, arXiv id or ISBN it names where a provider's record bears
    /// out its title; a PDF's marks are read too. Other files, and empty ones, are refused
    Import {
        path: PathBuf,
        /// Add it as its own item even when it looks like a book you already have
        #[arg(long)]
        new: bool,
    },
    /// Look up again what files named and no provider could answer yet, and list the records
    /// offered for an item
    Identify {
        /// One book's offers (id, ISBN, or title fragment)
        book: Option<String>,
        /// Take an offered record as its item's
        #[arg(long, conflicts_with_all = ["dismiss", "book"])]
        accept: Option<i64>,
        /// Set an offered record aside; it is not offered again
        #[arg(long, conflicts_with = "book")]
        dismiss: Option<i64>,
    },
    /// Write a bibliography of the books named, or of the whole library: a .bib file, or
    /// CSL-JSON
    Bib {
        /// Books (id, ISBN, @citation-key, or title fragment); none is the whole library
        books: Vec<String>,
        /// CSL-JSON instead of a .bib file
        #[arg(long)]
        csl: bool,
        /// Write to this file instead of printing
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// Replace the file if it is there
        #[arg(long, requires = "out")]
        force: bool,
    },
    /// A book's highlights as Markdown that cites each by its printed page ([@key, p. 194])
    Quotes {
        /// The book (id, ISBN, @citation-key, or title fragment)
        book: String,
        /// Also write a .bib file of what the Markdown cites
        #[arg(long)]
        bib: Option<std::path::PathBuf>,
        /// Replace the .bib file if it is there
        #[arg(long, requires = "bib")]
        force: bool,
    },
    /// Show the key a book is cited by, or give it one
    Citekey {
        /// The book (id, ISBN, @citation-key, or title fragment)
        book: String,
        /// The key to give it: letters, digits and _, with : . + - / inside
        key: Option<String>,
    },
    /// Say one item is a part of another: a chapter of an edited volume, a paper of an issue,
    /// a poem of a collection
    Part {
        /// The part (id, ISBN, @citation-key, or title fragment)
        book: String,
        /// What it is a part of
        #[arg(long)]
        of: String,
        /// Its pages there, as printed: 98-118
        #[arg(long, conflicts_with = "remove")]
        pages: Option<String>,
        /// Its place among the parts: 0 or more
        #[arg(long, conflicts_with = "remove")]
        position: Option<u32>,
        /// It is not a part of it after all; both items stay
        #[arg(long)]
        remove: bool,
    },
    /// List the library
    List {
        #[arg(long, default_value_t = 20)]
        limit: i64,
        /// last-modified | title | progress | author | year
        #[arg(long, default_value = "last-modified")]
        sort: String,
    },
    /// Show one book (selector: id, ISBN, @citation-key, or title fragment)
    Show { book: String },
    /// The chapter list, read from the epub we own
    Toc { book: String },
    /// What a period of reading held: days, minutes where measured, notes
    Activity {
        /// One book's day-by-day log instead of the whole library's period
        #[arg(long)]
        book: Option<String>,
        /// YYYY-MM-DD, inclusive. Defaults to the last 30 days
        #[arg(long)]
        from: Option<String>,
        /// YYYY-MM-DD, inclusive. Defaults to today
        #[arg(long)]
        to: Option<String>,
        /// List the days rather than only counting them
        #[arg(long)]
        days: bool,
        /// Rebuild the log from what is already stored, then show it
        #[arg(long)]
        refill: bool,
    },
    /// Measure the covers already on disk, so a shelf can lay them out
    Covers,
    /// Compute the filing keys `list --sort title|author` orders by
    SortKeys,
    /// Ask the providers about a book you already have
    Enrich { book: String },
    /// Correct a book's metadata, and record that you are the one who said so
    Set(commands::enrich::SetArgs),
    /// Move a book to Recently deleted, on every device, for 30 days; with --now, remove it for
    /// good at once
    Rm {
        book: String,
        /// Skip the confirmation prompt
        #[arg(long)]
        yes: bool,
        /// Remove it for good now, from the library or Recently deleted, on every device. Shows
        /// what goes and asks for the book's title; --yes does not skip that
        #[arg(long)]
        now: bool,
        /// With --now: the book's title exactly, in place of typing it
        #[arg(long, requires = "now")]
        title: Option<String>,
    },
    /// Bring a book back from Recently deleted, with everything it had
    Restore { book: String },
    /// The books in Recently deleted, and the earliest each goes for good
    Removed,
    /// Update reading progress
    Progress {
        book: String,
        /// Current page number
        page: Option<i64>,
        /// Mark the book finished
        #[arg(long)]
        finished: bool,
        /// Start reading it again: close the open reading and open a new one
        #[arg(long)]
        reread: bool,
    },
    /// Write a note (opens $EDITOR when TEXT is omitted), or change a note's kind
    #[command(args_conflicts_with_subcommands = true)]
    Note {
        #[command(subcommand)]
        cmd: Option<NoteCmd>,
        /// Note body; omit to compose in $EDITOR
        text: Option<String>,
        /// Attach to a book (id, ISBN, or title fragment)
        #[arg(long)]
        book: Option<String>,
        /// note | session | question | claim | literature (literature needs --book;
        /// reflections and reviews have their own commands)
        #[arg(long, default_value = "note")]
        kind: String,
        #[arg(long)]
        title: Option<String>,
        /// Anchor to a page; with --book and no --page, defaults to the book's
        /// current reading page
        #[arg(long)]
        page: Option<i64>,
        /// Don't auto-anchor to the book's current page
        #[arg(long)]
        no_page: bool,
        /// Free-form location anchor (chapter, "loc 1234", %, ...)
        #[arg(long)]
        location: Option<String>,
        /// Anchor to an existing highlight by id
        #[arg(long)]
        highlight: Option<i64>,
    },
    /// Search everything you have written and kept — notes and highlights, one list
    Find {
        /// What to look for. Punctuation is searched for, not parsed; a
        /// trailing `*` is a prefix search.
        query: String,
        /// Only notes
        #[arg(long)]
        notes: bool,
        /// Only highlights
        #[arg(long, conflicts_with = "notes")]
        highlights: bool,
        /// How many hits
        #[arg(long, default_value_t = commands::find::DEFAULT_LIMIT)]
        limit: i64,
    },
    /// Find items, passages or notes with the query language, one page at a time
    #[command(after_help = QUERY_HELP)]
    Query {
        /// What to find, e.g. 'author:eliot year:1850..1880 -state:finished'. Empty finds
        /// everything.
        #[arg(default_value = "", allow_hyphen_values = true)]
        query: String,
        /// Look among passages instead of items
        #[arg(long)]
        passages: bool,
        /// Look among notes instead of items
        #[arg(long, conflicts_with = "passages")]
        notes: bool,
        /// Order of the rows; the default is relevance when the query has free text
        #[arg(long)]
        sort: Option<String>,
        /// Rows per page, 1 to 500
        #[arg(long, default_value_t = commands::query::DEFAULT_LIMIT)]
        limit: i64,
        /// Continue from where the previous page stopped
        #[arg(long)]
        cursor: Option<String>,
        /// Your zone as minutes east of UTC, for days like `today` and `2024-03` (default: UTC)
        #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
        utc_offset: i32,
        /// Print the page as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Print a permanent bookmole:// link to an item, passage, note or list, making it the
    /// first time; it names the same thing on every device and for good
    Ref {
        /// What it names
        #[arg(value_enum)]
        kind: commands::refs::Kind,
        /// Its id; an item may also be an ISBN or a title fragment
        id: String,
        /// Print the kind, id, reference and link as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Show one passage: by id, reference, or bookmole://passage/ link
    Passage {
        /// The passage's id, reference, or link
        passage: String,
        /// Print the passage as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// What changed in the library, oldest first, from a cursor on
    #[command(after_help = EVENTS_HELP)]
    Events {
        /// Start after this cursor (from a previous run); without it, from the oldest event kept
        #[arg(long)]
        after: Option<String>,
        /// Keep waiting and print events as they are written, until interrupted
        #[arg(long)]
        follow: bool,
        /// Events per page, 1 to 1000
        #[arg(long, default_value_t = commands::events::DEFAULT_LIMIT)]
        limit: usize,
        /// Print each page as one line of JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// List notes, or full-text search them
    Notes {
        /// Restrict to a book (id, ISBN, or title fragment)
        book: Option<String>,
        /// Full-text query over note bodies
        #[arg(long)]
        search: Option<String>,
    },
    /// Show what a note links to (headings, blocks and passages too), and what links back to it
    Links {
        /// Note selector: id, or part of its title
        note: String,
        /// Print the note, its links out and its links in as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Show the notes that link to an item, passage, note or list
    Backlinks {
        /// What the links reach
        #[arg(value_enum)]
        kind: commands::refs::Kind,
        /// Its id, reference or bookmole:// link; an item may also be an ISBN or a title
        /// fragment, and a note part of its title
        id: String,
        /// Print each link and the note it is written in as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Open this reading's reflection — private, and it accretes as you read
    Reflect(ReflectArgs),
    /// Open this reading's review — public prose, and the rating lives here
    Review(ReflectArgs),
    /// Cite a highlight from a note (omit the highlight to list what it cites)
    Cite {
        /// Note id (see `notes`)
        note: i64,
        /// Highlight id (see `cite <note>` or `highlights`)
        highlight: Option<i64>,
    },
    /// Your rating scale, and what its values mean on Goodreads
    Rating {
        #[command(subcommand)]
        cmd: RatingCmd,
    },
    /// Show a book's highlights
    Highlights { book: String },
    /// Fold one book into another (moves highlights, notes, cards, links)
    ///
    /// Which of the two rows remains is the same on every synced device, whichever way round they
    /// are named; it takes the kept book's details, and its id is printed.
    Merge {
        /// The duplicate: its details fill only what the kept book lacks
        src: String,
        /// The book whose details to keep
        dst: String,
        /// Skip the confirmation prompt
        #[arg(long)]
        yes: bool,
    },
    /// Goodreads CSV, in and out (their API is dead; the file is the interface)
    Goodreads {
        #[command(subcommand)]
        cmd: GoodreadsCmd,
    },
    /// Your Zotero library, read through Zotero's local API (Zotero 7 or later, on this
    /// computer). Zotero keeps what it holds; nothing is written back
    Zotero {
        #[command(subcommand)]
        cmd: ZoteroCmd,
    },
    /// Calibre, if you have it: format conversion and library import
    Calibre {
        #[command(subcommand)]
        cmd: CalibreCmd,
    },
    /// Where this library's ebook files live, and Bookmole's own folder of them
    Files {
        #[command(subcommand)]
        cmd: Option<FilesCmd>,
    },
    /// KOReader integration
    Ko {
        #[command(subcommand)]
        cmd: KoCmd,
    },
    /// Flashcards captured from single-word highlights
    Cards {
        #[command(subcommand)]
        cmd: CardsCmd,
    },
    /// Sync this library with your other devices, through a sync server
    Sync {
        #[command(subcommand)]
        cmd: commands::sync::SyncCmd,
    },
    /// Interactive mode
    Repl,
    /// Manage stored configuration (API keys)
    Config {
        #[command(subcommand)]
        cmd: commands::config::ConfigCmd,
    },
}

#[derive(clap::Args)]
struct ReflectArgs {
    /// Book selector: id, ISBN, @citation-key, or title fragment
    book: String,
    /// Which reading, as `show` numbers them (default: the current one)
    #[arg(long)]
    reading: Option<usize>,
    /// Print it and stop, without opening $EDITOR
    #[arg(long)]
    show: bool,
    /// Open it without editing the body
    #[arg(long)]
    no_edit: bool,
    /// Rating on the active scale (`review` only)
    #[arg(long)]
    rating: Option<f64>,
}

impl<'a> From<&'a ReflectArgs> for commands::reflect::ReflectOpts<'a> {
    fn from(a: &'a ReflectArgs) -> Self {
        commands::reflect::ReflectOpts {
            book_selector: &a.book,
            reading: a.reading,
            show: a.show,
            no_edit: a.no_edit,
            rating: a.rating,
        }
    }
}

#[derive(Subcommand)]
enum NoteCmd {
    /// Change a note's kind; its file's `kind:` line changes with it
    Kind {
        /// Note selector: id, or part of its title
        note: String,
        /// note | session | reflection | review | question | claim | literature
        kind: String,
    },
}

#[derive(Subcommand)]
enum RatingCmd {
    /// Define (or redefine) a numeric scale
    Scale {
        #[arg(long)]
        min: f64,
        #[arg(long)]
        max: f64,
        #[arg(long)]
        step: f64,
        /// Scale name; new ratings use the most recently created scale
        #[arg(long, default_value = "default")]
        name: String,
    },
    /// Record what one scale value means on Goodreads' 0–5 in quarters
    Map {
        value: f64,
        /// 0–5 in quarters, where 0 means unrated
        goodreads: f64,
        #[arg(long)]
        scale: Option<String>,
    },
    /// Show the scales and their Goodreads mappings
    Show {
        #[arg(long)]
        scale: Option<String>,
    },
}

#[derive(Subcommand)]
enum ZoteroCmd {
    /// Read what changed in Zotero since the last read: each work becomes a book, its
    /// annotations highlights
    Read {
        /// Make a book even for a work that looks like one you already have
        #[arg(long)]
        new: bool,
        /// Zotero's local API, where it is not at its usual address
        #[arg(long, hide = true)]
        base: Option<String>,
    },
    /// Place a work the last read left undecided on the book it is
    Link {
        /// The work's Zotero key, as `bookmole zotero read` printed it
        key: String,
        /// The book it is (id, ISBN, @citation-key, or title fragment)
        book: String,
    },
}

#[derive(Subcommand)]
enum GoodreadsCmd {
    /// Import a Goodreads export (My Books > Import and export > Export)
    Import {
        path: PathBuf,
        /// Report what would change without writing
        #[arg(long)]
        dry_run: bool,
        /// Create a book even for a row that looks like one you already have
        #[arg(long)]
        new: bool,
    },
    /// Write a Goodreads-importable CSV of the library
    Export {
        /// Output file (default: goodreads.csv)
        #[arg(long, short, default_value = "goodreads.csv")]
        out: PathBuf,
    },
}

#[derive(Subcommand)]
enum FilesCmd {
    /// The home of files and the book store's folder
    ///
    /// On a disk that ignores case, a change of only the case of a book's title leaves its folder's
    /// old case on disk; moved to a disk that heeds case, those files show as missing until
    /// `bookmole files tidy --yes` moves them to the recorded spelling.
    Status,
    /// Show or set the home of files: calibre | bookmole. Making Bookmole the home previews the
    /// copy from calibre; --yes makes it and copies
    Home {
        home: Option<String>,
        #[arg(long)]
        yes: bool,
    },
    /// Show or set the book store's folder; moves no file
    Location {
        path: Option<PathBuf>,
        /// Back to the folder beside the vault
        #[arg(long, conflicts_with = "path")]
        default: bool,
        /// Take the folder as this library's store although it is not marked as one (its marker
        /// was lost, it holds other files, or the records were restored); says what it holds first
        #[arg(long)]
        adopt: bool,
    },
    /// Copy a file into the book store for a book
    Add { book: String, path: PathBuf },
    /// A book's files in the book store, or every file it records, and whether this computer
    /// holds each; sizes are compared, contents are not read
    List { book: Option<String> },
    /// Hash the book store's files (one book's, or all) and say which changed
    Verify { book: Option<String> },
    /// Files whose book was removed; they stay on disk
    Unreferenced,
    /// Remove this computer's copy of a file of no book: a stored file's id, or a content-store
    /// file's hash, as `files unreferenced` lists them. Previews unless --yes
    Remove {
        file: String,
        #[arg(long)]
        yes: bool,
    },
    /// Copy calibre's files into the book store, once. Previews unless --yes
    CopyFromCalibre {
        #[arg(long)]
        yes: bool,
    },
    /// Move folders to match their books' titles and authors. Previews unless --yes
    Tidy {
        #[arg(long)]
        yes: bool,
    },
    /// The book files sync carries (one book's, or all): which this computer holds, which only
    /// other devices hold, and what waits to be sent or fetched and why
    Transfers { book: Option<String> },
    /// Fetch a book's files that only other devices hold, now
    Fetch { book: String },
    /// Let go of this computer's copy of a book's files, where the sync server holds them whole;
    /// the records stay and `bookmole files fetch` brings them back. Previews unless --yes
    Drop {
        book: String,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum CalibreCmd {
    /// Say which calibre tools are here, and what they enable
    Status,
    /// Convert a book to another format (calibre reads both from the extensions)
    Convert {
        input: PathBuf,
        output: PathBuf,
        /// Overwrite an existing output file
        #[arg(long)]
        force: bool,
    },
    /// Import the books calibre already holds
    Import {
        /// The calibre library to read (default: calibre's own)
        #[arg(long)]
        library: Option<PathBuf>,
        /// Report what would change without writing
        #[arg(long)]
        dry_run: bool,
        /// Create a book even for a row that looks like one you already have
        #[arg(long)]
        new: bool,
    },
}

#[derive(Subcommand)]
enum KoCmd {
    /// Import highlights/notes from a sidecar file, .sdr dir, or library root
    Import {
        path: PathBuf,
        /// Report what would be imported without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Pull a book in from the reader: create it from the sidecar, then import
    Pull {
        /// A sidecar file or its .sdr directory
        path: PathBuf,
        /// Create a new book even when the library holds a near-miss
        #[arg(long)]
        new: bool,
    },
    /// Record that a sidecar is a book you already have, then import into it
    Link {
        /// A sidecar file or its .sdr directory
        path: PathBuf,
        /// Book selector: id, ISBN, @citation-key, or title fragment
        book: String,
    },
    /// Show the state of every book on a mounted reader. Read-only
    Scan {
        /// The mount to scan. Omitted, a mounted KOReader device is looked for
        path: Option<PathBuf>,
    },
    /// Wait for a reader to be plugged in and scan it. Read-only, ctrl-c to stop
    Watch,
    /// Import measured reading time from the reader's own statistics
    Stats {
        /// The mount to read `statistics.sqlite3` from
        path: PathBuf,
    },
    /// Install, inspect or remove bookmole's plugin on a reader
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },
    /// Open the door for a paired reader to push over the LAN
    ///
    /// Off by default: nothing is bound until you ask.
    Listen {
        /// How long to stay open. `0` means until ctrl-c
        #[arg(long, default_value_t = 5)]
        minutes: u32,
    },
    /// Fetch from a paired reader over the LAN, while its window is open
    ///
    /// On the reader first: Tools -> bookmole -> Let a computer fetch highlights.
    Fetch {
        /// The reader: its device id, or enough of the start of one
        device: String,
    },
    /// Pair with a reader over wifi, using the code on its screen
    ///
    /// The reader needs the plugin: Tools -> bookmole -> Link a computer over wifi.
    /// The code is never sent over the network; it works once, for two minutes.
    Pair {
        /// The code on the reader's screen. Case and hyphens do not matter
        code: String,
        /// The reader's own address, which it shows under the code — for a
        /// network where it cannot be found without one
        #[arg(long)]
        host: Option<String>,
    },
    /// Pull books in from a mounted reader
    Sync {
        /// The mount to sync from
        path: PathBuf,
        /// Sync everything new or updated
        #[arg(long)]
        all: bool,
        /// Sync one book: part of its title, or its sidecar path. Repeatable
        #[arg(long = "book")]
        books: Vec<String>,
    },
}

#[derive(Subcommand)]
enum PluginCmd {
    /// What is on the reader, or — with none plugged in — which are paired
    Status {
        /// The mount. Omitted, a mounted KOReader device is looked for
        path: Option<PathBuf>,
    },
    /// Install or upgrade the plugin, and pair with the reader
    Install {
        /// The mount. Omitted, a mounted KOReader device is looked for
        path: Option<PathBuf>,
        /// Skip the confirmation
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove exactly what was installed, and forget the pairing
    Uninstall {
        /// The mount. Omitted, a mounted KOReader device is looked for
        path: Option<PathBuf>,
    },
    /// Give a paired reader a name of your own
    ///
    /// An empty name puts the default back.
    Rename {
        /// The device id, or enough of its start to be unambiguous
        device: String,
        /// The name
        label: String,
    },
    /// Forget a reader you do not have in hand
    ///
    /// Our side only; the plugin is left on the device.
    Forget {
        /// The device id, or enough of its start to be unambiguous
        device: String,
    },
}

#[derive(Subcommand)]
enum CardsCmd {
    /// List flashcard candidates
    List {
        /// Include already-exported cards
        #[arg(long)]
        all: bool,
    },
    /// Export for Anki (File > Import): one Basic note per card, a deck per
    /// book, and a stable id so importing again updates rather than duplicates
    Export {
        /// Output file (default: a dated name in the current directory)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Re-export cards already marked exported
        #[arg(long)]
        all: bool,
        /// Only this book's cards (id, ISBN or title fragment)
        #[arg(long)]
        book: Option<String>,
    },
}

fn main() -> std::process::ExitCode {
    // Before the runtime starts: a helper serves from here and never returns.
    bookmole::run_helper_if_asked();
    let code = exit_code();
    // A helper that ignores the end of its input would otherwise outlive the program.
    bookmole::end_helpers();
    code
}

#[tokio::main]
async fn exit_code() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        // As std writes an error `main` returns, through `eprintln!` above.
        Err(e) => {
            eprintln!("Error: {e:?}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[expect(clippy::too_many_lines)]
async fn run() -> Result<()> {
    let cli = Cli::parse();
    logging::init(cli.verbose, cli.quiet);

    // `config` must not open the engine: that would create a library just to store a key.
    if let Cmd::Config { cmd } = cli.cmd {
        return commands::config::run(cmd, cli.google_api_key.as_deref()).await;
    }

    let data_root = bookmole::data_dir::resolve(cli.data_dir.as_deref())?;
    let mut config = EngineConfig::rooted_at(data_root);
    config.system_keychain = bookmole::system_keychain_wanted();
    config.google_api_key = cli
        .google_api_key
        .clone()
        .or(config_file::load()?.google_api_key);
    bookmole::crash::install_hook(bookmole::CrashContext {
        app: "bookmole",
        version: env!("CARGO_PKG_VERSION"),
        log_dir: config.log_dir.clone(),
        log_file: None,
    });
    if cli.panic_now {
        panic!("--panic-now: deliberate crash to exercise the crash hook");
    }
    let engine = Engine::open(config).await?;
    if !cli.quiet
        && let Some(folder) = engine.library_location().cloud_folder
    {
        eprintln!("{}", location::cloud_folder_line(&folder));
    }

    match cli.cmd {
        Cmd::Search(args) => commands::search::run(&engine, args).await?,
        Cmd::Add {
            identifier,
            no_cover,
        } => commands::items::add(&engine, &identifier, no_cover).await?,
        Cmd::Epub { path } => commands::book::import_epub(&engine, &path).await?,
        Cmd::Import { path, new } => commands::items::import(&engine, &path, new).await?,
        Cmd::Identify {
            book,
            accept,
            dismiss,
        } => commands::items::identify(&engine, book.as_deref(), accept, dismiss).await?,
        Cmd::Bib {
            books,
            csl,
            out,
            force,
        } => commands::items::bib(&engine, &books, csl, out.as_deref(), force, cli.quiet).await?,
        Cmd::Quotes { book, bib, force } => {
            commands::items::quotes(&engine, &book, bib.as_deref(), force, cli.quiet).await?
        }
        Cmd::Citekey { book, key } => {
            commands::items::citekey(&engine, &book, key.as_deref()).await?
        }
        Cmd::Part {
            book,
            of,
            pages,
            position,
            remove,
        } => commands::items::part(&engine, &book, &of, pages.as_deref(), position, remove).await?,
        Cmd::List { limit, sort } => commands::book::list(&engine, limit, &sort).await?,
        Cmd::Show { book } => commands::book::show(&engine, &book).await?,
        Cmd::Toc { book } => commands::book::toc(&engine, &book).await?,
        Cmd::Activity {
            book,
            from,
            to,
            days,
            refill,
        } => {
            commands::activity::run(
                &engine,
                commands::activity::Args {
                    book,
                    from,
                    to,
                    days,
                    refill,
                },
            )
            .await?
        }
        Cmd::Covers => commands::covers::measure(&engine).await?,
        Cmd::SortKeys => commands::sort_keys::rebuild(&engine).await?,
        Cmd::Enrich { book } => commands::enrich::enrich(&engine, &book).await?,
        Cmd::Set(args) => commands::enrich::set(&engine, &args).await?,
        Cmd::Rm {
            book, now, title, ..
        } if now => {
            commands::book::remove_now(&engine, &book, title.as_deref()).await?;
        }
        Cmd::Rm { book, yes, .. } => commands::book::remove(&engine, &book, yes).await?,
        Cmd::Restore { book } => commands::book::restore(&engine, &book).await?,
        Cmd::Removed => commands::book::removed(&engine).await?,
        Cmd::Progress {
            book,
            page,
            finished,
            reread,
        } => commands::book::progress(&engine, &book, page, finished, reread).await?,
        Cmd::Note {
            cmd: Some(NoteCmd::Kind { note, kind }),
            ..
        } => commands::note::set_kind(&engine, &note, &kind).await?,
        Cmd::Note {
            cmd: None,
            text,
            book,
            kind,
            title,
            page,
            no_page,
            location,
            highlight,
        } => {
            commands::note::create(
                &engine,
                commands::note::NoteOpts {
                    book_selector: book.as_deref(),
                    text,
                    kind: &kind,
                    title,
                    page,
                    no_page,
                    location,
                    highlight,
                },
            )
            .await?
        }
        Cmd::Find {
            query,
            notes,
            highlights,
            limit,
        } => {
            let source = match (notes, highlights) {
                (true, _) => Some(bookmole::SearchSource::Note),
                (_, true) => Some(bookmole::SearchSource::Highlight),
                _ => None,
            };
            commands::find::find(&engine, &query, source, limit, cli.quiet).await?
        }
        Cmd::Query {
            query,
            passages,
            notes,
            sort,
            limit,
            cursor,
            utc_offset,
            json,
        } => {
            let scope = match (passages, notes) {
                (true, _) => bookmole::query::Scope::Passages,
                (_, true) => bookmole::query::Scope::Notes,
                _ => bookmole::query::Scope::Items,
            };
            commands::query::run(
                &engine,
                commands::query::Args {
                    scope,
                    text: query,
                    sort,
                    limit,
                    cursor,
                    utc_offset_minutes: utc_offset,
                    json,
                    quiet: cli.quiet,
                },
            )
            .await?
        }
        Cmd::Ref { kind, id, json } => commands::refs::make(&engine, kind, &id, json).await?,
        Cmd::Passage { passage, json } => {
            commands::refs::show_passage(&engine, &passage, json).await?
        }
        Cmd::Events {
            after,
            follow,
            limit,
            json,
        } => {
            commands::events::run(
                &engine,
                commands::events::Args {
                    after,
                    follow,
                    limit,
                    json,
                    quiet: cli.quiet,
                },
            )
            .await?
        }
        Cmd::Notes { book, search } => {
            commands::note::list_or_search(&engine, book.as_deref(), search.as_deref(), cli.quiet)
                .await?
        }
        Cmd::Links { note, json } => {
            commands::links::links(&engine, &note, json, cli.quiet).await?
        }
        Cmd::Backlinks { kind, id, json } => {
            commands::links::backlinks(&engine, kind, &id, json, cli.quiet).await?
        }
        Cmd::Reflect(args) => commands::reflect::reflect(&engine, (&args).into()).await?,
        Cmd::Review(args) => commands::reflect::review(&engine, (&args).into()).await?,
        Cmd::Cite { note, highlight } => commands::reflect::cite(&engine, note, highlight).await?,
        Cmd::Rating { cmd } => match cmd {
            RatingCmd::Scale {
                min,
                max,
                step,
                name,
            } => commands::rating::scale(&engine, &name, min, max, step).await?,
            RatingCmd::Map {
                value,
                goodreads,
                scale,
            } => commands::rating::map(&engine, scale.as_deref(), value, goodreads).await?,
            RatingCmd::Show { scale } => commands::rating::show(&engine, scale.as_deref()).await?,
        },
        Cmd::Highlights { book } => commands::book::highlights(&engine, &book).await?,
        Cmd::Merge { src, dst, yes } => commands::book::merge(&engine, &src, &dst, yes).await?,
        Cmd::Goodreads { cmd } => match cmd {
            GoodreadsCmd::Import { path, dry_run, new } => {
                commands::goodreads::import(&engine, &path, dry_run, new).await?
            }
            GoodreadsCmd::Export { out } => commands::goodreads::export(&engine, &out).await?,
        },
        Cmd::Zotero { cmd } => match cmd {
            ZoteroCmd::Read { new, base } => commands::zotero::read(&engine, new, base).await?,
            ZoteroCmd::Link { key, book } => commands::zotero::link(&engine, &key, &book).await?,
        },
        Cmd::Calibre { cmd } => match cmd {
            CalibreCmd::Status => commands::calibre::status(&engine).await?,
            CalibreCmd::Convert {
                input,
                output,
                force,
            } => commands::calibre::convert(&engine, &input, &output, force).await?,
            CalibreCmd::Import {
                library,
                dry_run,
                new,
            } => commands::calibre::import(&engine, library, dry_run, new).await?,
        },
        Cmd::Files { cmd } => match cmd.unwrap_or(FilesCmd::Status) {
            FilesCmd::Status => commands::files::status(&engine).await?,
            FilesCmd::Home { home, yes } => {
                commands::files::home(&engine, home.as_deref(), yes).await?
            }
            FilesCmd::Location {
                path,
                default,
                adopt,
            } => commands::files::location(&engine, path.as_deref(), default, adopt).await?,
            FilesCmd::Add { book, path } => commands::files::add(&engine, &book, &path).await?,
            FilesCmd::List { book } => commands::files::list(&engine, book.as_deref()).await?,
            FilesCmd::Verify { book } => commands::files::verify(&engine, book.as_deref()).await?,
            FilesCmd::Unreferenced => commands::files::unreferenced(&engine).await?,
            FilesCmd::Remove { file, yes } => {
                commands::files::remove_of_no_book(&engine, &file, yes).await?;
            }
            FilesCmd::CopyFromCalibre { yes } => commands::files::copy(&engine, yes).await?,
            FilesCmd::Tidy { yes } => commands::files::tidy(&engine, yes).await?,
            FilesCmd::Transfers { book } => {
                commands::files::transfers(&engine, book.as_deref()).await?
            }
            FilesCmd::Fetch { book } => commands::files::fetch(&engine, &book).await?,
            FilesCmd::Drop { book, yes } => {
                commands::files::drop_copies(&engine, &book, yes).await?
            }
        },
        Cmd::Ko { cmd } => match cmd {
            KoCmd::Import { path, dry_run } => {
                commands::ko::import(&engine, &path, dry_run).await?
            }
            KoCmd::Pull { path, new } => commands::ko::pull(&engine, &path, new).await?,
            KoCmd::Link { path, book } => commands::ko::link(&engine, &path, &book).await?,
            KoCmd::Scan { path } => commands::ko::scan(&engine, path.as_deref()).await?,
            KoCmd::Watch => commands::ko::watch(&engine).await?,
            KoCmd::Stats { path } => commands::ko::stats(&engine, &path).await?,
            KoCmd::Listen { minutes } => commands::ko::listen(&engine, minutes).await?,
            KoCmd::Fetch { device } => commands::ko::fetch(&engine, &device).await?,
            KoCmd::Pair { code, host } => {
                commands::ko::pair(&engine, &code, host.as_deref()).await?
            }
            KoCmd::Plugin { cmd } => match cmd {
                PluginCmd::Status { path } => {
                    commands::ko::plugin_status(&engine, path.as_deref()).await?
                }
                PluginCmd::Install { path, yes } => {
                    commands::ko::plugin_install(&engine, path.as_deref(), yes).await?
                }
                PluginCmd::Uninstall { path } => {
                    commands::ko::plugin_uninstall(&engine, path.as_deref()).await?
                }
                PluginCmd::Rename { device, label } => {
                    commands::ko::plugin_rename(&engine, &device, &label).await?
                }
                PluginCmd::Forget { device } => {
                    commands::ko::plugin_forget(&engine, &device).await?
                }
            },
            KoCmd::Sync { path, all, books } => {
                commands::ko::sync(&engine, &path, all, &books).await?
            }
        },
        Cmd::Cards { cmd } => match cmd {
            CardsCmd::List { all } => commands::cards::list(&engine, all).await?,
            CardsCmd::Export { out, all, book } => {
                commands::cards::export(&engine, out.as_deref(), all, book.as_deref()).await?
            }
        },
        Cmd::Sync { cmd } => commands::sync::run(&engine, cmd, cli.quiet).await?,
        Cmd::Repl => repl::run(&engine).await?,
        Cmd::Config { .. } => unreachable!("handled before engine startup"),
    }
    Ok(())
}
