//! One passage read whole: what a reference to it opens.

use crate::anchor::Anchor;
use crate::book::Book;
use crate::highlight_origin::HighlightMark;
use crate::refs::Ref;

/// A passage with its item and where it sits. `text`, `annotation` and `origin_note` are the
/// reader's own: never log them.
#[derive(Debug, Clone)]
pub struct Passage {
    pub id: i64,
    /// Its reference, if anything has asked for one; reading a passage never makes one.
    pub reference: Option<Ref>,
    /// `None` only for a passage whose item was removed while it was read.
    pub book: Option<Book>,
    pub text: String,
    pub page: Option<i64>,
    /// The page as the document numbers it, where the source said.
    pub page_label: Option<String>,
    pub chapter: Option<String>,
    pub anchor: Option<Anchor>,
    /// What kind of mark the source made; `None` where it did not say, or said in a word this
    /// build does not know.
    pub mark: Option<HighlightMark>,
    /// The stored origin word, which may be one a newer build wrote.
    pub origin: String,
    pub colour: Option<String>,
    pub annotation: Option<String>,
    pub origin_note: Option<String>,
    /// Unix seconds: the source's own stamp, else when Bookmole stored it. A stamp with no zone is
    /// the reader's clock read as if in UTC.
    pub marked_at: i64,
}
