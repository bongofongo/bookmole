//! Preview (macOS): annotations inside a PDF, imported one-way as highlights with `origin =
//! preview`. Never writes to the PDF; words are refused rather than guessed.
//! A re-import removes vanished rows only after a complete scan of a single-path copy, and keeps
//! rows carrying bookmole's own data. Every loop is bounded by a named cap, never a file's count.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId};

use crate::copies::{CopyPlace, PlaceKind};
use crate::diagnostic::{Diagnostic, ErrorClass};
use crate::error::{EngineError, Result};
use crate::highlight_origin::{
    HighlightImportSummary, HighlightMark, HighlightOrigin, IdentityScope, ImportedHighlight,
    ImportedOutcome, PosKind,
};
use crate::pdf_content::ContentOps;
use crate::pdf_helper::Operation;
use crate::storage::Storage;

/// The largest file read, in a helper or not. lopdf holds the whole file and every object it
/// parses at once; a paper is a few megabytes, and a book scanned page by page may be past this
/// and is not read. The program checks it before a file goes to a helper.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Most one content stream, a page's or a form's, may inflate to.
pub(crate) const MAX_PAGE_CONTENT_BYTES: usize = 8 * 1024 * 1024;
/// Most content one page may inflate, its own and every form's it draws, each time it is drawn.
/// The streams of a chain of forms are held at once, so this also bounds what a page holds.
pub(crate) const MAX_PAGE_TOTAL_CONTENT_BYTES: usize = 32 * 1024 * 1024;
/// Operations read of one page, across its forms, when the words under its marks are wanted.
const MAX_MARK_PAGE_OPERATIONS: usize = 4_000_000;
/// Most content one file may inflate across pages; pages may share a stream and each decodes it
/// again.
const MAX_FILE_CONTENT_BYTES: usize = 128 * 1024 * 1024;
pub(crate) const MAX_FONT_BYTES: usize = 256 * 1024;
const MAX_FILE_FONT_BYTES: usize = 64 * 1024 * 1024;
const MAX_ANNOTATIONS: usize = 20_000;
/// `/Annots` entries looked at in one file, links and the rest included; past it the scan is
/// truncated.
const MAX_ANNOTATION_ENTRIES: usize = 200_000;
const MAX_QUADS: usize = 256;
/// Quads per file; without it the per-annotation and per-file annotation caps multiply to millions.
const MAX_FILE_QUADS: usize = 50_000;
const MAX_GLYPHS: usize = 400_000;
const MAX_UNMEASURED: usize = 100_000;
/// Forms left unread on one page whose boxes are kept; past it the whole page is unknown.
const MAX_SKIPPED_FORMS: usize = 4096;
pub(crate) const MAX_GSTATE_DEPTH: usize = 256;
/// Forms inside forms; a deeper chain is a loop.
pub(crate) const MAX_FORM_DEPTH: usize = 8;
/// Forms one page may draw, counting each time one is drawn. What they inflate is bounded by
/// [`MAX_PAGE_TOTAL_CONTENT_BYTES`]; this bounds forms that draw nothing.
pub(crate) const MAX_PAGE_FORMS: usize = 16_384;
/// What each drawing of a form is charged against the page's and the file's content bytes, on
/// top of what it inflates, so no number of forms that draw nothing is free.
pub(crate) const FORM_DRAW_BYTES: usize = 1024;
/// Fonts read in one file. Text in a font past it is text whose words are not known.
pub(crate) const MAX_FILE_FONTS: usize = 4096;
/// Glyph names looked up in lopdf's list in one file, past the ones this crate knows itself.
const MAX_LOOKED_UP_NAMES: usize = 4096;
/// Widths a composite font lists glyph by glyph.
const MAX_GLYPH_WIDTHS: usize = 65_536;
/// Entries read of a composite font's `/W`, and so the runs of glyphs it gives one width.
const MAX_WIDTH_ENTRIES: usize = 65_536;
/// A move of the pen along the line wider than this share of the font's size is a space between
/// words: a typeset space is a fifth of it at its tightest, a kern well under a tenth.
const WORD_GAP_EMS: f64 = 0.15;
/// A move back along the line by more than this many sizes starts other text; less is an accent
/// set over its letter.
const LINE_BACK_EMS: f64 = 2.0;
/// Glyph and run visits one file's extraction may make; an annotation crossing it is
/// `text_unavailable`.
const MAX_EXTRACTION_WORK: usize = 50_000_000;
const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Longest `/NM` taken as an identity; a longer one is ignored, not truncated, since truncated
/// names could collide.
const MAX_NAME_BYTES: usize = 256;
const MAX_DATE_BYTES: usize = 128;
/// Largest coordinate magnitude in points; bounds every number in `pos0` to nine characters.
const MAX_ABS_COORD: f64 = 100_000.0;
/// Longest `pos0`; a guard for a hand-built [`PdfScan`], dropping whole trailing quads.
const MAX_POS0_BYTES: usize = 24 * 1024;
/// Ranges of page labels read from one file. A file with more gives no page a label: a range
/// left unread would leave its pages the label of the range before it.
const MAX_LABEL_RANGES: usize = 4096;
/// Nodes of the page-label tree visited, which also ends a tree that points back into itself;
/// a file with more gives no page a label.
const MAX_LABEL_NODES: usize = 4096;
const MAX_LABEL_PREFIX_BYTES: usize = 64;
/// Longest run of one letter in an alphabetic label (`AAAA`); a longer one is no label.
const MAX_LABEL_LETTERS: i64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotKind {
    Highlight,
    Underline,
    StrikeOut,
    Text,
    FreeText,
}

impl AnnotKind {
    fn from_subtype(s: &[u8]) -> Option<AnnotKind> {
        Some(match s {
            b"Highlight" => AnnotKind::Highlight,
            b"Underline" => AnnotKind::Underline,
            b"StrikeOut" => AnnotKind::StrikeOut,
            b"Text" => AnnotKind::Text,
            b"FreeText" => AnnotKind::FreeText,
            _ => return None,
        })
    }

    pub fn tag(self) -> char {
        match self {
            AnnotKind::Highlight => 'h',
            AnnotKind::Underline => 'u',
            AnnotKind::StrikeOut => 's',
            AnnotKind::Text => 't',
            AnnotKind::FreeText => 'f',
        }
    }

    pub fn mark(self) -> HighlightMark {
        match self {
            AnnotKind::Highlight => HighlightMark::Highlight,
            AnnotKind::Underline => HighlightMark::Underline,
            AnnotKind::StrikeOut => HighlightMark::Strikeout,
            AnnotKind::Text => HighlightMark::Note,
            AnnotKind::FreeText => HighlightMark::Text,
        }
    }

    fn is_markup(self) -> bool {
        matches!(
            self,
            AnnotKind::Highlight | AnnotKind::Underline | AnnotKind::StrikeOut
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PdfAnnotation {
    /// 1-based.
    pub page: u32,
    /// The page as the file's `/PageLabels` number it; `None` where the file gives no label.
    pub page_label: Option<String>,
    pub kind: AnnotKind,
    pub name: Option<String>,
    pub rect: Option<[f64; 4]>,
    pub quads: Vec<[f64; 8]>,
    pub contents: Option<String>,
    pub made_at: Option<String>,
    pub color: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PdfScan {
    pub annotations: Vec<PdfAnnotation>,
    pub unparsed: usize,
    /// A mark may be missing from `annotations`, or a file-wide cap was reached. Words that
    /// could not be read under a mark do not set it: the mark is listed, with no `text`. With
    /// `unparsed`, read by [`PdfScan::is_complete`].
    pub truncated: bool,
}

impl PdfScan {
    /// Whether the scan is an authoritative list of the file's annotations. Only a complete scan may
    /// remove rows the file no longer holds.
    pub fn is_complete(&self) -> bool {
        !self.truncated && self.unparsed == 0
    }
}

/// `Err` is a typed [`Diagnostic`] (not a PDF, truncated, encrypted, too large), never a panic.
pub fn scan_pdf_annotations(
    path: &Path,
    reads: &Operation,
) -> std::result::Result<PdfScan, Diagnostic> {
    crate::pdf_helper::marks(path, reads)
}

/// [`scan_pdf_annotations`] in this process; `held_limit` as [`load_untrusted`] takes it.
pub(crate) fn marks_here(
    pdf: &Pdf<'_>,
    held_limit: Option<usize>,
) -> std::result::Result<PdfScan, Diagnostic> {
    let path = pdf.path;
    let doc = load_untrusted(pdf, held_limit)?;
    match crate::crash::catch(|| scan_document(&doc)) {
        Ok(scan) => Ok(scan),
        Err(_) => Err(Diagnostic::pdf_unreadable(
            path.to_path_buf(),
            ErrorClass::Parse,
            "malformed PDF",
        )),
    }
}

/// What a file larger than [`MAX_FILE_BYTES`], or holding more than
/// [`MAX_HELD_BYTES`] once loaded, is refused as.
pub(crate) const FILE_TOO_LARGE: &str = "too large to read";

/// Most a document read in this process may hold once loaded: its streams' bytes and its
/// objects', near enough. In a helper its heap cap bounds this instead.
pub const MAX_HELD_BYTES: usize = 256 << 20;

thread_local! {
    /// What the document loading on this thread holds so far, and the most it may.
    static HELD: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, usize::MAX)) };
}

/// Counts what a loading document holds, and keeps no more of it past its limit.
fn hold(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    let (held, limit) = HELD.get();
    let held = held.saturating_add(weight(object));
    HELD.set((held, limit));
    if held > limit {
        return None;
    }
    // lopdf keeps `object` itself for one at the top level of the file, and what is returned for
    // one inside an object stream, which is never a stream.
    let kept = match object {
        Object::Stream(_) => Object::Null,
        other => other.clone(),
    };
    Some((id, kept))
}

/// Near what `o` holds in memory, in bytes.
fn weight(o: &Object) -> usize {
    let entries = |d: &Dictionary| d.iter().map(|(k, v)| k.len() + weight(v)).sum::<usize>();
    std::mem::size_of::<Object>()
        + match o {
            Object::String(s, _) | Object::Name(s) => s.len(),
            Object::Array(a) => a.iter().map(weight).sum(),
            Object::Dictionary(d) => entries(d),
            Object::Stream(s) => s.content.len() + entries(&s.dict),
            _ => 0,
        }
}

/// A PDF opened to be read. What its file held when it was opened is what is read, once, and
/// its path only names it in what is said of it.
pub(crate) struct Pdf<'a> {
    pub path: &'a Path,
    file: std::fs::File,
    len: u64,
    modified: Option<std::time::SystemTime>,
    /// Whether the system refused a read of it as no property of the file: a call refused
    /// (`EPERM`) where it is open to be read.
    refused: std::cell::Cell<bool>,
}

impl<'a> Pdf<'a> {
    /// Opens the file at `path`, unless it is not a regular file or is past
    /// [`MAX_FILE_BYTES`]. A pipe or a device is refused unopened, and refused
    /// again should one be swapped in before it is opened, which then neither blocks nor takes a
    /// terminal.
    pub(crate) fn open(path: &'a Path) -> std::result::Result<Pdf<'a>, Diagnostic> {
        let seen = std::fs::metadata(path).map_err(|e| unreadable_at(path, &e))?;
        checked(path, &seen)?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY,
        );
        let file = options.open(path).map_err(|e| unreadable_at(path, &e))?;
        let opened = Seen::of(&file).map_err(|e| unreadable_at(path, &e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if opened.id != Some((seen.dev(), seen.ino())) {
                return Err(changed(path));
            }
        }
        Pdf::seen(file, path, &opened)
    }

    /// A file another process opened, refused unless it is a regular file within the limit.
    pub(crate) fn of(
        file: std::fs::File,
        path: &'a Path,
    ) -> std::result::Result<Pdf<'a>, Diagnostic> {
        let seen = Seen::of(&file).map_err(|e| unreadable_at(path, &e))?;
        Pdf::seen(file, path, &seen)
    }

