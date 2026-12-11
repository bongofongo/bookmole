//! The lines a program and its helper exchange. Both ends are the same build, so this mirrors the
//! reading's own types field by field; a field added there and not here fails to compile.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::diagnostic::{Diagnostic, DiagnosticKind, ErrorClass};
use crate::identify::{FoundIdentifier, FoundIn};
use crate::pdf::{PdfEvidence, PdfInfo};
use crate::preview::{AnnotKind, PdfAnnotation, PdfScan};

/// What one request reads of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Read {
    /// [`crate::pdf::pdf_info`], and whether the file can be read at all
    /// ([`crate::preview::refusal`]).
    Info,
    /// [`crate::pdf::pdf_identity`]: the info and the evidence of one parse.
    Identity,
    /// [`crate::preview::scan_pdf_annotations`].
    Marks,
    /// What the helper must not be able to do, tried in the folder named.
    #[cfg(feature = "internals")]
    Probe,
    /// A fault off any stack's guard, as a reading gone wrong in a way no limit catches.
    #[cfg(feature = "internals")]
    Fault,
}

impl Read {
    /// How much of a file the reading takes: each reads all the one before it does.
    pub fn depth(self) -> u8 {
        match self {
            Read::Info => 0,
            Read::Identity => 1,
            Read::Marks => 2,
            #[cfg(feature = "internals")]
            Read::Probe | Read::Fault => 2,
        }
    }
}

/// What the helper holds itself to, sent once before the first request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Setup {
    pub heap_bytes: Option<u64>,
    pub address_space_bytes: Option<u64>,
    pub cpu_seconds: Option<u64>,
    pub deadline_ms: Option<u64>,
    pub idle_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Request {
    pub id: u64,
    pub read: Read,
    pub path: WirePath,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Answer {
    pub id: u64,
    pub body: Body,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Body {
    Info(Result<Info, Refusal>),
    Identity(Result<Identity, Refusal>),
    Marks(Result<Scan, Refusal>),
    #[cfg(feature = "internals")]
    Probe(Vec<Attempt>),
}

/// One thing a helper tried, and the system's words if it was refused.
#[cfg(feature = "internals")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub act: String,
    pub refused: Option<String>,
}

impl Body {
    pub fn read(&self) -> Read {
        match self {
            Body::Info(_) => Read::Info,
            Body::Identity(_) => Read::Identity,
            Body::Marks(_) => Read::Marks,
            #[cfg(feature = "internals")]
            Body::Probe(_) => Read::Probe,
        }
    }
}

/// A path as the system spells it, byte for byte.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct WirePath(
    #[cfg(unix)] Vec<u8>,
    #[cfg(windows)] Vec<u16>,
    #[cfg(not(any(unix, windows)))] String,
);

impl WirePath {
    pub fn of(path: &Path) -> WirePath {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            WirePath(path.as_os_str().as_bytes().to_vec())
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            WirePath(path.as_os_str().encode_wide().collect())
        }
        #[cfg(not(any(unix, windows)))]
        {
            WirePath(path.to_string_lossy().into_owned())
        }
    }

    pub fn path(&self) -> PathBuf {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(&self.0))
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            PathBuf::from(std::ffi::OsString::from_wide(&self.0))
        }
        #[cfg(not(any(unix, windows)))]
        {
            PathBuf::from(&self.0)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Info {
    page_count: Option<i64>,
    title: Option<String>,
}

impl From<PdfInfo> for Info {
    fn from(i: PdfInfo) -> Info {
        let PdfInfo { page_count, title } = i;
        Info { page_count, title }
    }
}

impl From<Info> for PdfInfo {
    fn from(i: Info) -> PdfInfo {
        let Info { page_count, title } = i;
        PdfInfo { page_count, title }
    }
}

/// Why a file was not read, without the path: the program puts back its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Refusal {
    Unreadable { class: String, detail: String },
    Encrypted,
}

pub(crate) const CLASSES: [ErrorClass; 7] = [
    ErrorClass::Network,
    ErrorClass::Timeout,
    ErrorClass::RateLimited,
    ErrorClass::Decode,
    ErrorClass::Parse,
    ErrorClass::Io,
    ErrorClass::Other,
];

fn class_name(c: ErrorClass) -> &'static str {
    match c {
        ErrorClass::Network => "network",
        ErrorClass::Timeout => "timeout",
        ErrorClass::RateLimited => "rate-limited",
        ErrorClass::Decode => "decode",
        ErrorClass::Parse => "parse",
        ErrorClass::Io => "io",
        ErrorClass::Other => "other",
    }
}

impl From<Diagnostic> for Refusal {
    fn from(d: Diagnostic) -> Refusal {
        match d.kind {
            DiagnosticKind::PdfEncrypted { .. } => Refusal::Encrypted,
            DiagnosticKind::PdfUnreadable { class, .. } => Refusal::Unreadable {
                class: class_name(class).into(),
                detail: d.detail,
            },
            _ => Refusal::Unreadable {
                class: class_name(ErrorClass::Other).into(),
                detail: d.detail,
            },
        }
    }
}