    fn seen(
        file: std::fs::File,
        path: &'a Path,
        seen: &Seen,
    ) -> std::result::Result<Pdf<'a>, Diagnostic> {
        if !seen.regular {
            return Err(not_a_file(path));
        }
        if seen.len > MAX_FILE_BYTES {
            return Err(too_large(path));
        }
        Ok(Pdf {
            path,
            file,
            len: seen.len,
            modified: seen.modified,
            refused: std::cell::Cell::new(false),
        })
    }

    /// The folder at `path`, open, for a helper's probe to be handed as it is a file.
    #[cfg(feature = "internals")]
    pub(crate) fn folder(path: &'a Path) -> std::io::Result<Pdf<'a>> {
        let file = std::fs::File::open(path)?;
        let meta = file.metadata()?;
        Ok(Pdf {
            path,
            file,
            len: meta.len(),
            modified: meta.modified().ok(),
            refused: std::cell::Cell::new(false),
        })
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn file(&self) -> &std::fs::File {
        &self.file
    }

    /// Its length and when it last changed, as it was opened.
    pub(crate) fn stamp(&self) -> (u64, Option<std::time::SystemTime>) {
        (self.len, self.modified)
    }

    /// Whether the system refused a read of it as no property of the file: in a helper, its
    /// sandbox refusing a call the read needs.
    pub(crate) fn refused(&self) -> bool {
        self.refused.get()
    }

    /// All it holds, from its start. Refused if it grew, shrank or changed while it was read.
    pub(crate) fn bytes(&self) -> std::result::Result<Vec<u8>, Diagnostic> {
        let len = usize::try_from(self.len).map_err(|_| too_large(self.path))?;
        let mut bytes = vec![0; len + 1];
        let mut read = 0;
        let unreadable = |e: std::io::Error| {
            #[cfg(unix)]
            if e.raw_os_error() == Some(nix::libc::EPERM) {
                self.refused.set(true);
            }
            unreadable_at(self.path, &e)
        };
        while read < bytes.len() {
            match read_at(&self.file, &mut bytes[read..], read as u64) {
                Ok(0) => break,
                Ok(n) => read += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(unreadable(e)),
            }
        }
        let after = Seen::of(&self.file).map_err(unreadable)?;
        if read != len || after.len != self.len || after.modified != self.modified {
            return Err(changed(self.path));
        }
        bytes.truncate(len);
        Ok(bytes)
    }
}

/// What an open file's descriptor tells of it.
struct Seen {
    regular: bool,
    len: u64,
    modified: Option<std::time::SystemTime>,
    /// Unix: its device and inode.
    #[cfg_attr(not(unix), allow(dead_code))]
    id: Option<(u64, u64)>,
}

impl Seen {
    /// On Linux by `fstat` itself, which a helper's filter lets through: the C library builds its
    /// `fstat` on calls that take a path, which the filter refuses.
    #[cfg(target_os = "linux")]
    fn of(file: &std::fs::File) -> std::io::Result<Seen> {
        use nix::libc;
        use std::os::fd::AsRawFd;
        use std::time::{Duration, UNIX_EPOCH};
        let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: the kernel writes the descriptor's `struct stat`, as `libc::stat` lays it out on
        // this machine, to `st`, which outlives the call; it reads nothing.
        if unsafe { libc::syscall(libc::SYS_fstat, file.as_raw_fd(), st.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: written whole by the call, and zeroed before it.
        let st = unsafe { st.assume_init() };
        let whole = Duration::from_secs(st.st_mtime.unsigned_abs());
        let modified = if st.st_mtime >= 0 {
            UNIX_EPOCH.checked_add(whole)
        } else {
            UNIX_EPOCH.checked_sub(whole)
        }
        .and_then(|t| {
            t.checked_add(Duration::from_nanos(
                u64::try_from(st.st_mtime_nsec).unwrap_or(0),
            ))
        });
        Ok(Seen {
            regular: st.st_mode & libc::S_IFMT == libc::S_IFREG,
            len: u64::try_from(st.st_size).unwrap_or(0),
            modified,
            id: Some((st.st_dev, st.st_ino)),
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn of(file: &std::fs::File) -> std::io::Result<Seen> {
        let meta = file.metadata()?;
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(not(unix))]
        let id = None;
        Ok(Seen {
            regular: meta.is_file(),
            len: meta.len(),
            modified: meta.modified().ok(),
            id,
        })
    }
}

fn checked(path: &Path, meta: &std::fs::Metadata) -> std::result::Result<(), Diagnostic> {
    if !meta.is_file() {
        return Err(not_a_file(path));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(too_large(path));
    }
    Ok(())
}

fn not_a_file(path: &Path) -> Diagnostic {
    Diagnostic::pdf_unreadable(path.to_path_buf(), ErrorClass::Io, "not a file")
}

fn read_at(file: &std::fs::File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_at(file, buf, at);
    #[cfg(windows)]
    return std::os::windows::fs::FileExt::seek_read(file, buf, at);
}

fn unreadable_at(path: &Path, e: &std::io::Error) -> Diagnostic {
    Diagnostic::pdf_unreadable(
        path.to_path_buf(),
        ErrorClass::Io,
        format!("cannot read: {}", e.kind()),
    )
}

fn too_large(path: &Path) -> Diagnostic {
    Diagnostic::pdf_unreadable(path.to_path_buf(), ErrorClass::Other, FILE_TOO_LARGE)
}

fn changed(path: &Path) -> Diagnostic {
    Diagnostic::pdf_unreadable(
        path.to_path_buf(),
        ErrorClass::Io,
        "changed while it was read",
    )
}

/// Loads a PDF from bytes nobody vouches for, within this module's size caps and, given
/// `held_limit`, holding no more than that once loaded. `Err` is a typed [`Diagnostic`] (not a
/// PDF, truncated, encrypted, too large), never a panic.
pub(crate) fn load_untrusted(
    pdf: &Pdf<'_>,
    held_limit: Option<usize>,
) -> std::result::Result<Document, Diagnostic> {
    let path = pdf.path;
    let unreadable = |class: ErrorClass, detail: String| {
        Diagnostic::pdf_unreadable(path.to_path_buf(), class, detail)
    };
    let bytes = measured(pdf)?;
    let options = LoadOptions {
        max_decompressed_size: Some(MAX_STREAM_BYTES),
        filter: held_limit.map(|_| hold as lopdf::FilterFunc),
        ..Default::default()
    };
    HELD.set((0, held_limit.unwrap_or(usize::MAX)));
    // lopdf parses untrusted bytes; a panic inside it becomes a diagnostic.
    let loaded = crate::crash::catch(|| Document::load_mem_with_options(&bytes, options));
    let (held, limit) = HELD.get();
    if held > limit {
        return Err(unreadable(ErrorClass::Other, FILE_TOO_LARGE.into()));
    }
    let doc = match loaded {
        Ok(Ok(doc)) => doc,
        Ok(Err(e)) => {
            let text = e.to_string().to_ascii_lowercase();
            if text.contains("encrypt") || text.contains("password") || text.contains("decrypt") {
                return Err(Diagnostic::pdf_encrypted(path.to_path_buf()));
            }
            return Err(unreadable(ErrorClass::Parse, "not a readable PDF".into()));
        }
        Err(_) => return Err(unreadable(ErrorClass::Parse, "malformed PDF".into())),
    };
    if doc.trailer.has(b"Encrypt") && !doc.was_encrypted() {
        return Err(Diagnostic::pdf_encrypted(path.to_path_buf()));
    }
    Ok(doc)
}

/// Why [`load_untrusted`] gives no document for a file, where it gives none: on a desktop as a
/// helper finds it.
pub(crate) fn refusal(path: &Path, reads: &Operation) -> Option<Diagnostic> {
    crate::pdf_helper::refusal(path, reads)
}

/// A PDF's bytes, read within this module's size caps and measured as lopdf would load them.
fn measured(pdf: &Pdf<'_>) -> std::result::Result<Vec<u8>, Diagnostic> {
    let path = pdf.path;
    let unreadable = |class: ErrorClass, detail: String| {
        Diagnostic::pdf_unreadable(path.to_path_buf(), class, detail)
    };
    let bytes = pdf.bytes()?;
    // A panic inside the measure becomes a diagnostic.
    match crate::crash::catch(|| crate::pdf_measure::measure(&bytes, MAX_STREAM_BYTES)) {
        Ok(Ok(())) => Ok(bytes),
        Ok(Err(crate::pdf_measure::Unmeasured::Encrypted)) => {
            Err(Diagnostic::pdf_encrypted(path.to_path_buf()))
        }
        Ok(Err(crate::pdf_measure::Unmeasured::TooLarge)) => {
            Err(unreadable(ErrorClass::Other, "too complex to read".into()))
        }
        Err(_) => Err(unreadable(ErrorClass::Parse, "malformed PDF".into())),
    }
}

pub(crate) struct Budget {
    quads: usize,
    work: usize,
    pub(crate) content_bytes: usize,
    pub(crate) font_bytes: usize,
}

impl Budget {
    pub(crate) fn new() -> Budget {
        Budget {
            quads: MAX_FILE_QUADS,
            work: MAX_EXTRACTION_WORK,
            content_bytes: MAX_FILE_CONTENT_BYTES,
            font_bytes: MAX_FILE_FONT_BYTES,
        }
    }
}

/// Takes `n` from `left`; where it holds less, `left` is spent to nothing and the answer is
/// `false`.
pub(crate) fn take(left: &mut usize, n: usize) -> bool {
    if n > *left {
        *left = 0;
        false
    } else {
        *left -= n;
        true
    }
}

/// Decodes a stream to at most `cap` bytes, charging `left` its bytes as written or as every
/// filter it names decodes them, whichever is more: a stream that inflates to nothing still
/// takes its whole length to inflate, and each filter of a chain all it writes, so decoding it
/// again and again is not free. `None`, decoding nothing, where `left` does not hold its bytes
/// as written; a decoding that fails is charged what it may have inflated, and one whose
/// predictor is too wide fails unread.
pub(crate) fn decode_charged(
    s: &lopdf::Stream,
    cap: usize,
    left: &mut usize,
) -> Option<lopdf::Result<Vec<u8>>> {
    let written = s.content.len();
    let past = |limit: usize| -> Option<lopdf::Result<Vec<u8>>> {
        Some(Err(
            lopdf::DecompressError::MemoryLimitExceeded { limit }.into()
        ))
    };
    // A stream with no filter is refused by its length alone, at no cost.
    if written > cap && s.dict.get(b"Filter").is_err() {
        return past(cap);
    }
    if !take(left, written) {
        return None;
    }
    let room = written.saturating_add(*left);
    let Some((decoded, inflated)) = crate::pdf_measure::decode_layers(s, cap.min(room), room)
    else {
        return past(cap);
    };
    take(left, inflated.saturating_sub(written));
    Some(decoded)
}

fn annotation_contents(doc: &Document, dict: &Dictionary) -> Option<String> {
    dict.get(b"Contents")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(string_of)
        .map(|s| without_controls(&cap_text(&pdf_text(head(s, 2 * MAX_TEXT_BYTES + 3)))))
        .filter(|s| !s.trim().is_empty())
}

fn annotation_name(doc: &Document, dict: &Dictionary) -> Option<String> {
    dict.get(b"NM")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(string_of)
        .filter(|b| b.len() <= MAX_NAME_BYTES)
        .map(|b| without_controls(&pdf_text(b)))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn scan_document(doc: &Document) -> PdfScan {
    let mut scan = PdfScan::default();
    let mut budget = Budget::new();
    let mut fonts = FontCache::default();
    let labels = page_label_ranges(doc);
    let mut listed = Listed {
        arrays: HashSet::new(),
        entries_left: MAX_ANNOTATION_ENTRIES,
    };
    // Never `get_pages`: it reserves room for every page the tree's `/Count`s claim.
    for (i, page_id) in doc.page_iter().enumerate() {
        let page_no = u32::try_from(i + 1).unwrap_or(u32::MAX);
        let (annots, cut) = page_annotations(doc, page_id, &mut listed);
        if cut {
            scan.truncated = true;
        }
        if annots.is_empty() {
            if cut {
                break;
            }
            continue;
        }
        let page_label = page_label(&labels, page_no);
        let bounds = page_bounds(doc, page_id);
        let mut glyphs: Option<PageGlyphs> = None;
        for dict in annots {
            let Some(kind) = dict
                .get(b"Subtype")
                .ok()
                .and_then(|o| deref(doc, o))
                .and_then(|o| o.as_name().ok())
                .and_then(AnnotKind::from_subtype)
            else {
                continue;
            };
            if scan.annotations.len() >= MAX_ANNOTATIONS {
                scan.unparsed += 1;
                scan.truncated = true;
                continue;
            }
            let rect = dict
                .get(b"Rect")
                .ok()
                .and_then(|o| number_array(doc, o, 4))
                .map(|v| [v[0], v[1], v[2], v[3]])
                .filter(|r| bounds.holds_all(r));
            let mut quads: Vec<[f64; 8]> = Vec::new();
            if kind.is_markup() {
                if let Some(v) = dict
                    .get(b"QuadPoints")
                    .ok()
                    .and_then(|o| number_array(doc, o, 0))
                {
                    quads = v
                        .chunks_exact(8)
                        .take(MAX_QUADS)
                        .map(|c| [c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]])
                        .collect();
                }
                // All or nothing: one quad off the page makes the rest suspect.
                if !quads.iter().all(|q| bounds.holds_all(q)) {
                    quads.clear();
                }
                if quads.len() > budget.quads {
                    scan.unparsed += 1;
                    scan.truncated = true;
                    continue;
                }
                budget.quads -= quads.len();
            }
            let contents = annotation_contents(doc, dict);
            let text = if kind.is_markup() && !quads.is_empty() {
                let g = glyphs
                    .get_or_insert_with(|| page_glyphs(doc, page_id, &mut fonts, &mut budget));
                text_under(g, &quads, &mut budget.work)
            } else {
                None
            };
            let placeless = if kind.is_markup() {
                quads.is_empty() && rect.is_none()
            } else {
                contents.is_none()
            };
            if placeless {
                scan.unparsed += 1;
                continue;
            }
            scan.annotations.push(PdfAnnotation {
                page: page_no,
                page_label: page_label.clone(),
                kind,
                name: annotation_name(doc, dict),
                rect,
                quads,
                contents,
                made_at: dict
                    .get(b"M")
                    .ok()
                    .and_then(|o| deref(doc, o))
                    .and_then(string_of)
                    .and_then(|b| pdf_date(&pdf_text(head(b, MAX_DATE_BYTES)))),
                color: dict
                    .get(b"C")
                    .ok()
                    .and_then(|o| number_array(doc, o, 0))
                    .and_then(|v| color_hex(&v)),
                text,
            });
        }
    }
    // A file-wide budget spent to zero means something was refused for want of it.
    scan.truncated |= budget.work == 0 || budget.content_bytes == 0 || budget.font_bytes == 0;
    tracing::debug!(
        annotations = scan.annotations.len(),
        unparsed = scan.unparsed,
        truncated = scan.truncated,
        "read pdf annotations"
    );
    scan
}

/// One entry of a file's `/PageLabels`: how pages are numbered from the page at `first` on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LabelRange {
    /// 0-based index of the first page it covers.
    first: u32,
    /// `D`, `R`, `r`, `A` or `a`; `None` is a label of the prefix alone.
    style: Option<u8>,
    prefix: String,
    /// The number the first page takes.
    start: i64,
}

/// The file's page-label ranges by first page; none where it declares none or more than this
/// module reads. A range that is not well formed gives its pages no label, rather than leaving
/// them the label of the range before it.
fn page_label_ranges(doc: &Document) -> Vec<LabelRange> {
    page_label_ranges_counted(doc).0
}

/// [`page_label_ranges`], and how many nodes and pairs it looked at to read them.
fn page_label_ranges_counted(doc: &Document) -> (Vec<LabelRange>, usize) {
    let Some(root) = doc.catalog().ok().and_then(|c| c.get(b"PageLabels").ok()) else {
        return (Vec::new(), 0);
    };
    let mut ranges: Vec<(u32, Option<LabelRange>)> = Vec::new();
    let mut nodes = vec![root];
    let mut seen: HashSet<ObjectId> = HashSet::new();
    // Every node put on the stack and every pair looked at is counted, read or not: a file
    // spends the caps, never the reader's time.
    let (mut pushed, mut pairs, mut looked) = (1usize, 0usize, 0usize);
    while let Some(node) = nodes.pop() {
        looked += 1;
        if let Object::Reference(id) = node
            && !seen.insert(*id)
        {
            continue;
        }
        let Some(node) = deref(doc, node).and_then(|o| o.as_dict().ok()) else {
            continue;
        };
        if let Some(Object::Array(nums)) = node.get(b"Nums").ok().and_then(|o| deref(doc, o)) {
            for pair in nums.chunks_exact(2) {
                pairs += 1;
                looked += 1;
                if pairs > MAX_LABEL_RANGES {
                    return (Vec::new(), looked);
                }
                let Some(first) = number(doc, &pair[0])
                    .filter(|n| n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(n))
                    .map(|n| n as u32)
                else {
                    continue;
                };
                ranges.push((first, label_range(doc, first, &pair[1])));
            }
        }
        if let Some(Object::Array(kids)) = node.get(b"Kids").ok().and_then(|o| deref(doc, o)) {
            pushed = pushed.saturating_add(kids.len());
            if pushed > MAX_LABEL_NODES {
                return (Vec::new(), looked);
            }
            nodes.extend(kids.iter());
        }
    }
    ranges.sort_by_key(|(first, _)| *first);
    ranges.dedup_by_key(|(first, _)| *first);
    let ranges = ranges
        .into_iter()
        .map(|(first, range)| {
            range.unwrap_or(LabelRange {
                first,
                style: None,
                prefix: String::new(),
                start: 1,
            })
        })
        .collect();
    (ranges, looked)
}

fn label_range(doc: &Document, first: u32, o: &Object) -> Option<LabelRange> {
    let dict = deref(doc, o)?.as_dict().ok()?;
    let style = match dict.get(b"S").ok().and_then(|o| deref(doc, o)) {
        None => None,
        Some(o) => match o.as_name().ok()? {
            [s @ (b'D' | b'R' | b'r' | b'A' | b'a')] => Some(*s),
            _ => return None,
        },
    };
    let prefix = match dict.get(b"P").ok().and_then(|o| deref(doc, o)) {
        None => String::new(),
        Some(o) => {
            let bytes = string_of(o)?;
            if bytes.len() > MAX_LABEL_PREFIX_BYTES {
                return None;
            }
            pdf_text(bytes)
                .chars()
                .filter(|c| !c.is_control())
                .collect()
        }
    };
    let start = match dict.get(b"St").ok() {
        None => 1,
        Some(o) => number(doc, o)
            .filter(|n| n.fract() == 0.0 && (1.0..=f64::from(u32::MAX)).contains(n))
            .map(|n| n as i64)?,
    };
    Some(LabelRange {
        first,
        style,
        prefix,
        start,
    })
}

/// The label of the 1-based page `page_no`, or `None` where no range covers it or its range
/// gives it an empty or unwritable label.
fn page_label(ranges: &[LabelRange], page_no: u32) -> Option<String> {
    let index = page_no.checked_sub(1)?;
    let range = ranges.iter().rev().find(|r| r.first <= index)?;
    let n = range.start + i64::from(index - range.first);
    let number = match range.style {
        None => String::new(),
        Some(b'D') => n.to_string(),
        Some(b'R') => roman(n)?,
        Some(b'r') => roman(n)?.to_lowercase(),
        Some(b'A') => letters(n, b'A')?,
        Some(b'a') => letters(n, b'a')?,
        Some(_) => return None,
    };
    let label = format!("{}{number}", range.prefix);
    let label = label.trim();
    (!label.is_empty()).then(|| label.to_string())
}

fn roman(n: i64) -> Option<String> {
    if !(1..=3999).contains(&n) {
        return None;
    }
    const PARTS: [(i64, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut n = n;
    let mut out = String::new();
    for (value, numeral) in PARTS {
        while n >= value {
            out.push_str(numeral);
            n -= value;
        }
    }
    Some(out)
}

/// `A` to `Z`, then `AA` to `ZZ`, and so on, as PDF numbers pages by letter.
fn letters(n: i64, a: u8) -> Option<String> {
    if n < 1 {
        return None;
    }
    let repeat = (n - 1) / 26 + 1;
    if repeat > MAX_LABEL_LETTERS {
        return None;
    }
    let letter = char::from(a + ((n - 1) % 26) as u8);
    Some(std::iter::repeat_n(letter, repeat as usize).collect())
}

/// The `/Annots` arrays one file's scan has walked, and the entries it may still look at.
struct Listed {
    /// By address: pages that share one array share its annotations, which are listed with the
    /// first page that names them.
    arrays: HashSet<usize>,
    entries_left: usize,
}

/// The annotation dictionaries a page lists, and whether [`MAX_ANNOTATION_ENTRIES`] cut them
/// short.
fn page_annotations<'a>(
    doc: &'a Document,
    page_id: ObjectId,
    listed: &mut Listed,
) -> (Vec<&'a Dictionary>, bool) {
    let Ok(page) = doc.get_dictionary(page_id) else {
        return (Vec::new(), false);
    };
    let Some(Object::Array(items)) = page.get(b"Annots").ok().and_then(|o| deref(doc, o)) else {
        return (Vec::new(), false);
    };
    if items.is_empty() || !listed.arrays.insert(items.as_ptr() as usize) {
        return (Vec::new(), false);
    }
    let looked = items.len().min(listed.entries_left);
    listed.entries_left -= looked;
    let dicts = items
        .iter()
        .take(looked)
        .filter_map(|o| deref(doc, o))
        .filter_map(|o| o.as_dict().ok())
        .collect();
    (dicts, looked < items.len())
}

pub(crate) fn deref<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Object> {
    doc.dereference(o).ok().map(|(_, o)| o)
}

pub(crate) fn string_of(o: &Object) -> Option<&[u8]> {
    match o {
        Object::String(b, _) => Some(b),
        _ => None,
    }
}

/// At most the first `n` bytes: cut before decoding so a string's length never sizes an allocation.
pub(crate) fn head(b: &[u8], n: usize) -> &[u8] {
    &b[..b.len().min(n)]
}

#[derive(Debug, Clone, Copy)]
struct Bounds {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Bounds {
    const ALL: Bounds = Bounds {
        x0: -MAX_ABS_COORD,
        y0: -MAX_ABS_COORD,
        x1: MAX_ABS_COORD,
        y1: MAX_ABS_COORD,
    };

    fn holds_all(&self, v: &[f64]) -> bool {
        v.chunks_exact(2).all(|p| {
            let (x, y) = (p[0], p[1]);
            x.is_finite()
                && y.is_finite()
                && (self.x0..=self.x1).contains(&x)
                && (self.y0..=self.y1).contains(&y)
        })
    }
}

fn inherited<'a>(doc: &'a Document, page_id: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut dict = doc.get_dictionary(page_id).ok()?;
    // The page tree is shallow; a deeper chain is a loop.
    for _ in 0..32 {
        if let Ok(o) = dict.get(key) {
            return deref(doc, o);
        }
        dict = dict
            .get(b"Parent")
            .ok()
            .and_then(|o| deref(doc, o))
            .and_then(|o| o.as_dict().ok())?;
    }
    None
}

fn page_bounds(doc: &Document, page_id: ObjectId) -> Bounds {
    let Some(b) = inherited(doc, page_id, b"MediaBox").and_then(|o| number_array(doc, o, 4)) else {
        return Bounds::ALL;
    };
    if b.iter().any(|v| v.abs() > MAX_ABS_COORD) {
        return Bounds::ALL;
    }
    let (x0, x1) = (b[0].min(b[2]), b[0].max(b[2]));
    let (y0, y1) = (b[1].min(b[3]), b[1].max(b[3]));
    let margin = (x1 - x0).max(y1 - y0);
    if margin <= 0.0 {
        return Bounds::ALL;
    }
    Bounds {
        x0: (x0 - margin).max(-MAX_ABS_COORD),
        y0: (y0 - margin).max(-MAX_ABS_COORD),
        x1: (x1 + margin).min(MAX_ABS_COORD),
        y1: (y1 + margin).min(MAX_ABS_COORD),
    }
}

pub(crate) fn number(doc: &Document, o: &Object) -> Option<f64> {
    match deref(doc, o)? {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(f64::from(*r)),
        _ => None,
    }
}

/// A flat array of finite numbers (`len` 0 means any length); one non-finite member rejects it.
pub(crate) fn number_array(doc: &Document, o: &Object, len: usize) -> Option<Vec<f64>> {
    let Object::Array(items) = deref(doc, o)? else {
        return None;
    };
    if len != 0 && items.len() != len {
        return None;
    }
    let v: Option<Vec<f64>> = items
        .iter()
        .take(MAX_QUADS * 8)
        .map(|i| number(doc, i).filter(|n| n.is_finite()))
        .collect();
    v.filter(|v| !v.is_empty())
}

/// A PDF text string: UTF-16BE or UTF-8 with a BOM, else PDFDocEncoding read as Latin-1.
pub(crate) fn pdf_text(b: &[u8]) -> String {
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    b.iter().map(|&c| c as char).collect()
}

/// What a reader wrote, without the controls a file may put in it: a line break, written in any
/// of the ways PDF writes one, stays a line break, and a tab a tab.
fn without_controls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn cap_text(s: &str) -> String {
    if s.len() <= MAX_TEXT_BYTES {
        return s.to_string();
    }
    let mut end = MAX_TEXT_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn color_hex(v: &[f64]) -> Option<String> {
    let c = |x: f64| x.clamp(0.0, 1.0);
    let (r, g, b) = match v {
        [g] => (c(*g), c(*g), c(*g)),
        [r, g, b] => (c(*r), c(*g), c(*b)),
        [cy, m, y, k] => (
            (1.0 - c(*cy)) * (1.0 - c(*k)),
            (1.0 - c(*m)) * (1.0 - c(*k)),
            (1.0 - c(*y)) * (1.0 - c(*k)),
        ),
        _ => return None,
    };
    let byte = |x: f64| (x * 255.0).round() as u8;
    Some(format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b)))
}

/// `D:YYYYMMDDHHmmSSOHH'mm'` to UTC `YYYY-MM-DD HH:MM:SS`; a stamp that is not one is kept as
/// written. One of year 0, or that its zone carries out of years 1 to 9999, is no date.
fn pdf_date(raw: &str) -> Option<String> {
    match parse_pdf_date(raw) {
        Some(at) if at.year() >= 1 && at.year() <= 9999 => Some(format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second()
        )),
        Some(_) => None,
        None => Some(raw.trim().chars().take(64).collect()),
    }
}

/// The stamp's time in UTC; `None` where it is not one. A zone that carries it past what the
/// calendar holds gives year 0.
fn parse_pdf_date(raw: &str) -> Option<time::PrimitiveDateTime> {
    let s = raw.trim().strip_prefix("D:").unwrap_or(raw.trim());
    let digits = |from: usize, len: usize, default: i64| -> Option<i64> {
        match s.get(from..from + len) {
            Some(d) if d.bytes().all(|b| b.is_ascii_digit()) => d.parse().ok(),
            Some(_) => None,
            None => Some(default),
        }
    };
    if s.len() < 4 {
        return None;
    }
    let (y, mo, d) = (digits(0, 4, 0)?, digits(4, 2, 1)?, digits(6, 2, 1)?);
    let (h, mi, se) = (digits(8, 2, 0)?, digits(10, 2, 0)?, digits(12, 2, 0)?);
    let month = time::Month::try_from(u8::try_from(mo).ok()?).ok()?;
    let date = time::Date::from_calendar_date(i32::try_from(y).ok()?, month, u8::try_from(d).ok()?)
        .ok()?;
    let clock = time::Time::from_hms(
        u8::try_from(h).ok()?,
        u8::try_from(mi).ok()?,
        u8::try_from(se).ok()?,
    )
    .ok()?;
    let mut at = time::PrimitiveDateTime::new(date, clock);
    if let Some(tz) = s.get(14..).filter(|t| !t.is_empty()) {
        let sign = match tz.as_bytes().first() {
            Some(b'+') => 1,
            Some(b'-') => -1,
            Some(b'Z' | b'z') => 0,
            _ => return None,
        };
        if sign != 0 {
            let nums: Vec<i64> = tz
                .get(1..)?
                .split(|c: char| !c.is_ascii_digit())
                .filter(|p| !p.is_empty())
                .filter_map(|p| p.parse().ok())
                .collect();
            let (oh, om) = match nums.as_slice() {
                [hm] if *hm >= 100 => (hm / 100, hm % 100),
                [hh] => (*hh, 0),
                [hh, mm, ..] => (*hh, *mm),
                [] => (0, 0),
            };
            if oh > 23 || om > 59 {
                return None;
            }
            match at.checked_sub(time::Duration::minutes(sign * (oh * 60 + om))) {
                Some(moved) => at = moved,
                None => {
                    return time::Date::MIN
                        .replace_year(0)
                        .ok()
                        .map(time::Date::midnight);
                }
            }
        }
    }
    Some(at)
}

struct Glyph {
    /// The middle of the glyph's body on the page.
    cx: f64,
    cy: f64,
    /// Where the pen is before and after it. Text runs whichever way its matrix turns it, so
    /// a gap is measured from one glyph's `end` to the next one's `start` along `dir`.
    start: (f64, f64),
    end: (f64, f64),
    /// The unit direction the pen moves in.
    dir: (f32, f32),
    /// The font's size on the page.
    em: f64,
    /// Order in the content stream, which is reading order within a line.
    seq: u32,
    ch: char,
}

/// Whether `ch` belongs to a script written right to left. Its glyphs are drawn in an order
/// this module cannot turn back into reading order, so a mark over them states no words.
fn right_to_left(ch: char) -> bool {
    matches!(u32::from(ch),
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x1_0800..=0x1_0FFF | 0x1_E800..=0x1_EFFF)
}

/// Text whose words are not known: where it starts, and the unit direction it runs in.
struct Unread {
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
}

impl Unread {
    /// Whether the text, running on from its start, enters the box.
    fn crosses(&self, x0: f64, x1: f64, y0: f64, y1: f64) -> bool {
        let (mut near, mut far) = (0.0_f64, f64::INFINITY);
        for (at, d, lo, hi) in [(self.x, self.dx, x0, x1), (self.y, self.dy, y0, y1)] {
            if d.abs() < 1e-9 {
                if at < lo || at > hi {
                    return false;
                }
            } else {
                let (a, b) = ((lo - at) / d, (hi - at) / d);
                near = near.max(a.min(b));
                far = far.min(a.max(b));
            }
        }
        near <= far
    }
}

#[derive(Default)]
struct PageGlyphs {
    /// Sorted by `cy`.
    glyphs: Vec<Glyph>,
    unread: Vec<Unread>,
    /// Boxes inside which a form drew that was not read. A mark touching one states no words;
    /// the rest of the page is read as it stands.
    skipped: Vec<[f64; 4]>,
    /// Words anywhere on the page may be missing, so none of its quads can claim all of theirs.
    broken: bool,
}

impl PageGlyphs {
    const BROKEN: PageGlyphs = PageGlyphs {
        glyphs: Vec::new(),
        unread: Vec::new(),
        skipped: Vec::new(),
        broken: true,
    };
}

#[derive(Clone, Copy)]
pub(crate) struct Mat(pub(crate) [f64; 6]);

impl Mat {
    pub(crate) const ID: Mat = Mat([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    pub(crate) fn translate(x: f64, y: f64) -> Mat {
        Mat([1.0, 0.0, 0.0, 1.0, x, y])
    }
    /// `self` applied first, then `o` (row-vector convention).
    pub(crate) fn then(self, o: Mat) -> Mat {
        let (a, b) = (self.0, o.0);
        Mat([
            a[0] * b[0] + a[1] * b[2],
            a[0] * b[1] + a[1] * b[3],
            a[2] * b[0] + a[3] * b[2],
            a[2] * b[1] + a[3] * b[3],
            a[4] * b[0] + a[5] * b[2] + b[4],
            a[4] * b[1] + a[5] * b[3] + b[5],
        ])
    }
    pub(crate) fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            x * self.0[0] + y * self.0[2] + self.0[4],
            x * self.0[1] + y * self.0[3] + self.0[5],
        )
    }
}

/// What a font's codes read as.
enum Reads<'a> {
    Encoding(lopdf::Encoding<'a>),
    /// A simple font's own table, read from its program.
    Table(Box<[Option<char>; 256]>),
    /// A simple font's map to Unicode, and for the codes it leaves out the encoding the font
    /// names.
    Mapped(lopdf::Encoding<'static>, Box<[Option<char>; 256]>),
}

impl Reads<'_> {
    /// Writes what `code` reads as; `false` where the font does not say.
    fn write(&self, code: &[u8], out: &mut String) -> bool {
        let mapped = |e: &lopdf::Encoding<'_>, out: &mut String| {
            e.write_to_string(code, out).is_ok() && !out.is_empty() && !out.contains('\u{FFFD}')
        };
        let table = |t: &[Option<char>; 256], out: &mut String| match code {
            [c] => t[usize::from(*c)].map(|ch| out.push(ch)).is_some(),
            _ => false,
        };
        match self {
            Reads::Encoding(e) => mapped(e, out),
            Reads::Table(t) => table(t, out),
            Reads::Mapped(e, t) => {
                mapped(e, out) || {
                    out.clear();
                    table(t, out)
                }
            }
        }
    }
}

/// Whether `ch` may stand in a mark's words. A control, a format character (which shows nothing,
/// or turns text around), the grapheme joiner, a private code point, a noncharacter and the
/// replacement character say nothing a reader could read, and a font that gives one for a code
/// is read as giving none.
fn readable_char(ch: char) -> bool {
    let c = u32::from(ch);
    !(ch.is_control()
        || is_format(c)
        || c == 0x034F
        || matches!(c, 0xE000..=0xF8FF | 0xF_0000..=0x10_FFFF | 0xFDD0..=0xFDEF | 0xFFFD)
        || c & 0xFFFE == 0xFFFE)
}

/// Unicode's format characters, general category `Cf`.
fn is_format(c: u32) -> bool {
    matches!(
        c,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x1_10BD
            | 0x1_10CD
            | 0x1_3430..=0x1_343F
            | 0x1_BCA0..=0x1_BCA3
            | 0x1_D173..=0x1_D17A
            | 0xE_0001
            | 0xE_0020..=0xE_007F
    )
}

struct FontInfo<'a> {
    reads: Option<Reads<'a>>,
    widths: Option<Widths>,
    /// Two bytes a glyph: a composite font whose codes are glyph numbers.
    wide: bool,
    /// What one unit of a width is along the line, in units of the font's size: a thousandth,
    /// or for a Type 3 font what its `/FontMatrix` makes it.
    scale: f64,
}

impl FontInfo<'_> {
    const UNMEASURED: FontInfo<'static> = FontInfo {
        reads: None,
        widths: None,
        wide: false,
        scale: 0.001,
    };
}

pub(crate) enum Widths {
    Fixed(f64),
    Table {
        first: i64,
        widths: Vec<f64>,
        missing: f64,
    },
    /// A composite font's widths by glyph number: those listed one by one, and the runs of
    /// glyphs given one width, sorted and apart from one another.
    ByGlyph {
        listed: HashMap<u32, f64>,
        ranges: Vec<(u32, u32, f64)>,
        missing: f64,
    },
}

impl Widths {
    pub(crate) fn of(&self, code: u32) -> f64 {
        match self {
            Widths::Fixed(w) => *w,
            Widths::Table {
                first,
                widths,
                missing,
            } => {
                // `/FirstChar` is whatever the file says, as far from the code as it likes.
                i64::from(code)
                    .checked_sub(*first)
                    .and_then(|i| usize::try_from(i).ok())
                    .and_then(|i| widths.get(i).copied())
                    .unwrap_or(*missing)
            }
            Widths::ByGlyph {
                listed,
                ranges,
                missing,
            } => listed.get(&code).copied().unwrap_or_else(|| {
                let after = ranges.partition_point(|r| r.0 <= code);
                match after.checked_sub(1).map(|i| ranges[i]) {
                    Some((_, last, w)) if code <= last => w,
                    _ => *missing,
                }
            }),
        }
    }

    /// Widths held, however many glyphs they cover.
    #[cfg(test)]
    fn held(&self) -> usize {
        match self {
            Widths::Fixed(_) => 1,
            Widths::Table { widths, .. } => widths.len(),
            Widths::ByGlyph { listed, ranges, .. } => listed.len() + ranges.len(),
        }
    }
}

/// Fonts read once per file, keyed by the font dictionary's address (pages share font objects),
/// at most [`MAX_FILE_FONTS`] of them.
#[derive(Default)]
struct FontCache<'a> {
    infos: Vec<FontInfo<'a>>,
    by_dict: HashMap<usize, usize>,
    /// The one font every font past the cap is read as: one whose text is not known.
    past_cap: Option<usize>,
    names: GlyphNames,
}

impl<'a> FontCache<'a> {
    fn index(&mut self, doc: &'a Document, dict: &'a Dictionary, budget: &mut Budget) -> usize {
        let key = dict as *const Dictionary as usize;
        if let Some(&i) = self.by_dict.get(&key) {
            return i;
        }
        if self.by_dict.len() >= MAX_FILE_FONTS {
            let infos = &mut self.infos;
            return *self.past_cap.get_or_insert_with(|| {
                infos.push(FontInfo::UNMEASURED);
                infos.len() - 1
            });
        }
        let info = font_info(doc, dict, budget, &mut self.names);
        self.infos.push(info);
        self.by_dict.insert(key, self.infos.len() - 1);
        self.infos.len() - 1
    }
}

/// The codes a `/Differences` array names, and what each reads as.
type Differences = Vec<(u8, Option<char>)>;

/// What glyph names and `/Differences` arrays read as, kept for a file: fonts share both.
#[derive(Default)]
struct GlyphNames {
    /// Names this crate does not know, as lopdf's list reads them.
    looked_up: HashMap<Vec<u8>, Option<char>>,
    /// Each `/Differences` array read, by its address: the codes it names and what they read as,
    /// or `None` where it is not one this module reads.
    differences: HashMap<usize, Option<Differences>>,
}

impl GlyphNames {
    /// The character a glyph name stands for: this crate's names first, then lopdf's list, asked
    /// once per name and for at most [`MAX_LOOKED_UP_NAMES`] names a file.
    fn char_of(&mut self, name: &[u8]) -> Option<char> {
        if let Some(ch) = crate::type1::glyph_char(name) {
            return Some(ch);
        }
        if name.len() > crate::type1::MAX_GLYPH_NAME_BYTES {
            return None;
        }
        if let Some(&ch) = self.looked_up.get(name) {
            return ch;
        }
        if self.looked_up.len() >= MAX_LOOKED_UP_NAMES {
            return None;
        }
        let ch = listed_glyph(name);
        self.looked_up.insert(name.to_vec(), ch);
        ch
    }

    /// The codes `/Differences` names, each with what it reads as. `None` where an entry is
    /// neither a code below 256 nor a name, or the array is longer than [`MAX_DIFFERENCES`].
    fn differences(&mut self, doc: &Document, array: &[Object]) -> Option<Differences> {
        let key = array.as_ptr() as usize;
        if let Some(read) = self.differences.get(&key) {
            return read.clone();
        }
        let read = (|| {
            if array.len() > MAX_DIFFERENCES {
                return None;
            }
            let mut out = Vec::with_capacity(array.len());
            let mut code = 0usize;
            for item in array {
                match deref(doc, item)? {
                    Object::Integer(n) => {
                        code = usize::try_from(*n).ok().filter(|n| *n < 256)?;
                    }
                    Object::Name(name) => {
                        out.push((u8::try_from(code).ok()?, self.char_of(name)));
                        code += 1;
                    }
                    _ => return None,
                }
            }
            Some(out)
        })();
        // Fonts past the file's cap are not read, so this holds at most that many arrays.
        self.differences.insert(key, read.clone());
        read
    }
}