impl Refusal {
    /// `None` for a class this build does not know, which only a stranger to the build sends.
    pub fn diagnostic(self, path: &Path) -> Option<Diagnostic> {
        Some(match self {
            Refusal::Encrypted => Diagnostic::pdf_encrypted(path.to_path_buf()),
            Refusal::Unreadable { class, detail } => {
                let class = CLASSES.into_iter().find(|c| class_name(*c) == class)?;
                Diagnostic::pdf_unreadable(path.to_path_buf(), class, detail)
            }
        })
    }
}

/// What [`Read::Identity`] answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Identity {
    pub info: Info,
    pub evidence: Evidence,
}

impl From<(PdfInfo, PdfEvidence)> for Identity {
    fn from((info, evidence): (PdfInfo, PdfEvidence)) -> Identity {
        Identity {
            info: info.into(),
            evidence: evidence.into(),
        }
    }
}

impl Identity {
    /// `None` where the evidence holds what this build does not know.
    pub fn identity(self) -> Option<(PdfInfo, PdfEvidence)> {
        Some((self.info.into(), self.evidence.evidence()?))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Evidence {
    identifiers: Vec<Found>,
    titles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Found {
    scheme: String,
    value: String,
    found_in: String,
}

/// Every scheme a file's identifier is read as.
const SCHEMES: [&str; 3] = ["doi", "arxiv", "isbn"];

impl From<PdfEvidence> for Evidence {
    fn from(e: PdfEvidence) -> Evidence {
        let PdfEvidence {
            identifiers,
            titles,
        } = e;
        Evidence {
            identifiers: identifiers
                .into_iter()
                .map(|f| {
                    let FoundIdentifier {
                        scheme,
                        value,
                        found_in,
                    } = f;
                    Found {
                        scheme: scheme.into(),
                        value,
                        found_in: found_in.as_str().into(),
                    }
                })
                .collect(),
            titles,
        }
    }
}

impl Evidence {
    /// `None` where a scheme or place is one this build does not know.
    pub fn evidence(self) -> Option<PdfEvidence> {
        let Evidence {
            identifiers,
            titles,
        } = self;
        let identifiers = identifiers
            .into_iter()
            .map(|f| {
                Some(FoundIdentifier {
                    scheme: SCHEMES.into_iter().find(|s| *s == f.scheme)?,
                    value: f.value,
                    found_in: FoundIn::parse(&f.found_in)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(PdfEvidence {
            identifiers,
            titles,
        })
    }
}

/// Numbers travel as their bits, so a file's infinities and NaNs come back as they were read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Scan {
    annotations: Vec<Annotation>,
    unparsed: u64,
    truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Annotation {
    page: u32,
    page_label: Option<String>,
    kind: char,
    name: Option<String>,
    rect: Option<[u64; 4]>,
    quads: Vec<[u64; 8]>,
    contents: Option<String>,
    made_at: Option<String>,
    color: Option<String>,
    text: Option<String>,
}

const KINDS: [AnnotKind; 5] = [
    AnnotKind::Highlight,
    AnnotKind::Underline,
    AnnotKind::StrikeOut,
    AnnotKind::Text,
    AnnotKind::FreeText,
];

fn bits<const N: usize>(v: [f64; N]) -> [u64; N] {
    v.map(f64::to_bits)
}

fn floats<const N: usize>(v: [u64; N]) -> [f64; N] {
    v.map(f64::from_bits)
}

impl From<PdfScan> for Scan {
    fn from(s: PdfScan) -> Scan {
        let PdfScan {
            annotations,
            unparsed,
            truncated,
        } = s;
        Scan {
            annotations: annotations
                .into_iter()
                .map(|a| {
                    let PdfAnnotation {
                        page,
                        page_label,
                        kind,
                        name,
                        rect,
                        quads,
                        contents,
                        made_at,
                        color,
                        text,
                    } = a;
                    Annotation {
                        page,
                        page_label,
                        kind: kind.tag(),
                        name,
                        rect: rect.map(bits),
                        quads: quads.into_iter().map(bits).collect(),
                        contents,
                        made_at,
                        color,
                        text,
                    }
                })
                .collect(),
            unparsed: unparsed as u64,
            truncated,
        }
    }
}

impl Scan {
    /// `None` where a kind of mark is one this build does not know.
    pub fn scan(self) -> Option<PdfScan> {
        let Scan {
            annotations,
            unparsed,
            truncated,
        } = self;
        let annotations = annotations
            .into_iter()
            .map(|a| {
                Some(PdfAnnotation {
                    page: a.page,
                    page_label: a.page_label,
                    kind: KINDS.into_iter().find(|k| k.tag() == a.kind)?,
                    name: a.name,
                    rect: a.rect.map(floats),
                    quads: a.quads.into_iter().map(floats).collect(),
                    contents: a.contents,
                    made_at: a.made_at,
                    color: a.color,
                    text: a.text,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(PdfScan {
            annotations,
            unparsed: usize::try_from(unparsed).ok()?,
            truncated,
        })
    }
}