fn font_info<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    budget: &mut Budget,
    names: &mut GlyphNames,
) -> FontInfo<'a> {
    let name = |key: &[u8]| {
        dict.get(key)
            .ok()
            .and_then(|o| deref(doc, o))
            .and_then(|o| o.as_name().ok())
    };
    let wide = name(b"Subtype") == Some(b"Type0");
    // A composite font is read only where its codes are two-byte glyph numbers set along the
    // line and the file maps them to Unicode; any other code map is not known here.
    if wide && name(b"Encoding") != Some(b"Identity-H") {
        return FontInfo::UNMEASURED;
    }
    let Some(scale) = width_scale(doc, dict) else {
        return FontInfo::UNMEASURED;
    };
    let widths = if wide {
        glyph_widths(doc, dict)
    } else {
        font_widths(doc, dict)
    };
    let Some(widths) = widths else {
        return FontInfo::UNMEASURED;
    };
    let reads = if wide {
        match probed_encoding(doc, dict, budget) {
            Ok(Some(e @ lopdf::Encoding::UnicodeMapEncoding(_))) => Some(Reads::Encoding(e)),
            _ => None,
        }
    } else {
        simple_reads(doc, dict, budget, names)
    };
    match reads {
        Some(reads) => FontInfo {
            reads: Some(reads),
            widths: Some(widths),
            wide,
            scale,
        },
        None => FontInfo::UNMEASURED,
    }
}

/// What one unit of the font's widths is along the line, in units of its size: a thousandth, and
/// for a Type 3 font what its `/FontMatrix` makes it. `None` for a matrix that turns or slants
/// the glyphs, or none: such a font is not measured here.
pub(crate) fn width_scale(doc: &Document, dict: &Dictionary) -> Option<f64> {
    let subtype = dict
        .get(b"Subtype")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_name().ok());
    if subtype != Some(b"Type3") {
        return Some(0.001);
    }
    let matrix = number_array(doc, dict.get(b"FontMatrix").ok()?, 6)?;
    match matrix.as_slice() {
        [a, b, c, ..] if *a > 0.0 && *b == 0.0 && *c == 0.0 => Some(*a),
        _ => None,
    }
}

/// Entries read of an encoding's `/Differences`: 256 codes, each with a number before it.
const MAX_DIFFERENCES: usize = 512;

type CodeTable = Box<[Option<char>; 256]>;

/// The encodings a font may name.
const NAMED_ENCODINGS: [&[u8]; 4] = [
    b"StandardEncoding",
    b"WinAnsiEncoding",
    b"MacRomanEncoding",
    b"MacExpertEncoding",
];

/// The table for a named encoding; read out of lopdf once a process.
fn named_table(name: &[u8]) -> Option<CodeTable> {
    static TABLES: std::sync::OnceLock<Vec<Option<CodeTable>>> = std::sync::OnceLock::new();
    let at = NAMED_ENCODINGS.iter().position(|n| *n == name)?;
    TABLES
        .get_or_init(|| NAMED_ENCODINGS.iter().map(|n| lopdf_table(n)).collect())
        .get(at)?
        .clone()
}

/// The table lopdf keeps for a named encoding, read out through a font that names only it.
fn lopdf_table(name: &[u8]) -> Option<CodeTable> {
    let doc = Document::new();
    let mut font = Dictionary::new();
    font.set("Type", Object::Name(b"Font".to_vec()));
    font.set("Encoding", Object::Name(name.to_vec()));
    let Ok(encoding @ lopdf::Encoding::OneByteEncoding(_)) = font.get_font_encoding(&doc) else {
        return None;
    };
    let mut table: CodeTable = Box::new([None; 256]);
    let mut one = String::new();
    for code in 0..=255u8 {
        one.clear();
        if encoding.write_to_string(&[code], &mut one).is_ok() {
            let mut chars = one.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                table[usize::from(code)] = Some(ch);
            }
        }
    }
    Some(table)
}

/// The character lopdf's list gives a glyph name, asked through an encoding that names only that
/// glyph. `None` for a name it does not know.
fn listed_glyph(name: &[u8]) -> Option<char> {
    thread_local!(static EMPTY: Document = Document::new());
    let mut encoding = Dictionary::new();
    encoding.set("Type", Object::Name(b"Encoding".to_vec()));
    encoding.set(
        "Differences",
        Object::Array(vec![Object::Integer(0), Object::Name(name.to_vec())]),
    );
    let mut font = Dictionary::new();
    font.set("Type", Object::Name(b"Font".to_vec()));
    font.set("Encoding", Object::Dictionary(encoding));
    EMPTY.with(|doc| {
        // lopdf answers a name it does not know with the standard encoding, which is not this.
        let Ok(read @ lopdf::Encoding::Differences(_)) = font.get_font_encoding(doc) else {
            return None;
        };
        let mut one = String::new();
        read.write_to_string(&[0], &mut one).ok()?;
        let mut chars = one.chars();
        match (chars.next(), chars.next()) {
            (Some(ch), None) => Some(ch),
            _ => None,
        }
    })
}

/// Whether the font's own codes are not letters in the standard order: its descriptor says it
/// is symbolic, or it is one of the two standard symbol fonts.
fn symbolic(doc: &Document, dict: &Dictionary) -> bool {
    let flags = dict
        .get(b"FontDescriptor")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_dict().ok())
        .and_then(|d| d.get(b"Flags").ok())
        .and_then(|o| number(doc, o))
        .map_or(0, |n| n as i64);
    let base = dict
        .get(b"BaseFont")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_name().ok())
        .unwrap_or(b"");
    // A subset's name carries six letters and a plus before it.
    let base = match base.iter().position(|b| *b == b'+') {
        Some(6) => &base[7..],
        _ => base,
    };
    flags & 4 != 0 || base == b"Symbol" || base == b"ZapfDingbats"
}

/// What a simple font's codes read as, where the file says so exactly. A code it does not say
/// is left unread rather than taken from the standard encoding; `None` where nothing is said.
/// A map to Unicode is read first, and the encoding the font names for the codes it leaves out
/// or where the map cannot be read.
fn simple_reads<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    budget: &mut Budget,
    names: &mut GlyphNames,
) -> Option<Reads<'a>> {
    let declared = match dict.get(b"Encoding").ok() {
        // An entry that points nowhere is not an absent one.
        Some(o) => Some(deref(doc, o)?),
        None => None,
    };
    if declared.is_none() && dict.has(b"ToUnicode") {
        return match probed_encoding(doc, dict, budget) {
            Ok(Some(e @ lopdf::Encoding::UnicodeMapEncoding(_))) => Some(Reads::Encoding(e)),
            _ => None,
        };
    }
    let table = match declared {
        None => built_in_table(doc, dict, budget, false),
        Some(Object::Name(name)) => named_table(name),
        Some(Object::Dictionary(encoding)) => (|| {
            let base = encoding
                .get(b"BaseEncoding")
                .ok()
                .map(|o| deref(doc, o).and_then(|o| o.as_name().ok()));
            let mut table = match base {
                Some(name) => named_table(name?)?,
                // With no base named, the base is what the font's own program says.
                None => {
                    built_in_table(doc, dict, budget, true).unwrap_or_else(|| Box::new([None; 256]))
                }
            };
            if let Ok(differences) = encoding.get(b"Differences") {
                let differences = deref(doc, differences)?.as_array().ok()?;
                for (code, ch) in names.differences(doc, differences)? {
                    table[usize::from(code)] = ch;
                }
            }
            Some(table)
        })(),
        Some(_) => None,
    };
    if !dict.has(b"ToUnicode") {
        return table.map(Reads::Table);
    }
    // lopdf reads a map to Unicode only for a font that names no encoding, so it is asked
    // through a font that names only the map.
    let mut mapped = Dictionary::new();
    mapped.set("Type", Object::Name(b"Font".to_vec()));
    mapped.set("ToUnicode", dict.get(b"ToUnicode").ok()?.clone());
    match probed_encoding(doc, &mapped, budget) {
        Ok(Some(lopdf::Encoding::UnicodeMapEncoding(map))) => Some(Reads::Mapped(
            lopdf::Encoding::UnicodeMapEncoding(map),
            table.unwrap_or_else(|| Box::new([None; 256])),
        )),
        // A map that cannot be read says nothing, and the encoding the font names stands.
        _ => table.map(Reads::Table),
    }
}

/// The table a simple font's own program gives, where the file says it: the program's table
/// where it is a Type 1 program this crate reads, and the standard encoding where the program
/// says so. With no program in the file, a font not flagged symbolic is in the standard order
/// below a `/Differences` (`under_differences`), as the format says, and otherwise only where it
/// is a Type 1 font, which is one of the standard fonts a reader has. Otherwise `None`: what the
/// codes are is in a program this crate does not read, or in none.
fn built_in_table(
    doc: &Document,
    dict: &Dictionary,
    budget: &mut Budget,
    under_differences: bool,
) -> Option<CodeTable> {
    use crate::type1::BuiltIn;
    match crate::type1::built_in_encoding(doc, dict, budget) {
        BuiltIn::Table(table) => Some(table),
        BuiltIn::Standard => named_table(b"StandardEncoding"),
        BuiltIn::Absent
            if !symbolic(doc, dict) && (under_differences || subtype(doc, dict) == b"Type1") =>
        {
            named_table(b"StandardEncoding")
        }
        BuiltIn::Absent | BuiltIn::Unread => None,
    }
}

/// The font's `/Subtype`; `Type1` where it names none.
fn subtype<'a>(doc: &'a Document, dict: &'a Dictionary) -> &'a [u8] {
    dict.get(b"Subtype")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_name().ok())
        .unwrap_or(b"Type1")
}

/// A composite font's advance widths, from its descendant's `/W` and `/DW`; `None` when it has
/// no descendant, more widths than this module reads, or runs that give one glyph two widths.
fn glyph_widths(doc: &Document, dict: &Dictionary) -> Option<Widths> {
    let descendant = dict
        .get(b"DescendantFonts")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_array().ok())
        .and_then(|a| a.first())
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_dict().ok())?;
    let missing = descendant
        .get(b"DW")
        .ok()
        .and_then(|o| number(doc, o))
        .filter(|n| n.is_finite())
        .unwrap_or(1000.0);
    let mut listed: HashMap<u32, f64> = HashMap::new();
    let mut ranges: Vec<(u32, u32, f64)> = Vec::new();
    let Some(Object::Array(w)) = descendant.get(b"W").ok().and_then(|o| deref(doc, o)) else {
        return Some(Widths::ByGlyph {
            listed,
            ranges,
            missing,
        });
    };
    let glyph = |o: &Object| {
        number(doc, o)
            .filter(|n| (0.0..=65535.0).contains(n))
            .map(|n| n as u32)
    };
    let mut i = 0;
    let mut entries = 0usize;
    // `first [w w ...]` or `first last w`. A run is kept as a run: one entry may cover every
    // glyph there is, and a file may hold as many entries as it has room for.
    while i + 1 < w.len() {
        entries += 1;
        if entries > MAX_WIDTH_ENTRIES {
            return None;
        }
        let first = glyph(&w[i])?;
        match deref(doc, &w[i + 1])? {
            Object::Array(run) => {
                if run.len() > MAX_GLYPH_WIDTHS - listed.len().min(MAX_GLYPH_WIDTHS) {
                    return None;
                }
                for (k, o) in run.iter().enumerate() {
                    let wd = number(doc, o).filter(|n| n.is_finite())?;
                    listed.insert(first.checked_add(u32::try_from(k).ok()?)?, wd);
                }
                i += 2;
            }
            last => {
                let last = glyph(last)?;
                let wd = w
                    .get(i + 2)
                    .and_then(|o| number(doc, o))
                    .filter(|n| n.is_finite())?;
                if first <= last {
                    ranges.push((first, last, wd));
                }
                i += 3;
            }
        }
    }
    ranges.sort_by_key(|r| r.0);
    if ranges.windows(2).any(|p| p[1].0 <= p[0].1) {
        return None;
    }
    Some(Widths::ByGlyph {
        listed,
        ranges,
        missing,
    })
}

/// A simple font's advance widths, from `/Widths` or, for Courier, its one fixed width; `None`
/// when they are not known.
pub(crate) fn font_widths(doc: &Document, dict: &Dictionary) -> Option<Widths> {
    let base = dict
        .get(b"BaseFont")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_name().ok())
        .unwrap_or(b"");
    if let Some(Object::Array(ws)) = dict.get(b"Widths").ok().and_then(|o| deref(doc, o)) {
        let first = dict
            .get(b"FirstChar")
            .ok()
            .and_then(|o| number(doc, o))
            .filter(|n| n.is_finite())
            .map_or(0, |n| n as i64);
        let table: Vec<f64> = ws
            .iter()
            .take(256)
            .map(|w| number(doc, w).filter(|n| n.is_finite()).unwrap_or(0.0))
            .collect();
        let missing = dict
            .get(b"FontDescriptor")
            .ok()
            .and_then(|o| deref(doc, o))
            .and_then(|o| o.as_dict().ok())
            .and_then(|d| d.get(b"MissingWidth").ok())
            .and_then(|o| number(doc, o))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        Some(Widths::Table {
            first,
            widths: table,
            missing,
        })
    } else if base.starts_with(b"Courier") || base.windows(8).any(|w| w == b"+Courier") {
        Some(Widths::Fixed(600.0))
    } else {
        None
    }
}

/// The file's budget would not let a font's encoding streams be inflated.
pub(crate) struct Refused;

/// A font's encoding, with every stream lopdf would inflate for it charged to the file's budget
/// first. `Ok(None)` when lopdf cannot read the encoding.
pub(crate) fn probed_encoding<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    budget: &mut Budget,
) -> std::result::Result<Option<lopdf::Encoding<'a>>, Refused> {
    // Probe, under the file's budget, every stream lopdf would inflate for the encoding before it runs:
    // `/ToUnicode` when `/Encoding` is absent or the name `Identity-H`/`Identity-V`, and an `/Encoding`
    // stream. A plain name or `/Differences` dictionary inflates nothing.
    let encoding_entry = dict.get(b"Encoding").ok().and_then(|o| deref(doc, o));
    let to_unicode_decodable = match encoding_entry {
        None => true,
        Some(Object::Name(n)) => n.as_slice() == b"Identity-H" || n.as_slice() == b"Identity-V",
        Some(_) => false,
    };
    let mut streams: Vec<&lopdf::Stream> = Vec::with_capacity(2);
    if let Some(Object::Stream(s)) = encoding_entry {
        streams.push(s);
    }
    if to_unicode_decodable
        && let Some(s) = dict
            .get(b"ToUnicode")
            .ok()
            .and_then(|o| deref(doc, o))
            .and_then(|o| o.as_stream().ok())
    {
        streams.push(s);
    }
    let mut largest = 0usize;
    let mut again = 0usize;
    let mut unsafe_map = false;
    for s in streams {
        match decode_charged(s, MAX_FONT_BYTES, &mut budget.font_bytes) {
            Some(Ok(bytes)) => {
                largest = largest.max(bytes.len());
                again = again.max(bytes.len().max(s.content.len()));
                unsafe_map |= !cmap_ranges_are_sound(&bytes);
            }
            _ => return Err(Refused),
        }
    }
    // lopdf decodes one probed stream again, so charge that too: nothing it inflates escapes the file
    // total.
    if !take(&mut budget.font_bytes, again) {
        return Err(Refused);
    }
    if unsafe_map {
        return Ok(None);
    }
    // lopdf reads every entry of a `/Differences`, for every font that names it.
    if let Some(Object::Dictionary(encoding)) = encoding_entry
        && let Ok(Object::Array(differences)) = encoding.get(b"Differences")
        && differences.len() > MAX_DIFFERENCES
    {
        return Ok(None);
    }
    let encoding = dict.get_font_encoding_with_limit(doc, largest).ok();
    // lopdf answers a map to Unicode it cannot read with the standard encoding, which the font
    // never claimed.
    if to_unicode_decodable
        && dict.has(b"ToUnicode")
        && !matches!(encoding, Some(lopdf::Encoding::UnicodeMapEncoding(_)))
    {
        return Ok(None);
    }
    Ok(encoding)
}

/// Codes all the ranges of one map to Unicode may cover; lopdf visits every one of them.
const MAX_CMAP_CODES: u64 = 1 << 20;

/// Whether lopdf can be handed this map to Unicode: its ranges cover no more codes than
/// [`MAX_CMAP_CODES`], and none counts a string of several units up past `FFFF`, which lopdf
/// adds without a check. Text that is not a map at all is sound: lopdf refuses it.
fn cmap_ranges_are_sound(text: &[u8]) -> bool {
    fn value(digits: &[u8]) -> Option<u64> {
        if digits.is_empty() || digits.len() > 8 {
            return None;
        }
        u64::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    }
    let mut covered = 0u64;
    let mut rest = text;
    while let Some(from) = find(rest, b"beginbfrange") {
        let body = &rest[from + 12..];
        let to = find(body, b"endbfrange").unwrap_or(body.len());
        let (section, after) = body.split_at(to);
        rest = after;
        let mut at = 0;
        loop {
            while section.get(at).is_some_and(u8::is_ascii_whitespace) {
                at += 1;
            }
            if at >= section.len() {
                break;
            }
            // Anything in a section that is not a range is refused, not skipped: what follows
            // it would go unchecked.
            let (Some(lo), Some(hi)) = (hex_token(section, &mut at), hex_token(section, &mut at))
            else {
                return false;
            };
            let (Some(lo), Some(hi)) = (value(&lo), value(&hi)) else {
                return false;
            };
            let span = hi.saturating_sub(lo);
            covered = covered.saturating_add(span + 1);
            if covered > MAX_CMAP_CODES {
                return false;
            }
            while section.get(at).is_some_and(u8::is_ascii_whitespace) {
                at += 1;
            }
            if section.get(at) == Some(&b'[') {
                match section[at..].iter().position(|b| *b == b']') {
                    Some(end) => at += end + 1,
                    None => return false,
                }
                continue;
            }
            let Some(target) = hex_token(section, &mut at) else {
                return false;
            };
            if target.len() > 4 {
                let Some(last) = value(&target[target.len() - 4..]) else {
                    return false;
                };
                if last + span > 0xFFFF {
                    return false;
                }
            }
        }
    }
    true
}

/// The hex digits of the `<...>` string starting at or after `at`, which moves past it.
fn hex_token(text: &[u8], at: &mut usize) -> Option<Vec<u8>> {
    while text.get(*at).is_some_and(u8::is_ascii_whitespace) {
        *at += 1;
    }
    if text.get(*at) != Some(&b'<') {
        return None;
    }
    let end = *at + text[*at..].iter().position(|b| *b == b'>')?;
    let digits: Vec<u8> = text[*at + 1..end]
        .iter()
        .filter(|b| b.is_ascii_hexdigit())
        .copied()
        .collect();
    *at = end + 1;
    Some(digits)
}

fn find(text: &[u8], word: &[u8]) -> Option<usize> {
    text.windows(word.len()).position(|w| w == word)
}

pub(crate) fn operand(doc_ops: &[Object], i: usize) -> f64 {
    let n = match doc_ops.get(i) {
        Some(Object::Integer(n)) => *n as f64,
        Some(Object::Real(r)) => f64::from(*r),
        _ => 0.0,
    };
    if n.is_finite() { n } else { 0.0 }
}

/// The graphics state a `q` saves, with the text state it holds.
#[derive(Clone, Copy)]
pub(crate) struct Gs {
    pub(crate) ctm: Mat,
    /// The font in use, as its [`TextSink`] numbered it.
    pub(crate) font: Option<usize>,
    pub(crate) size: f64,
    pub(crate) leading: f64,
    pub(crate) char_space: f64,
    pub(crate) word_space: f64,
    /// Horizontal scaling, `1.0` for the default 100.
    pub(crate) stretch: f64,
}

/// What reads the text a content stream shows. [`read_page_text`] keeps the state the operators
/// change and enters forms; the sink decides what a shown string is.
pub(crate) trait TextSink<'a> {
    /// The number this sink knows a font by.
    fn font(&mut self, doc: &'a Document, dict: &'a Dictionary, budget: &mut Budget) -> usize;
    /// A string shown at `tm`, which it moves past the string.
    fn show(&mut self, bytes: &[u8], gs: &Gs, tm: &mut Mat);
    /// The strings and adjustments of one `TJ`.
    fn show_array(&mut self, items: &[Object], gs: &Gs, tm: &mut Mat) {
        for item in items {
            match item {
                Object::String(b, _) => self.show(b, gs, tm),
                Object::Integer(_) | Object::Real(_) => {
                    let adj =
                        -operand(std::slice::from_ref(item), 0) / 1000.0 * gs.size * gs.stretch;
                    *tm = Mat::translate(adj, 0.0).then(*tm);
                }
                _ => {}
            }
            if self.done(0) {
                break;
            }
        }
    }
    /// A form the page draws was not read: `area` is the box it draws inside, in page space,
    /// or `None` where that is not known.
    fn form_unread(&mut self, _area: Option<[f64; 4]>) {}
    /// What the page shows from here on cannot be placed or is not all here: a `q` past the
    /// depth this module keeps, or an operand cut at a cap.
    fn lost(&mut self) {}
    /// Whether to stop, after `operations` of the page's operations.
    fn done(&mut self, operations: usize) -> bool;
}

/// Nodes of the page tree, the page and those above it, whose resource dictionaries are looked
/// in. lopdf's own walk up `/Parent` recurses, so a long chain would overflow the stack.
const MAX_INHERITED_RESOURCES: usize = 32;

/// Where a content stream finds what it names: the resource dictionaries it may look in, the
/// nearest first. A name is looked up when it is used, so a dictionary naming thousands of fonts
/// costs nothing for those a page never sets.
pub(crate) struct Resources<'a> {
    dicts: Vec<&'a Dictionary>,
}

impl<'a> Resources<'a> {
    /// The page's own resources, then those of the nodes above it, walked up `/Parent` no
    /// further than [`MAX_INHERITED_RESOURCES`] steps, which also ends a chain that loops.
    pub(crate) fn of_page(doc: &'a Document, page_id: ObjectId) -> Resources<'a> {
        let mut dicts: Vec<&'a Dictionary> = Vec::new();
        let mut node = doc.get_dictionary(page_id).ok();
        for _ in 0..MAX_INHERITED_RESOURCES {
            let Some(at) = node else {
                break;
            };
            let own = at.get(b"Resources").ok().and_then(|o| deref(doc, o));
            if let Some(d) = own.and_then(|o| o.as_dict().ok())
                && !dicts.iter().any(|seen| std::ptr::eq(*seen, d))
            {
                dicts.push(d);
            }
            node = at
                .get(b"Parent")
                .ok()
                .and_then(|o| deref(doc, o))
                .and_then(|o| o.as_dict().ok());
        }
        Resources { dicts }
    }

    pub(crate) fn of_form(dict: &'a Dictionary) -> Resources<'a> {
        Resources { dicts: vec![dict] }
    }

    /// The font dictionary `name` stands for, from the nearest dictionary that has one by it.
    pub(crate) fn font(&self, doc: &'a Document, name: &[u8]) -> Option<&'a Dictionary> {
        self.dicts.iter().find_map(|d| {
            let named = d.get(b"Font").ok().and_then(|o| deref(doc, o))?;
            let o = named.as_dict().ok()?.get(name).ok()?;
            deref(doc, o)?.as_dict().ok()
        })
    }

    pub(crate) fn form(&self, doc: &'a Document, name: &[u8]) -> Option<&'a lopdf::Stream> {
        let stream = self.dicts.iter().find_map(|d| {
            let named = d.get(b"XObject").ok().and_then(|o| deref(doc, o))?;
            let o = named.as_dict().ok()?.get(name).ok()?;
            deref(doc, o)?.as_stream().ok()
        })?;
        let subtype = stream.dict.get(b"Subtype").ok().and_then(|o| deref(doc, o));
        (subtype.and_then(|o| o.as_name().ok()) == Some(b"Form")).then_some(stream)
    }
}

/// Reads a page's content stream, and the forms it draws, into `sink`. `false` where the
/// page's own content could not be read within the caps.
pub(crate) fn read_page_text<'a, S: TextSink<'a>>(
    doc: &'a Document,
    page_id: ObjectId,
    budget: &mut Budget,
    sink: &mut S,
) -> bool {
    let Some(bytes) = page_content(doc, page_id, budget) else {
        return false;
    };
    let res = Resources::of_page(doc, page_id);
    let mut reader = ContentReader {
        doc,
        budget,
        sink,
        operations: 0,
        forms: 0,
        spent: false,
        page_bytes: MAX_PAGE_TOTAL_CONTENT_BYTES.saturating_sub(bytes.len()),
        gs: Gs {
            ctm: Mat::ID,
            font: None,
            size: 0.0,
            leading: 0.0,
            char_space: 0.0,
            word_space: 0.0,
            stretch: 1.0,
        },
        stack: Vec::new(),
        tm: Mat::ID,
        tlm: Mat::ID,
    };
    reader.run(&bytes, &res, 0);
    true
}

/// A page's content streams decoded and joined, as lopdf joins them, within
/// [`MAX_PAGE_CONTENT_BYTES`]. Each stream is charged as [`decode_charged`] charges it and
/// [`FORM_DRAW_BYTES`] besides, so a page listing one stream many times costs each listing.
/// `None` where the page's content is past its cap or the file's budget.
fn page_content(doc: &Document, page_id: ObjectId, budget: &mut Budget) -> Option<Vec<u8>> {
    let page = doc.get_dictionary(page_id).ok()?;
    let Some(contents) = page.get(b"Contents").ok().and_then(|o| deref(doc, o)) else {
        return Some(Vec::new());
    };
    let listed = match contents {
        Object::Array(items) => items.as_slice(),
        one => std::slice::from_ref(one),
    };
    let mut out = Vec::new();
    for item in listed {
        if !take(&mut budget.content_bytes, FORM_DRAW_BYTES) {
            return None;
        }
        let Some(Object::Stream(s)) = deref(doc, item) else {
            continue;
        };
        let room = MAX_PAGE_CONTENT_BYTES.saturating_sub(out.len());
        match decode_charged(s, room, &mut budget.content_bytes)? {
            Ok(bytes) => out.extend_from_slice(&bytes),
            Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                ..
            })) => return None,
            // As lopdf reads it: a stream whose filter cannot be undone is taken as written.
            Err(_) if s.content.len() <= room => out.extend_from_slice(&s.content),
            Err(_) => return None,
        }
        out.push(b'\n');
    }
    Some(out)
}

struct ContentReader<'a, 'c, S> {
    doc: &'a Document,
    budget: &'c mut Budget,
    sink: &'c mut S,
    /// Operations read on this page, across its forms.
    operations: usize,
    forms: usize,
    /// The file's budget ran out on this page: nothing further is read.
    spent: bool,
    /// What the page may still inflate for its forms.
    page_bytes: usize,
    gs: Gs,
    stack: Vec<Gs>,
    tm: Mat,
    tlm: Mat,
}

/// The box a form draws inside, in page space: its `/BBox` through its matrix and the matrix in
/// force where it is drawn. A form draws nothing outside it.
fn form_area(doc: &Document, stream: &lopdf::Stream, placed: Mat) -> Option<[f64; 4]> {
    let b = stream
        .dict
        .get(b"BBox")
        .ok()
        .and_then(|o| number_array(doc, o, 4))?;
    let corners =
        [(b[0], b[1]), (b[2], b[1]), (b[0], b[3]), (b[2], b[3])].map(|(x, y)| placed.apply(x, y));
    let xs = corners.map(|c| c.0);
    let ys = corners.map(|c| c.1);
    let area = [min_of(&xs), min_of(&ys), max_of(&xs), max_of(&ys)];
    area.iter().all(|n| n.is_finite()).then_some(area)
}

impl<'a, S: TextSink<'a>> ContentReader<'a, '_, S> {
    fn next_line(&mut self) {
        self.tlm = Mat::translate(0.0, -self.gs.leading).then(self.tlm);
        self.tm = self.tlm;
    }

    /// Draws the form `name` where the content stream asked for it, as a paper whose pages were
    /// wrapped after it was made draws its whole page. A form past a cap is not drawn, and the
    /// sink is told where it would have drawn.
    fn form(&mut self, res: &Resources<'a>, name: &[u8], depth: usize) {
        let Some(stream) = res.form(self.doc, name) else {
            return;
        };
        let matrix = stream
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|o| number_array(self.doc, o, 6))
            .map_or(Mat::ID, |m| Mat([m[0], m[1], m[2], m[3], m[4], m[5]]));
        let placed = matrix.then(self.gs.ctm);
        self.forms += 1;
        // Every drawing is charged, whatever it inflates. Once the file has nothing left to
        // charge, nothing further on this page or after it is read.
        if !take(&mut self.budget.content_bytes, FORM_DRAW_BYTES) {
            self.spend();
            return;
        }
        self.page_bytes = self.page_bytes.saturating_sub(FORM_DRAW_BYTES);
        let room = MAX_PAGE_CONTENT_BYTES.min(self.page_bytes);
        if depth >= MAX_FORM_DEPTH || self.forms > MAX_PAGE_FORMS || room == 0 {
            self.sink.form_unread(form_area(self.doc, stream, placed));
            return;
        }
        let before = self.budget.content_bytes;
        let decoded = decode_charged(stream, room, &mut self.budget.content_bytes);
        self.page_bytes = self
            .page_bytes
            .saturating_sub(before - self.budget.content_bytes);
        let bytes = match decoded {
            Some(Ok(bytes)) => bytes,
            None => {
                self.spend();
                return;
            }
            Some(Err(_)) => {
                self.sink.form_unread(form_area(self.doc, stream, placed));
                return;
            }
        };
        let own = stream
            .dict
            .get(b"Resources")
            .ok()
            .and_then(|o| deref(self.doc, o))
            .and_then(|o| o.as_dict().ok())
            .map(Resources::of_form);
        let (gs, tm, tlm, held) = (self.gs, self.tm, self.tlm, self.stack.len());
        self.gs.ctm = placed;
        self.run(&bytes, own.as_ref().unwrap_or(res), depth + 1);
        self.stack.truncate(held);
        (self.gs, self.tm, self.tlm) = (gs, tm, tlm);
    }

    fn run(&mut self, bytes: &[u8], res: &Resources<'a>, depth: usize) {
        // A stream's `Q` restores only what the stream itself saved.
        let floor = self.stack.len();
        let mut ops = ContentOps::new(bytes);
        // Reading ahead of an inline image's end is charged to the file's content bytes.
        while !self.spent && ops.advance_within(&mut self.budget.content_bytes) {
            self.operations += 1;
            if self.sink.done(self.operations) {
                break;
            }
            if ops.cut {
                self.sink.lost();
            }
            let a = ops.operands.as_slice();
            match ops.operator {
                b"q" => {
                    if self.stack.len() >= MAX_GSTATE_DEPTH {
                        self.sink.lost();
                    } else {
                        self.stack.push(self.gs);
                    }
                }
                b"Q" => {
                    if self.stack.len() > floor
                        && let Some(gs) = self.stack.pop()
                    {
                        self.gs = gs;
                    }
                }
                b"cm" if a.len() == 6 => {
                    self.gs.ctm = Mat([
                        operand(a, 0),
                        operand(a, 1),
                        operand(a, 2),
                        operand(a, 3),
                        operand(a, 4),
                        operand(a, 5),
                    ])
                    .then(self.gs.ctm);
                }
                b"BT" => {
                    self.tm = Mat::ID;
                    self.tlm = Mat::ID;
                }
                b"Tf" if a.len() == 2 => {
                    self.gs.font = a[0]
                        .as_name()
                        .ok()
                        .and_then(|n| res.font(self.doc, n))
                        .map(|d| self.sink.font(self.doc, d, self.budget));
                    self.gs.size = operand(a, 1);
                }
                b"TL" => self.gs.leading = operand(a, 0),
                b"Tc" => self.gs.char_space = operand(a, 0),
                b"Tw" => self.gs.word_space = operand(a, 0),
                b"Tz" => self.gs.stretch = operand(a, 0) / 100.0,
                b"Td" | b"TD" if a.len() == 2 => {
                    if ops.operator == b"TD" {
                        self.gs.leading = -operand(a, 1);
                    }
                    self.tlm = Mat::translate(operand(a, 0), operand(a, 1)).then(self.tlm);
                    self.tm = self.tlm;
                }
                b"Tm" if a.len() == 6 => {
                    self.tlm = Mat([
                        operand(a, 0),
                        operand(a, 1),
                        operand(a, 2),
                        operand(a, 3),
                        operand(a, 4),
                        operand(a, 5),
                    ]);
                    self.tm = self.tlm;
                }
                b"T*" => self.next_line(),
                b"Tj" => {
                    if let Some(Object::String(b, _)) = a.first() {
                        self.sink.show(b, &self.gs, &mut self.tm);
                    }
                }
                b"'" => {
                    self.next_line();
                    if let Some(Object::String(b, _)) = a.last() {
                        self.sink.show(b, &self.gs, &mut self.tm);
                    }
                }
                b"\"" => {
                    if a.len() == 3 {
                        self.gs.word_space = operand(a, 0);
                        self.gs.char_space = operand(a, 1);
                    }
                    self.next_line();
                    if let Some(Object::String(b, _)) = a.last() {
                        self.sink.show(b, &self.gs, &mut self.tm);
                    }
                }
                b"TJ" => {
                    if let Some(Object::Array(items)) = a.first() {
                        self.sink.show_array(items, &self.gs, &mut self.tm);
                    }
                }
                b"Do" => {
                    if let Some(Object::Name(name)) = a.first() {
                        self.form(res, name, depth);
                    }
                }
                _ => {}
            }
        }
        if ops.incomplete {
            self.sink.lost();
            if self.budget.content_bytes == 0 {
                self.spend();
            }
        }
    }

    /// The file's budget ran out: what the page shows from here on is not read, and neither is
    /// anything after it.
    fn spend(&mut self) {
        self.budget.content_bytes = 0;
        self.spent = true;
        self.sink.lost();
    }
}

impl PageGlyphs {
    /// Notes text of `size` that could not be read, `at` along the line `render` sets.
    fn unread(&mut self, render: Mat, size: f64, at: f64) {
        let (x, y) = render.apply(at, 0.0);
        let (a, b) = (render.0[0], render.0[1]);
        let norm = (a * a + b * b).sqrt();
        let (dx, dy) = if norm > 0.0 && norm.is_finite() {
            (a / norm, b / norm)
        } else {
            (1.0, 0.0)
        };
        let lift = 0.3 * size * (render.0[2].powi(2) + render.0[3].powi(2)).sqrt();
        if x.is_finite() && y.is_finite() && lift.is_finite() {
            self.unread.push(Unread {
                x: x - dy * lift,
                y: y + dx * lift,
                dx,
                dy,
            });
        } else {
            self.broken = true;
        }
        if self.unread.len() > MAX_UNMEASURED {
            self.broken = true;
        }
    }
}

/// Reads shown strings into glyphs with their places.
struct GlyphSink<'a, 'c> {
    cache: &'c mut FontCache<'a>,
    out: PageGlyphs,
    seq: u32,
}

impl<'a> TextSink<'a> for GlyphSink<'a, '_> {
    fn font(&mut self, doc: &'a Document, dict: &'a Dictionary, budget: &mut Budget) -> usize {
        self.cache.index(doc, dict, budget)
    }

    fn show(&mut self, bytes: &[u8], gs: &Gs, tm: &mut Mat) {
        let render = tm.then(gs.ctm);
        let font = gs.font.and_then(|i| self.cache.infos.get(i));
        let Some((reads, widths, wide, scale)) = font.and_then(|f| {
            f.reads
                .as_ref()
                .zip(f.widths.as_ref())
                .map(|(r, w)| (r, w, f.wide, f.scale))
        }) else {
            if !bytes.is_empty() {
                self.out.unread(render, gs.size, 0.0);
            }
            return;
        };
        let step = if wide { 2 } else { 1 };
        // A run that would cross the cap is refused before its bytes are decoded.
        if bytes.len() / step > MAX_GLYPHS - self.out.glyphs.len().min(MAX_GLYPHS) {
            self.out.broken = true;
            return;
        }
        let sy = (render.0[2].powi(2) + render.0[3].powi(2)).sqrt();
        let em = (gs.size * sy).abs();
        let along = (render.0[0].powi(2) + render.0[1].powi(2)).sqrt();
        if !(along > 0.0 && along.is_finite()) {
            self.out.unread(render, gs.size, 0.0);
            return;
        }
        // A negative size or stretch moves the pen the other way.
        let way = if gs.size * gs.stretch < 0.0 {
            -1.0
        } else {
            1.0
        };
        let dir = (
            (way * render.0[0] / along) as f32,
            (way * render.0[1] / along) as f32,
        );
        let mut dx = 0.0;
        let mut word = String::new();
        for code in bytes.chunks(step) {
            let n = code.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b));
            let mut adv = widths.of(n) * scale * gs.size + gs.char_space;
            if !wide && n == 32 {
                adv += gs.word_space;
            }
            adv *= gs.stretch;
            word.clear();
            if code.len() == step && reads.write(code, &mut word) && word.chars().all(readable_char)
            {
                let parts = word.chars().count() as f64;
                for (i, ch) in word.chars().enumerate() {
                    // A code that reads as several letters shares its advance among them.
                    let from = dx + adv * (i as f64 / parts);
                    let to = dx + adv * ((i + 1) as f64 / parts);
                    let start = render.apply(from, 0.0);
                    let end = render.apply(to, 0.0);
                    let (cx, cy) = render.apply(f64::midpoint(from, to), 0.3 * gs.size);
                    if [cx, cy, start.0, start.1, end.0, end.1]
                        .iter()
                        .all(|n| n.is_finite())
                    {
                        self.out.glyphs.push(Glyph {
                            cx,
                            cy,
                            start,
                            end,
                            dir,
                            em,
                            seq: self.seq,
                            ch,
                        });
                        self.seq = self.seq.wrapping_add(1);
                    }
                }
                if self.out.glyphs.len() > MAX_GLYPHS {
                    self.out.broken = true;
                    return;
                }
            } else {
                // A glyph the font does not name: its line cannot claim all of its words.
                self.out.unread(render, gs.size, dx);
                if self.out.broken {
                    return;
                }
            }
            dx += adv;
        }
        *tm = Mat::translate(dx, 0.0).then(*tm);
    }

    fn form_unread(&mut self, area: Option<[f64; 4]>) {
        match area {
            Some(area) if self.out.skipped.len() < MAX_SKIPPED_FORMS => self.out.skipped.push(area),
            // Where it drew is not known, so it may have drawn anywhere.
            _ => self.out.broken = true,
        }
    }

    fn lost(&mut self) {
        self.out.broken = true;
    }

    fn done(&mut self, operations: usize) -> bool {
        self.out.broken |= operations > MAX_MARK_PAGE_OPERATIONS;
        self.out.broken
    }
}

fn page_glyphs<'a>(
    doc: &'a Document,
    page_id: ObjectId,
    cache: &mut FontCache<'a>,
    budget: &mut Budget,
) -> PageGlyphs {
    let mut sink = GlyphSink {
        cache,
        out: PageGlyphs::default(),
        seq: 0,
    };
    if !read_page_text(doc, page_id, budget, &mut sink) || sink.out.broken {
        return PageGlyphs::BROKEN;
    }
    let mut out = sink.out;
    out.glyphs.sort_by(|a, b| a.cy.total_cmp(&b.cy));
    out
}

/// Letters a typesetter joined into one glyph, written apart so the words can be found again.
fn unjoined(ch: char) -> Option<&'static str> {
    Some(match ch {
        '\u{FB00}' => "ff",
        '\u{FB01}' => "fi",
        '\u{FB02}' => "fl",
        '\u{FB03}' => "ffi",
        '\u{FB04}' => "ffl",
        '\u{FB06}' => "st",
        _ => return None,
    })
}

/// The words under a markup annotation's quads, or `None` when they cannot be stated honestly.
/// Spends `work`; an annotation that would overspend it is `None` too.
fn text_under(page: &PageGlyphs, quads: &[[f64; 8]], work: &mut usize) -> Option<String> {
    if page.broken {
        return None;
    }
    let mut out = String::new();
    for q in quads {
        let xs = [q[0], q[2], q[4], q[6]];
        let ys = [q[1], q[3], q[5], q[7]];
        let (minx, maxx) = (min_of(&xs), max_of(&xs));
        let (miny, maxy) = (min_of(&ys), max_of(&ys));
        let line = {
            let from = page.glyphs.partition_point(|g| g.cy < miny);
            let to = page.glyphs.partition_point(|g| g.cy <= maxy);
            &page.glyphs[from..to.max(from)]
        };
        let cost = page.unread.len() + page.skipped.len() + line.len();
        if cost > *work {
            *work = 0;
            return None;
        }
        *work -= cost;
        // Text on this line that could not be read: refuse rather than guess.
        if page
            .unread
            .iter()
            .any(|u| u.crosses(minx, maxx, miny - 1.0, maxy + 1.0))
        {
            return None;
        }
        // A form that was not read may have drawn words here.
        if page
            .skipped
            .iter()
            .any(|a| a[0] <= maxx && a[2] >= minx && a[1] <= maxy + 1.0 && a[3] >= miny - 1.0)
        {
            return None;
        }
        let mut hit: Vec<&Glyph> = line
            .iter()
            .filter(|g| (minx..=maxx).contains(&g.cx))
            .collect();
        if hit.iter().any(|g| right_to_left(g.ch)) {
            return None;
        }
        hit.sort_by_key(|g| g.seq);
        out.push(' ');
        let mut last: Option<&Glyph> = None;
        for g in hit {
            // Typesetters move the pen between words instead of drawing a space.
            if let Some(p) = last {
                let em = p.em.min(g.em).max(1.0);
                let (ux, uy) = (f64::from(p.dir.0), f64::from(p.dir.1));
                let turned = ux * f64::from(g.dir.0) + uy * f64::from(g.dir.1) < 0.99;
                let gap = (g.start.0 - p.end.0) * ux + (g.start.1 - p.end.1) * uy;
                if turned || gap > WORD_GAP_EMS * em || gap < -LINE_BACK_EMS * em {
                    out.push(' ');
                }
            }
            match unjoined(g.ch) {
                Some(letters) => out.push_str(letters),
                None => out.push(g.ch),
            }
            last = Some(g);
        }
        if out.len() > MAX_TEXT_BYTES * 2 {
            break;
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then(|| cap_text(&collapsed))
}

fn min_of(v: &[f64]) -> f64 {
    v.iter().copied().fold(f64::INFINITY, f64::min)
}
fn max_of(v: &[f64]) -> f64 {
    v.iter().copied().fold(f64::NEG_INFINITY, f64::max)
}

fn num(n: f64) -> String {
    let s = format!("{:.2}", if n == 0.0 { 0.0 } else { n });
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn pos0_of(a: &PdfAnnotation) -> String {
    let groups: Vec<&[f64]> = if a.kind.is_markup() && !a.quads.is_empty() {
        a.quads.iter().map(|q| &q[..]).collect()
    } else {
        a.rect.as_ref().map(|r| vec![&r[..]]).unwrap_or_default()
    };
    pdf_place(a.page, a.kind.tag(), &groups)
}

/// `p{page}:{tag}:{numbers}`, `page` 1-based, never longer than [`MAX_POS0_BYTES`]: a quad that
/// would cross the cap is left out with every one after it.
pub(crate) fn pdf_place(page: u32, tag: char, groups: &[&[f64]]) -> String {
    let mut s = format!("p{page}:{tag}:");
    let mut first = true;
    for g in groups {
        let part = g.iter().map(|n| num(*n)).collect::<Vec<_>>().join(",");
        if s.len() + 1 + part.len() > MAX_POS0_BYTES {
            break;
        }
        if !first {
            s.push(',');
        }
        s.push_str(&part);
        first = false;
    }
    s
}

/// The annotation with non-finite coordinates removed (quads all-or-nothing, a bad `/Rect`
/// dropped), so a hand-built [`PdfScan`] cannot put a NaN or infinity into `pos0` or the identity.
fn finite(a: &PdfAnnotation) -> PdfAnnotation {
    let mut a = a.clone();
    if !a.quads.iter().flatten().all(|n| n.is_finite()) {
        a.quads.clear();
    }
    a.rect = a.rect.filter(|r| r.iter().all(|n| n.is_finite()));
    a
}

fn identity_box(a: &PdfAnnotation) -> [i64; 4] {
    let r = a.rect.unwrap_or_else(|| {
        let xs: Vec<f64> = a
            .quads
            .iter()
            .flat_map(|q| [q[0], q[2], q[4], q[6]])
            .collect();
        let ys: Vec<f64> = a
            .quads
            .iter()
            .flat_map(|q| [q[1], q[3], q[5], q[7]])
            .collect();
        if xs.is_empty() {
            [0.0; 4]
        } else {
            [min_of(&xs), min_of(&ys), max_of(&xs), max_of(&ys)]
        }
    });
    let (x0, x1) = (r[0].min(r[2]), r[0].max(r[2]));
    let (y0, y1) = (r[1].min(r[3]), r[1].max(r[3]));
    [x0, y0, x1, y1].map(|n| n.round() as i64)
}

pub fn highlights_of(scan: &PdfScan, copy_id: Option<i64>) -> Vec<ImportedHighlight> {
    let mut names: HashSet<&str> = HashSet::new();
    let mut identities: HashMap<String, usize> = HashMap::new();
    // An `/NM` repeated in the file is not an identity; only its first holder uses it.
    let repeated: HashSet<&str> = {
        let mut seen = HashSet::new();
        scan.annotations
            .iter()
            .filter_map(|a| a.name.as_deref())
            .filter(|n| !seen.insert(*n))
            .collect()
    };
    scan.annotations
        .iter()
        .map(|a| {
            let place = finite(a);
            let b = identity_box(&place);
            let base = format!(
                "{}|{}|{},{},{},{}",
                a.page,
                a.kind.tag(),
                b[0],
                b[1],
                b[2],
                b[3]
            );
            let n = identities.entry(base.clone()).or_insert(0);
            *n += 1;
            let identity = if *n == 1 {
                base
            } else {
                format!("{base}|#{n}")
            };
            let origin_id = a
                .name
                .as_deref()
                .filter(|nm| !repeated.contains(nm) && names.insert(nm))
                .map(str::to_string);
            let (text, text_unavailable) = if a.kind.is_markup() {
                match &a.text {
                    Some(t) => (t.clone(), false),
                    None => (String::new(), true),
                }
            } else {
                (String::new(), false)
            };
            ImportedHighlight {
                origin: HighlightOrigin::Preview,
                copy_id,
                // `/NM` and the place are unique only inside this file.
                identity_scope: IdentityScope::Copy,
                origin_id,
                identity,
                text,
                text_unavailable,
                origin_note: a.contents.clone(),
                color: a.color.clone(),
                chapter: None,
                page: Some(i64::from(a.page)),
                page_label: a.page_label.clone(),
                mark: Some(a.kind.mark()),
                pos_kind: Some(PosKind::PdfRect),
                pos0: Some(pos0_of(&place)),
                pos1: None,
                made_at: a.made_at.clone(),
            }
        })
        .collect()
}

/// `copy_id` is the copy the file is a place of; it scopes the deletion rule. An unreadable file
/// degrades to a [`Diagnostic`] in the summary (`Ok`, nothing imported or removed); `Err` is
/// storage only.
pub async fn import_pdf_annotations(
    storage: &Storage,
    book_id: i64,
    copy_id: Option<i64>,
    path: &Path,
    reads: &Operation,
) -> Result<HighlightImportSummary> {
    let mut summary = HighlightImportSummary::default();
    let owned: PathBuf = path.to_path_buf();
    let reads = reads.clone();
    let scan = tokio::task::spawn_blocking(move || scan_pdf_annotations(&owned, &reads))
        .await
        .map_err(|e| EngineError::Other(format!("pdf scan task: {e}")))?;
    let scan = match scan {
        Ok(scan) => scan,
        Err(d) => {
            summary.diagnostics.push(d);
            return Ok(summary);
        }
    };
    summary.unparsed = scan.unparsed;
    let scan_complete = scan.is_complete();

    let mut seen: HashSet<i64> = HashSet::new();
    let mut skipped = 0;
    let highlights = highlights_of(&scan, copy_id);
    for answer in storage
        .upsert_imported_highlights(book_id, &highlights)
        .await?
    {
        let outcome = match answer {
            Ok(o) => o,
            // Every slot for this key is held by other copies' rows, so it cannot be stored; `unparsed` counts
            // it.
            Err(EngineError::InvalidInput(_)) => {
                summary.unparsed += 1;
                continue;
            }
            Err(EngineError::NotFound(_)) => {
                skipped += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        match outcome {
            ImportedOutcome::Inserted(id) => {
                summary.inserted += 1;
                seen.insert(id);
            }
            ImportedOutcome::Updated(id) => {
                summary.updated += 1;
                seen.insert(id);
            }
            ImportedOutcome::Unchanged(id) => {
                summary.unchanged += 1;
                seen.insert(id);
            }
        }
    }

    if skipped > 0 {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        summary
            .diagnostics
            .push(Diagnostic::book_removed_while_importing(
                book_id, &name, skipped,
            ));
        return Ok(summary);
    }

    // Only a copy that is exactly this one file can say which rows the file dropped.
    let removable = match copy_id {
        Some(copy) => storage.get_copy(copy).await?.is_some_and(|c| {
            c.places
                .iter()
                .filter(|p| p.kind == PlaceKind::Path)
                .count()
                <= 1
        }),
        None => false,
    };
    // And only a complete read can say so: after a cut-short scan, an unseen row may just be unread,
    // and removing it would delete the user's highlight because the file was large.
    let complete = scan_complete && summary.unparsed == 0;
    if removable && !complete {
        summary
            .diagnostics
            .push(Diagnostic::pdf_scan_incomplete(path.to_path_buf()));
    }
    if let Some(copy) = copy_id.filter(|_| removable && complete) {
        let mut kept = 0usize;
        let mut dropped = Vec::new();
        for row in storage
            .imported_highlights(book_id, HighlightOrigin::Preview)
            .await?
        {
            if row.copy_id != Some(copy) || seen.contains(&row.id) {
                continue;
            }
            if storage.imported_highlight_kept(row.id).await? {
                kept += 1;
            } else {
                dropped.push(row.id);
            }
        }
        let removed = storage.remove_imported_highlight_rows(&dropped).await?;
        summary.removed += removed.into_iter().filter(|&r| r).count();
        if kept > 0 {
            summary
                .diagnostics
                .push(Diagnostic::pdf_annotations_kept(path.to_path_buf(), kept));
        }
    }
    tracing::debug!(
        inserted = summary.inserted,
        updated = summary.updated,
        unchanged = summary.unchanged,
        removed = summary.removed,
        "imported pdf annotations"
    );
    Ok(summary)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RescanOutcome {
    Unchanged,
    Reimported,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceRescan {
    pub outcome: RescanOutcome,
    /// Empty unless `outcome` is `Reimported`.
    pub summary: HighlightImportSummary,
}

fn mtime_secs(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

/// Re-imports one `path` place's annotations only when the file's mtime differs from `last_mtime`.
/// Annotating rewrites the file but it stays the same place and copy, so hash and mtime are
/// refreshed; a missing file marks the place missing, not an error.
pub async fn rescan_path_place(
    storage: &Storage,
    copy_id: i64,
    reference: &str,
    reads: &Operation,
) -> Result<PlaceRescan> {
    let copy = storage
        .get_copy(copy_id)
        .await?
        .ok_or_else(|| EngineError::NotFound(format!("copy id {copy_id}")))?;
    let place = copy
        .places
        .iter()
        .find(|p| p.kind == PlaceKind::Path && p.reference == reference)
        .ok_or_else(|| EngineError::NotFound(format!("path place of copy {copy_id}")))?;
    rescan_place(storage, copy.book_id, place, reads).await
}

/// [`rescan_path_place`] for a `path` place already read, of a copy of `book_id`.
pub(crate) async fn rescan_place(
    storage: &Storage,
    book_id: i64,
    place: &CopyPlace,
    reads: &Operation,
) -> Result<PlaceRescan> {
    let (copy_id, reference) = (place.copy_id, place.reference.as_str());
    let path = Path::new(reference);
    let meta = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            storage
                .mark_place_missing(PlaceKind::Path, reference, crate::storage::now_unix())
                .await?;
            return Ok(PlaceRescan {
                outcome: RescanOutcome::Missing,
                summary: HighlightImportSummary::default(),
            });
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            storage
                .mark_place_missing(PlaceKind::Path, reference, crate::storage::now_unix())
                .await?;
            return Ok(PlaceRescan {
                outcome: RescanOutcome::Missing,
                summary: HighlightImportSummary::default(),
            });
        }
        Err(e) => return Err(e.into()),
    };
    storage.unmiss_place(PlaceKind::Path, reference).await?;
    let mtime = mtime_secs(&meta);
    if mtime.is_some() && place.last_mtime == mtime {
        storage
            .refresh_place(
                PlaceKind::Path,
                reference,
                place.last_hash.as_deref(),
                place.last_mtime,
            )
            .await?;
        return Ok(PlaceRescan {
            outcome: RescanOutcome::Unchanged,
            summary: HighlightImportSummary::default(),
        });
    }
    let summary = import_pdf_annotations(storage, book_id, Some(copy_id), path, reads).await?;
    let hash = crate::files::sha256_of(path)?;
    storage
        .refresh_place(PlaceKind::Path, reference, Some(&hash), mtime)
        .await?;
    Ok(PlaceRescan {
        outcome: RescanOutcome::Reimported,
        summary,
    })
}

#[cfg(any(test, feature = "internals"))]
#[derive(Debug, Clone, Default)]
pub struct SyntheticPage {
    /// `(x, y, font, text)`; font 1 is Courier (measurable), 2 is Helvetica with no `/Widths` (not
    /// measurable).
    pub lines: Vec<(f64, f64, u8, String)>,
    pub annots: Vec<String>,
}

/// A PDF 1.4 file hand-assembled as bytes with an exact xref table, so no fixture depends on
/// `lopdf`. Courier 12 is 7.2 points per character, which the tests' quad points assume.
#[cfg(any(test, feature = "internals"))]
pub fn synthetic_annotated_pdf(pages: &[SyntheticPage]) -> Vec<u8> {
    synthetic_annotated_pdf_with(pages, &[], None)
}

/// [`synthetic_annotated_pdf`] with `/Info` entries and an XMP packet, as a paper carries them.
#[cfg(any(test, feature = "internals"))]
pub fn synthetic_annotated_pdf_with(
    pages: &[SyntheticPage],
    info: &[(&str, &str)],
    xmp: Option<&str>,
) -> Vec<u8> {
    synthetic_pdf_in_catalog(pages, info, xmp, "")
}

/// [`synthetic_annotated_pdf`] whose catalog also holds `catalog`, written as PDF syntax
/// (`/PageLabels << /Nums [0 << /S /r >>] >>`).
#[cfg(any(test, feature = "internals"))]
pub fn synthetic_annotated_pdf_in_catalog(pages: &[SyntheticPage], catalog: &str) -> Vec<u8> {
    synthetic_pdf_in_catalog(pages, &[], None, &format!(" {catalog}"))
}

/// `catalog` is written straight after the catalog's other entries, so it starts with a space.
#[cfg(any(test, feature = "internals"))]
fn synthetic_pdf_in_catalog(
    pages: &[SyntheticPage],
    info: &[(&str, &str)],
    xmp: Option<&str>,
    catalog: &str,
) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    let push = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, n: usize, body: &str| {
        assert_eq!(offsets.len() + 1, n, "objects are written in number order");
        offsets.push(out.len());
        out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
    };
    let mut bases = Vec::new();
    let mut next = 5;
    for p in pages {
        bases.push(next);
        next += 2 + p.annots.len();
    }
    // The XMP packet and `/Info` follow the pages, numbered from the first number they leave.
    let xmp_at = xmp.map(|_| next);
    let metadata = xmp_at
        .map(|n| format!(" /Metadata {n} 0 R"))
        .unwrap_or_default();
    push(
        &mut out,
        &mut offsets,
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R{metadata}{catalog} >>"),
    );
    let kids: String = bases.iter().map(|b| format!("{b} 0 R ")).collect();
    push(
        &mut out,
        &mut offsets,
        2,
        &format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()),
    );
    push(
        &mut out,
        &mut offsets,
        3,
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>",
    );
    push(
        &mut out,
        &mut offsets,
        4,
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    );
    for (p, &base) in pages.iter().zip(&bases) {
        let annots: String = (0..p.annots.len())
            .map(|i| format!("{} 0 R ", base + 2 + i))
            .collect();
        push(
            &mut out,
            &mut offsets,
            base,
            &format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> \
                 /Contents {} 0 R /Annots [{annots}] >>",
                base + 1
            ),
        );
        let mut stream = String::new();
        for (x, y, font, text) in &p.lines {
            let esc = text
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            stream.push_str(&format!("BT /F{font} 12 Tf {x} {y} Td ({esc}) Tj ET\n"));
        }
        push(
            &mut out,
            &mut offsets,
            base + 1,
            &format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
        );
        for (i, a) in p.annots.iter().enumerate() {
            push(
                &mut out,
                &mut offsets,
                base + 2 + i,
                &format!("<< /Type /Annot {a} >>"),
            );
        }
    }
    if let (Some(n), Some(packet)) = (xmp_at, xmp) {
        push(
            &mut out,
            &mut offsets,
            n,
            &format!(
                "<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n{packet}\nendstream",
                packet.len()
            ),
        );
    }
    let info_at = (!info.is_empty()).then(|| {
        let entries: String = info
            .iter()
            .map(|(k, v)| {
                let v = v
                    .replace('\\', "\\\\")
                    .replace('(', "\\(")
                    .replace(')', "\\)");
                format!(" /{k} ({v})")
            })
            .collect();
        let n = offsets.len() + 1;
        push(&mut out, &mut offsets, n, &format!("<<{entries} >>"));
        n
    });
    let count = offsets.len() + 1;
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    let info = info_at
        .map(|n| format!(" /Info {n} 0 R"))
        .unwrap_or_default();
    out.extend_from_slice(
        format!("trailer\n<< /Size {count} /Root 1 0 R{info} >>\nstartxref\n{xref_at}\n%%EOF\n")
            .as_bytes(),
    );
    out
}

/// A one-page PDF 1.4 file whose content stream and resources are written by the caller, for
/// the shapes typeset papers take. `resources` is the page's resource dictionary's entries;
/// `objects` are numbered from 5, as `resources` and each other name them, and a stream among
/// them is written with [`synthetic_stream`]. Hand-assembled, as [`synthetic_annotated_pdf`] is.
#[cfg(any(test, feature = "internals"))]
pub fn synthetic_typeset_pdf(
    content: &str,
    resources: &str,
    objects: &[String],
    annots: &[String],
) -> Vec<u8> {
    let mut bodies = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
    ];
    let first_annot = 5 + objects.len();
    let refs: String = (0..annots.len())
        .map(|i| format!("{} 0 R ", first_annot + i))
        .collect();
    bodies.push(format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << {resources} >> \
         /Contents 4 0 R /Annots [{refs}] >>"
    ));
    bodies.push(synthetic_stream("", content));
    bodies.extend(objects.iter().cloned());
    bodies.extend(annots.iter().map(|a| format!("<< /Type /Annot {a} >>")));
    let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let count = offsets.len() + 1;
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n")
            .as_bytes(),
    );
    out
}

/// A stream object's body: `entries` in its dictionary beside its length, then `data`.
#[cfg(any(test, feature = "internals"))]
pub fn synthetic_stream(entries: &str, data: &str) -> String {
    format!(
        "<< {entries} /Length {} >>\nstream\n{data}\nendstream",
        data.len() + 1
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A document whose `/PageLabels` is one node holding `nums` and naming itself as its kid
    /// `kids` times.
    fn labels_naming_themselves(nums: Vec<Object>, kids: usize) -> Document {
        let mut doc = Document::with_version("1.4");
        let node = doc.new_object_id();
        let mut labels = Dictionary::new();
        labels.set("Nums", Object::Array(nums));
        labels.set("Kids", Object::Array(vec![Object::Reference(node); kids]));
        doc.objects.insert(node, Object::Dictionary(labels));
        let mut catalog = Dictionary::new();
        catalog.set("PageLabels", Object::Reference(node));
        let root = doc.add_object(Object::Dictionary(catalog));
        doc.trailer.set("Root", Object::Reference(root));
        doc
    }

    fn decimal() -> Object {
        let mut range = Dictionary::new();
        range.set("S", Object::Name(b"D".to_vec()));
        Object::Dictionary(range)
    }

    /// A label node that names itself as its kid is read once.
    #[test]
    fn a_page_label_node_that_names_itself_is_read_once() {
        let doc = labels_naming_themselves(vec![Object::Integer(0), decimal()], 1);
        let (ranges, looked) = page_label_ranges_counted(&doc);
        assert_eq!(page_label(&ranges, 3).as_deref(), Some("3"));
        assert_eq!(looked, 3, "the node, its pair, and the node again");
    }

    /// A node naming itself as more kids than the cap is refused before any kid is visited.
    #[test]
    fn a_page_label_node_with_more_kids_than_the_cap_is_refused_unvisited() {
        let doc = labels_naming_themselves(vec![Object::Integer(0), decimal()], MAX_LABEL_NODES);
        let (ranges, looked) = page_label_ranges_counted(&doc);
        assert!(ranges.is_empty());
        assert_eq!(looked, 2, "the node and its pair");
    }

    /// Pairs whose key is no page number count toward the cap like any other, however often
    /// their node is named.
    #[test]
    fn page_label_pairs_that_name_no_page_still_spend_the_cap() {
        let mut nums = Vec::new();
        for _ in 0..10_000 {
            nums.push(Object::Name(b"junk".to_vec()));
            nums.push(decimal());
        }
        let doc = labels_naming_themselves(nums, MAX_LABEL_NODES - 1);
        let (ranges, looked) = page_label_ranges_counted(&doc);
        assert!(ranges.is_empty());
        assert_eq!(looked, 1 + MAX_LABEL_RANGES + 1);
    }

    #[test]
    fn letters_and_numerals_number_pages_as_pdf_does() {
        assert_eq!(roman(1994).as_deref(), Some("MCMXCIV"));
        assert_eq!(roman(0), None);
        assert_eq!(roman(4000), None);
        assert_eq!(letters(1, b'A').as_deref(), Some("A"));
        assert_eq!(letters(26, b'a').as_deref(), Some("z"));
        assert_eq!(letters(27, b'A').as_deref(), Some("AA"));
        assert_eq!(letters(53, b'A').as_deref(), Some("AAA"));
        assert_eq!(letters(26 * MAX_LABEL_LETTERS + 1, b'A'), None);
    }

    #[tokio::test]
    async fn an_unchanged_rescan_still_stamps_when_the_place_was_seen() {
        use crate::copies::{CopyForm, LearnedFrom, NewCopy, NewPlace, Tenure};
        let s = Storage::connect("sqlite::memory:").await.unwrap();
        let book = s
            .upsert_book(
                &crate::Book {
                    title: Some("A".into()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.pdf");
        std::fs::write(&p, synthetic_annotated_pdf(&[SyntheticPage::default()])).unwrap();
        let copy = s
            .create_copy(&NewCopy::new(
                book,
                Some(CopyForm::File),
                Tenure::Own,
                LearnedFrom::FileImport,
            ))
            .await
            .unwrap()
            .id;
        let reference = p.display().to_string();
        let mut place = NewPlace::new(PlaceKind::Path, reference.clone());
        place.last_hash = Some("recorded-hash".into());
        place.last_mtime = mtime_secs(&std::fs::metadata(&p).unwrap());
        s.attach_place(copy, &place).await.unwrap();
        sqlx::query("UPDATE copy_places SET last_seen_at = 1000 WHERE ref = ?")
            .bind(&reference)
            .execute(s.pool())
            .await
            .unwrap();

        let r = rescan_path_place(&s, copy, &reference, &Operation::batch())
            .await
            .unwrap();
        assert_eq!(r.outcome, RescanOutcome::Unchanged);
        assert_eq!(r.summary, HighlightImportSummary::default());
        let after = &s.get_copy(copy).await.unwrap().unwrap().places[0];
        assert!(after.last_seen_at.unwrap() > 1000, "{after:?}");
        assert_eq!(after.last_hash.as_deref(), Some("recorded-hash"));
        assert_eq!(after.last_mtime, place.last_mtime);
    }

    #[test]
    fn dates_are_normalised_to_utc_or_kept_as_written() {
        let date = |raw: &str| pdf_date(raw).unwrap_or_default();
        assert_eq!(date("D:20260105211408+01'00'"), "2026-01-05 20:14:08");
        assert_eq!(date("D:20260105211408-05'30'"), "2026-01-06 02:44:08");
        assert_eq!(date("D:20260105211408Z"), "2026-01-05 21:14:08");
        assert_eq!(date("D:2026"), "2026-01-01 00:00:00");
        assert_eq!(date("D:00010101000000-01'00'"), "0001-01-01 01:00:00");
        assert_eq!(date("last tuesday"), "last tuesday");
        assert_eq!(date("D:20261399"), "D:20261399");
        // Year 0, and a zone that carries the time out of the calendar's years, are no date.
        for raw in [
            "D:0000",
            "D:00000101000000Z",
            "D:00000101000000+23'59'",
            "D:00010101000000+00'01'",
            "D:99991231235959-23'59'",
        ] {
            assert_eq!(pdf_date(raw), None, "{raw}");
        }
    }

    #[test]
    fn notes_and_names_keep_their_lines_and_lose_other_controls() {
        assert_eq!(
            without_controls("\u{1b}[31mred\u{1b}[0m \u{0}nul\r\nnext\rline\ttab\u{85}"),
            "[31mred[0m nul\nnext\nline\ttab"
        );
        assert_eq!(without_controls("Middlemarch"), "Middlemarch");
    }

    #[test]
    fn colours_fold_to_rgb_hex() {
        assert_eq!(color_hex(&[1.0, 1.0, 0.0]).as_deref(), Some("#ffff00"));
        assert_eq!(color_hex(&[0.5]).as_deref(), Some("#808080"));
        assert_eq!(color_hex(&[0.0, 0.0, 1.0, 0.0]).as_deref(), Some("#ffff00"));
        assert_eq!(color_hex(&[]), None);
        assert_eq!(color_hex(&[1.0, 2.0]), None);
    }

    #[test]
    fn strings_decode_as_utf16_utf8_or_latin1() {
        assert_eq!(pdf_text(&[0xFE, 0xFF, 0x00, 0x68, 0x00, 0x69]), "hi");
        assert_eq!(pdf_text(&[0xEF, 0xBB, 0xBF, b'o', b'k']), "ok");
        assert_eq!(pdf_text(b"plain"), "plain");
    }

    #[test]
    fn every_stream_lopdf_inflates_for_an_encoding_is_charged() {
        use lopdf::{Dictionary, Document, Object, Stream};
        const N: usize = 10_000;
        let mut doc = Document::with_version("1.4");
        let to_unicode = doc.add_object(Stream::new(Dictionary::new(), vec![b' '; N]));
        let font = |encoding: Option<&[u8]>| {
            let mut f = Dictionary::new();
            f.set("Type", Object::Name(b"Font".to_vec()));
            f.set("Subtype", Object::Name(b"Type1".to_vec()));
            f.set("BaseFont", Object::Name(b"Courier".to_vec()));
            if let Some(encoding) = encoding {
                f.set("Encoding", Object::Name(encoding.to_vec()));
            }
            f.set("ToUnicode", Object::Reference(to_unicode));
            f
        };

        // With no encoding named, the map to Unicode is what lopdf inflates.
        let names = &mut GlyphNames::default();
        let identity = font(None);
        let mut budget = Budget::new();
        let _ = font_info(&doc, &identity, &mut budget, names);
        assert_eq!(MAX_FILE_FONT_BYTES - budget.font_bytes, 2 * N);

        // A map beside a named encoding is read first, and so charged the same.
        let mut budget = Budget::new();
        let _ = font_info(&doc, &font(Some(b"WinAnsiEncoding")), &mut budget, names);
        assert_eq!(MAX_FILE_FONT_BYTES - budget.font_bytes, 2 * N);

        let mut budget = Budget::new();
        budget.font_bytes = N / 2;
        let info = font_info(&doc, &identity, &mut budget, names);
        assert!(info.reads.is_none() && info.widths.is_none());
        assert_eq!(budget.font_bytes, 0);

        let mut budget = Budget::new();
        budget.font_bytes = N + N / 2;
        let info = font_info(&doc, &identity, &mut budget, names);
        assert!(info.reads.is_none());
        assert_eq!(budget.font_bytes, 0);
    }

    fn composite_with_widths(w: Vec<Object>) -> (Document, Dictionary) {
        let mut doc = Document::with_version("1.4");
        let mut descendant = Dictionary::new();
        descendant.set("W", Object::Array(w));
        let descendant = doc.add_object(Object::Dictionary(descendant));
        let mut font = Dictionary::new();
        font.set(
            "DescendantFonts",
            Object::Array(vec![Object::Reference(descendant)]),
        );
        (doc, font)
    }

    /// One entry of `/W` may give every glyph a width, and a file may repeat it as often as it
    /// has room: what is held grows with the entries kept, never with the glyphs they cover.
    #[test]
    fn a_run_of_glyph_widths_is_held_as_one_run() {
        let whole = [0, 65535, 500].map(Object::Integer);
        let (doc, font) = composite_with_widths(whole.to_vec());
        let widths = glyph_widths(&doc, &font).unwrap();
        assert_eq!(widths.held(), 1);
        assert_eq!(widths.of(0), 500.0);
        assert_eq!(widths.of(40_000), 500.0);

        // Twenty thousand runs side by side are twenty thousand entries.
        let mut apart = Vec::new();
        for g in 0..20_000 {
            apart.extend([g * 3, g * 3 + 1, 400 + g % 7].map(Object::Integer));
        }
        let (doc, font) = composite_with_widths(apart);
        let widths = glyph_widths(&doc, &font).unwrap();
        assert_eq!(widths.held(), 20_000);
        assert_eq!(widths.of(30), 403.0);
        assert_eq!(widths.of(31), 403.0);
        assert_eq!(widths.of(32), 1000.0);

        // Twenty thousand runs over the same glyphs say nothing one can hold to.
        let mut over = Vec::new();
        for _ in 0..20_000 {
            over.extend(whole.clone());
        }
        let (doc, font) = composite_with_widths(over);
        assert!(glyph_widths(&doc, &font).is_none());

        let mut many = Vec::new();
        for g in 0..=MAX_WIDTH_ENTRIES as i64 {
            many.extend([Object::Integer(g % 60_000), Object::Array(vec![])]);
        }
        let (doc, font) = composite_with_widths(many);
        assert!(glyph_widths(&doc, &font).is_none());

        let listed = vec![Object::Integer(500); MAX_GLYPH_WIDTHS + 1];
        let (doc, font) = composite_with_widths(vec![Object::Integer(0), Object::Array(listed)]);
        assert!(glyph_widths(&doc, &font).is_none());
    }

    #[test]
    fn a_first_code_as_far_off_as_a_number_goes_is_no_width_and_no_overflow() {
        let widths = Widths::Table {
            first: i64::MIN,
            widths: vec![600.0; 256],
            missing: 250.0,
        };
        assert_eq!(widths.of(65), 250.0);
        assert_eq!(widths.of(u32::MAX), 250.0);
    }

    /// lopdf visits every code a range covers and adds to a string's last unit unchecked, so a
    /// map is handed to it only when its ranges are few codes and count within `FFFF`.
    #[test]
    fn a_map_to_unicode_is_checked_before_lopdf_reads_it() {
        let map = |ranges: &str| {
            format!(
                "begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange {ranges} endcmap"
            )
        };
        let sound = |ranges: &str| cmap_ranges_are_sound(map(ranges).as_bytes());
        assert!(sound("1 beginbfrange <0000> <FFFF> <0000> endbfrange"));
        assert!(sound(
            "2 beginbfrange <0041><005A><0061>\n<0001> <0003> [<0066> <00660069> <0069>] endbfrange"
        ));
        assert!(sound("1 beginbfrange <0000> <000F> <FFFFFFF0> endbfrange"));
        assert!(!sound("1 beginbfrange <0000> <FFFF> <FFFFFFF0> endbfrange"));
        assert!(!sound("1 beginbfrange <0000> <0010> <FFFFFFF0> endbfrange"));
        assert!(!sound(
            "1 beginbfrange <00000000> <FFFFFFFF> <0041> endbfrange"
        ));
        let many = "<0000> <FFFF> <0000> ".repeat(17);
        assert!(!sound(&format!("17 beginbfrange {many} endbfrange")));
        assert!(!sound("1 beginbfrange <0000> junk <0041> endbfrange"));
        assert!(cmap_ranges_are_sound(b"not a map at all"));

        // The check stands where lopdf is handed the map: a font whose map lopdf would count
        // past `FFFF` with reads as none, and one whose map is sound reads by it.
        let mut doc = Document::with_version("1.4");
        let mut font = |ranges: &str| {
            let text = format!(
                "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
                 /CMapName /Body def /CMapType 2 def \
                 1 begincodespacerange <0000> <FFFF> endcodespacerange {ranges} \
                 endcmap CMapName currentdict /CMap defineresource pop end end"
            );
            let map = doc.add_object(lopdf::Stream::new(Dictionary::new(), text.into_bytes()));
            let mut f = Dictionary::new();
            f.set("Type", Object::Name(b"Font".to_vec()));
            f.set("Subtype", Object::Name(b"Type0".to_vec()));
            f.set("Encoding", Object::Name(b"Identity-H".to_vec()));
            f.set("ToUnicode", Object::Reference(map));
            f
        };
        let unsound = font("1 beginbfrange <0000> <FFFF> <FFFFFFF0> endbfrange");
        let sound = font("1 beginbfrange <0041> <005A> <0061> endbfrange");
        assert!(matches!(
            probed_encoding(&doc, &unsound, &mut Budget::new()),
            Ok(None)
        ));
        let Ok(Some(read)) = probed_encoding(&doc, &sound, &mut Budget::new()) else {
            panic!("a sound map is read");
        };
        let mut out = String::new();
        read.write_to_string(&[0, 0x42], &mut out).unwrap();
        assert_eq!(out, "b");
    }

    /// A sink that counts what it is shown and keeps where unread forms would have drawn.
    #[derive(Default)]
    struct Counted {
        shown: Vec<Vec<u8>>,
        unread: Vec<Option<[f64; 4]>>,
        lost: usize,
    }

    impl<'a> TextSink<'a> for Counted {
        fn font(&mut self, _: &'a Document, _: &'a Dictionary, _: &mut Budget) -> usize {
            0
        }
        fn show(&mut self, bytes: &[u8], _: &Gs, _: &mut Mat) {
            self.shown.push(bytes[..bytes.len().min(8)].to_vec());
        }
        fn form_unread(&mut self, area: Option<[f64; 4]>) {
            self.unread.push(area);
        }
        fn lost(&mut self) {
            self.lost += 1;
        }
        fn done(&mut self, _: usize) -> bool {
            false
        }
    }

    /// A page drawing `forms` forms one inside the next, each `bytes` long, and then a word.
    fn nested_forms(forms: usize, bytes: usize) -> (Document, ObjectId) {
        use lopdf::Stream;
        let mut doc = Document::with_version("1.4");
        let mut inner: Option<ObjectId> = None;
        for _ in 0..forms {
            let mut dict = Dictionary::new();
            dict.set("Type", Object::Name(b"XObject".to_vec()));
            dict.set("Subtype", Object::Name(b"Form".to_vec()));
            dict.set(
                "BBox",
                Object::Array([0, 0, 10, 10].map(Object::Integer).to_vec()),
            );
            let mut content = b"(form) Tj (".to_vec();
            content.resize(bytes, b'x');
            content.extend_from_slice(b") Tj");
            if let Some(inner) = inner {
                let mut forms = Dictionary::new();
                forms.set("Fm", Object::Reference(inner));
                let mut resources = Dictionary::new();
                resources.set("XObject", Object::Dictionary(forms));
                dict.set("Resources", Object::Dictionary(resources));
                content.extend_from_slice(b" /Fm Do");
            }
            inner = Some(doc.add_object(Stream::new(dict, content)));
        }
        let contents = doc.add_object(Stream::new(
            Dictionary::new(),
            b"1 0 0 1 100 200 cm /Fm Do (after) Tj".to_vec(),
        ));
        let mut forms = Dictionary::new();
        forms.set("Fm", Object::Reference(inner.unwrap()));
        let mut resources = Dictionary::new();
        resources.set("XObject", Object::Dictionary(forms));
        let pages = doc.new_object_id();
        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", Object::Reference(pages));
        page.set("Contents", Object::Reference(contents));
        page.set("Resources", Object::Dictionary(resources));
        let page = doc.add_object(Object::Dictionary(page));
        let mut tree = Dictionary::new();
        tree.set("Type", Object::Name(b"Pages".to_vec()));
        tree.set("Kids", Object::Array(vec![Object::Reference(page)]));
        tree.set("Count", Object::Integer(1));
        doc.objects.insert(pages, Object::Dictionary(tree));
        (doc, page)
    }

    /// Forms inside forms are all held while the innermost is read, so what one page may
    /// inflate for its forms is bounded in all, not form by form: past it a form is left
    /// unread, its box is told, and the page goes on.
    #[test]
    fn the_forms_of_one_page_inflate_no_more_than_the_page_may() {
        const EACH: usize = 7 * 1024 * 1024;
        let (doc, page) = nested_forms(7, EACH);
        let mut budget = Budget::new();
        let mut sink = Counted::default();
        assert!(read_page_text(&doc, page, &mut budget, &mut sink));
        let inflated = MAX_FILE_CONTENT_BYTES - budget.content_bytes;
        assert!(inflated <= MAX_PAGE_TOTAL_CONTENT_BYTES, "{inflated}");
        let read = sink.shown.iter().filter(|s| *s == b"form").count();
        assert_eq!(read, MAX_PAGE_TOTAL_CONTENT_BYTES / (EACH + 64));
        assert_eq!(sink.unread, [Some([100.0, 200.0, 110.0, 210.0])]);
        assert_eq!(sink.shown.last().unwrap(), b"after");
    }

    /// Each drawing of a form costs the page and the file, though the form draws next to
    /// nothing, so no number of drawings is free; past the file's budget the page is lost.
    #[test]
    fn every_drawing_of_a_form_is_charged() {
        let (mut doc, page) = nested_forms(1, 16);
        let contents = doc
            .get_dictionary(page)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_reference()
            .unwrap();
        let mut drawn = b"/Fm Do ".repeat(200);
        drawn.extend_from_slice(b"(after) Tj");
        doc.get_object_mut(contents)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .set_content(drawn);

        let mut budget = Budget::new();
        let mut sink = Counted::default();
        assert!(read_page_text(&doc, page, &mut budget, &mut sink));
        assert!(MAX_FILE_CONTENT_BYTES - budget.content_bytes >= 200 * (FORM_DRAW_BYTES + 16));
        assert_eq!(sink.lost, 0);
        assert_eq!(sink.shown.last().unwrap(), b"after");

        let mut budget = Budget::new();
        budget.content_bytes = 100 * FORM_DRAW_BYTES;
        let mut sink = Counted::default();
        read_page_text(&doc, page, &mut budget, &mut sink);
        assert!(sink.lost > 0);
        assert!(sink.shown.iter().filter(|s| *s == b"form").count() < 100);
        assert_eq!(budget.content_bytes, 0);
    }

    fn named_font(name: String, rest: &[(&str, Object)]) -> Dictionary {
        let mut f = Dictionary::new();
        f.set("Type", Object::Name(b"Font".to_vec()));
        f.set("Subtype", Object::Name(b"Type1".to_vec()));
        f.set("BaseFont", Object::Name(name.into_bytes()));
        f.set("FirstChar", Object::Integer(65));
        f.set("Widths", Object::Array(vec![Object::Integer(600)]));
        for (key, value) in rest {
            f.set(key.as_bytes(), value.clone());
        }
        f
    }

    /// Fonts past the file's cap are read as one font whose words are not known, and cost
    /// nothing more each.
    #[test]
    fn fonts_past_the_file_s_cap_are_one_unread_font() {
        let doc = Document::with_version("1.4");
        let winansi = ("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
        let fonts: Vec<Dictionary> = (0..MAX_FILE_FONTS + 3)
            .map(|i| named_font(format!("F{i}"), std::slice::from_ref(&winansi)))
            .collect();
        let mut cache = FontCache::default();
        let mut budget = Budget::new();
        let at: Vec<usize> = fonts
            .iter()
            .map(|f| cache.index(&doc, f, &mut budget))
            .collect();
        assert!(cache.infos[at[0]].reads.is_some());
        assert!(cache.infos[at[MAX_FILE_FONTS - 1]].reads.is_some());
        let past = at[MAX_FILE_FONTS];
        assert!(at[MAX_FILE_FONTS..].iter().all(|i| *i == past));
        assert!(cache.infos[past].reads.is_none() && cache.infos[past].widths.is_none());
        assert_eq!(cache.infos.len(), MAX_FILE_FONTS + 1);
        assert_eq!(cache.index(&doc, &fonts[0], &mut budget), at[0]);
    }

    /// A glyph name is looked up in lopdf's list once a file and only for so many names, and
    /// `/Differences` that fonts share are read once.
    #[test]
    fn glyph_names_and_differences_are_read_once_a_file() {
        let mut names = GlyphNames::default();
        assert_eq!(names.char_of(b"A"), Some('A'));
        assert!(
            names.looked_up.is_empty(),
            "a name this crate knows is not looked up"
        );
        assert_eq!(names.char_of(b"not-a-glyph"), None);
        assert_eq!(names.char_of(b"not-a-glyph"), None);
        assert_eq!(names.looked_up.len(), 1);
        assert_eq!(
            names.char_of(&[b'x'; crate::type1::MAX_GLYPH_NAME_BYTES + 1]),
            None
        );
        assert_eq!(names.looked_up.len(), 1, "a name too long is not looked up");
        for i in 0..MAX_LOOKED_UP_NAMES + 10 {
            names.char_of(format!("junk{i}").as_bytes());
        }
        assert_eq!(names.looked_up.len(), MAX_LOOKED_UP_NAMES);

        let doc = Document::with_version("1.4");
        let mut encoding = Dictionary::new();
        encoding.set(
            "Differences",
            Object::Array(vec![
                Object::Integer(65),
                Object::Name(b"B".to_vec()),
                Object::Name(b"C".to_vec()),
            ]),
        );
        let shared = Object::Dictionary(encoding);
        let one = named_font("One".into(), &[("Encoding", shared.clone())]);
        let mut cache = FontCache::default();
        let mut budget = Budget::new();
        let first = cache.index(&doc, &one, &mut budget);
        assert_eq!(cache.names.differences.len(), 1);
        let mut out = String::new();
        let reads = cache.infos[first].reads.as_ref().unwrap();
        assert!(reads.write(b"A", &mut out));
        assert_eq!(out, "B");
        // The same array read through the same font again is not read again.
        let array = one
            .get(b"Encoding")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Differences")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(
            cache.names.differences(&doc, array),
            Some(vec![(65, Some('B')), (66, Some('C'))])
        );
        assert_eq!(cache.names.differences.len(), 1);
    }

    /// A character that says nothing a reader could read is no character of a mark's words.
    #[test]
    fn controls_formats_and_private_characters_are_not_words() {
        for ch in [
            '\0',
            '\u{7}',
            '\t',
            '\u{9F}',
            '\u{200E}',
            '\u{202E}',
            '\u{2066}',
            '\u{061C}',
            '\u{E000}',
            '\u{F8FF}',
            '\u{FDD0}',
            '\u{FFFE}',
            '\u{1FFFF}',
            '\u{10FFFD}',
            '\u{FFFD}',
            '\u{AD}',
            '\u{34F}',
            '\u{180E}',
            '\u{200B}',
            '\u{200D}',
            '\u{2060}',
            '\u{FEFF}',
            '\u{FFF9}',
            '\u{1D173}',
            '\u{E0001}',
            '\u{E0041}',
        ] {
            assert!(!readable_char(ch), "{:X}", u32::from(ch));
        }
        for ch in ['a', ' ', 'é', 'Д', 'ﬁ', '∞', '\u{2010}', '\u{1D400}'] {
            assert!(readable_char(ch), "{:X}", u32::from(ch));
        }
    }

    /// A Type 3 font's widths are in its own units, which its matrix sizes; a matrix that turns
    /// or slants the glyphs is not measured.
    #[test]
    fn a_type3_font_s_widths_are_sized_by_its_matrix() {
        let doc = Document::with_version("1.4");
        let matrix = |m: [f64; 6]| {
            let mut f = Dictionary::new();
            f.set("Subtype", Object::Name(b"Type3".to_vec()));
            f.set(
                "FontMatrix",
                Object::Array(m.iter().map(|n| Object::Real(*n as f32)).collect()),
            );
            f
        };
        let scale = |m| width_scale(&doc, &matrix(m));
        assert!((scale([0.01, 0.0, 0.0, 0.01, 0.0, 0.0]).unwrap() - 0.01).abs() < 1e-6);
        assert_eq!(scale([0.01, 0.002, 0.0, 0.01, 0.0, 0.0]), None);
        assert_eq!(scale([-0.01, 0.0, 0.0, 0.01, 0.0, 0.0]), None);
        assert_eq!(scale([0.0, 0.0, 0.0, 0.01, 0.0, 0.0]), None);
        let mut none = matrix([0.0; 6]);
        none.remove(b"FontMatrix");
        assert_eq!(width_scale(&doc, &none), None);
        assert_eq!(width_scale(&doc, &named_font("F".into(), &[])), Some(0.001));
    }

    #[test]
    fn numbers_print_compactly() {
        assert_eq!(num(144.0), "144");
        assert_eq!(num(208.8), "208.8");
        assert_eq!(num(-0.0), "0");
    }
}
