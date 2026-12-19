//! Where a passage sits in its file, read from the position columns every source writes. Rows are
//! read as stored and never rewritten. `docs/anchors.md` says the same for readers of the
//! database.
//!
//! What `pos0`, `pos1` and `page` hold, by `pos_kind`:
//!
//! - `koreader_xpointer`: `pos0` the KOReader (crengine) xpointer of the first character,
//!   `pos1` that of the last; `page` the page KOReader showed, when it said.
//! - `koreader_page`: `pos0` and `pos1` the first and last point of the passage in a document
//!   KOReader pages (PDF, DjVu), `page:x,y` or `page:x,y@turn`; see [`PagePoint`].
//! - `epub_cfi`: `pos0` the EPUB CFI of the passage (a range or a point), `pos1` unused; `page`
//!   when the source said.
//! - `kindle_location`: `pos0` the first Kindle location, `pos1` the last when the source gave a
//!   range, both decimal; `page` when the source said.
//! - `pdf_rect`: `pos0` `p{page}:{tag}:{numbers}`, the marked quadrilaterals (eight numbers each)
//!   or one rectangle (four), in PDF user space; `pos1` unused; `page` the 1-based page. The tag
//!   is one letter for the kind of mark, which the row's `mark` column also holds.
//! - any other word, or a form this build cannot read: kept as stored.
//!
//! A PDF position is in the file's own user space. [`Anchor::normalised`] places it on the page
//! as shown, after the page's CropBox and `/Rotate`, divided by the page's size, given the page's
//! boxes ([`PageBox`]).

use crate::highlight_origin::PosKind;

/// One rectangle on a PDF page, in its [`PdfFrame`]'s unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfRect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl PdfRect {
    /// The rectangle with its corners ordered.
    pub fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> PdfRect {
        PdfRect {
            x0: x0.min(x1),
            y0: y0.min(y1),
            x1: x0.max(x1),
            y1: y0.max(y1),
        }
    }
}

/// What a PDF position's numbers are measured in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfFrame {
    /// The page as shown, `0..=1`, from the top left.
    Page,
    /// PDF user-space points, from the bottom left, as the file states them.
    UserSpace,
}

impl PdfFrame {
    /// Its word: `page` or `pdf`.
    pub fn as_str(self) -> &'static str {
        match self {
            PdfFrame::Page => "page",
            PdfFrame::UserSpace => "pdf",
        }
    }
}

/// A PDF page's boxes, as far as they decide where marks fall on the page as shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageBox {
    /// The CropBox within the MediaBox, in user space, corners ordered.
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    /// `/Rotate`, clockwise: 0, 90, 180 or 270.
    pub rotate: u16,
}

impl PageBox {
    /// The visible box from a MediaBox and an optional CropBox, `/Rotate` taken to a multiple of
    /// 90 in `0..360`. `None` for an empty or non-finite box.
    pub fn new(media: [f64; 4], crop: Option<[f64; 4]>, rotate: i64) -> Option<PageBox> {
        let order = |b: [f64; 4]| {
            [
                b[0].min(b[2]),
                b[1].min(b[3]),
                b[0].max(b[2]),
                b[1].max(b[3]),
            ]
        };
        let m = order(media);
        let b = match crop.map(order) {
            Some(c) => [
                m[0].max(c[0]),
                m[1].max(c[1]),
                m[2].min(c[2]),
                m[3].min(c[3]),
            ],
            None => m,
        };
        let b = if b[2] > b[0] && b[3] > b[1] { b } else { m };
        if !b.iter().all(|n| n.is_finite()) || b[2] <= b[0] || b[3] <= b[1] {
            return None;
        }
        let rotate = u16::try_from(rotate.rem_euclid(360) / 90 * 90).ok()?;
        Some(PageBox {
            x0: b[0],
            y0: b[1],
            x1: b[2],
            y1: b[3],
            rotate,
        })
    }

    /// Width and height of the page as shown.
    pub fn shown_size(&self) -> (f64, f64) {
        let (w, h) = (self.x1 - self.x0, self.y1 - self.y0);
        if self.rotate % 180 == 90 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// A user-space rectangle on the page as shown, `0..=1` from the top left.
    pub fn from_user_space(&self, r: &PdfRect) -> PdfRect {
        let (w, h) = (self.x1 - self.x0, self.y1 - self.y0);
        let unrotated = |x: f64, y: f64| ((x - self.x0) / w, (self.y1 - y) / h);
        let shown = |(u, v): (f64, f64)| match self.rotate {
            90 => (1.0 - v, u),
            180 => (1.0 - u, 1.0 - v),
            270 => (v, 1.0 - u),
            _ => (u, v),
        };
        let a = shown(unrotated(r.x0, r.y0));
        let b = shown(unrotated(r.x1, r.y1));
        clamp01(PdfRect::new(a.0, a.1, b.0, b.1))
    }
}

/// Marks reach a little past the page's edge; the page frame holds the page.
fn clamp01(r: PdfRect) -> PdfRect {
    let c = |n: f64| n.clamp(0.0, 1.0);
    PdfRect::new(c(r.x0), c(r.y0), c(r.x1), c(r.y1))
}

/// A point in a document KOReader pages, as KOReader keeps it: the page from 1, a point in the
/// page's own units from the top left of the whole page as drawn, and the turn KOReader wrote
/// beside it where it wrote one other than 0, kept as written (degrees from older KOReader, or
/// the screen's rotation mode, 1 to 3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PagePoint {
    pub page: u32,
    pub x: f64,
    pub y: f64,
    pub turn: Option<i64>,
}

impl PagePoint {
    /// `page:x,y` or `page:x,y@turn`; `None` for anything else.
    pub fn parse(text: &str) -> Option<PagePoint> {
        if !crate::koreader::is_page_point(text) {
            return None;
        }
        let (point, turn) = match text.split_once('@') {
            Some((point, turn)) => (point, Some(turn.parse().ok()?)),
            None => (text, None),
        };
        let (page, xy) = point.split_once(':')?;
        let (x, y) = xy.split_once(',')?;
        Some(PagePoint {
            page: page.parse().ok()?,
            x: x.parse().ok()?,
            y: y.parse().ok()?,
            turn,
        })
    }
}

/// Where a passage sits, by the kind of position its source keeps.
#[derive(Debug, Clone, PartialEq)]
pub enum Anchor {
    KoreaderXpointer {
        start: String,
        end: Option<String>,
    },
    KoreaderPage {
        start: PagePoint,
        end: Option<PagePoint>,
    },
    EpubCfi {
        cfi: String,
    },
    KindleLocation {
        start: u64,
        end: Option<u64>,
    },
    Pdf {
        /// 1-based.
        page: u32,
        frame: PdfFrame,
        rects: Vec<PdfRect>,
    },
    /// A kind this build does not know, or a stored form it cannot read: kept as stored.
    Unknown {
        kind: Option<String>,
        pos0: Option<String>,
        pos1: Option<String>,
    },
}

/// Rectangles one PDF position is read with at most; past it the rest are left out.
pub const MAX_PDF_RECTS: usize = 256;

impl Anchor {
    /// Reads a row's position columns, from every form they may hold. `None` for a row with no
    /// position.
    pub fn from_row(
        pos_kind: Option<&PosKind>,
        pos0: Option<&str>,
        pos1: Option<&str>,
    ) -> Option<Anchor> {
        let unknown = || Anchor::Unknown {
            kind: pos_kind.map(|k| k.as_str().to_string()),
            pos0: pos0.map(str::to_string),
            pos1: pos1.map(str::to_string),
        };
        let Some(kind) = pos_kind else {
            return (pos0.is_some() || pos1.is_some()).then(unknown);
        };
        let Some(start) = pos0 else {
            return Some(unknown());
        };
        Some(match kind {
            PosKind::KoreaderXpointer => Anchor::KoreaderXpointer {
                start: start.to_string(),
                end: pos1.map(str::to_string),
            },
            PosKind::KoreaderPage => match (PagePoint::parse(start), pos1.map(PagePoint::parse)) {
                (Some(start), None) => Anchor::KoreaderPage { start, end: None },
                (Some(start), Some(Some(end))) => Anchor::KoreaderPage {
                    start,
                    end: Some(end),
                },
                _ => unknown(),
            },
            PosKind::EpubCfi => Anchor::EpubCfi {
                cfi: start.to_string(),
            },
            PosKind::KindleLocation => {
                match (start.trim().parse(), pos1.map(|e| e.trim().parse())) {
                    (Ok(start), None) => Anchor::KindleLocation { start, end: None },
                    (Ok(start), Some(Ok(end))) => Anchor::KindleLocation {
                        start,
                        end: Some(end),
                    },
                    _ => unknown(),
                }
            }
            PosKind::PdfRect => parse_pdf_place(start).unwrap_or_else(unknown),
            PosKind::Unknown(_) => unknown(),
        })
    }

    /// The page the anchor names, for a kind whose position holds one.
    pub fn page(&self) -> Option<u32> {
        match self {
            Anchor::Pdf { page, .. } => Some(*page),
            Anchor::KoreaderPage { start, .. } => Some(start.page),
            _ => None,
        }
    }

    /// A PDF position in user space placed on the page as shown and divided by the page's size;
    /// any other anchor as it is.
    pub fn normalised(self, page_box: Option<&PageBox>) -> Anchor {
        match (self, page_box) {
            (
                Anchor::Pdf {
                    page,
                    frame: PdfFrame::UserSpace,
                    rects,
                },
                Some(b),
            ) => Anchor::Pdf {
                page,
                frame: PdfFrame::Page,
                rects: rects.iter().map(|r| b.from_user_space(r)).collect(),
            },
            (other, _) => other,
        }
    }
}

/// `p{page}:{tag}:{numbers}`, as Preview and Zotero write it.
fn parse_pdf_place(text: &str) -> Option<Anchor> {
    let mut parts = text.splitn(3, ':');
    let page: u32 = parts.next()?.strip_prefix('p')?.parse().ok()?;
    if !matches!(parts.next()?, "h" | "u" | "s" | "t" | "f") {
        return None;
    }
    let numbers: Vec<f64> = parts
        .next()?
        .split(',')
        .filter(|n| !n.is_empty())
        .map(str::parse::<f64>)
        .collect::<Result<_, _>>()
        .ok()?;
    if !numbers.iter().all(|n| n.is_finite()) {
        return None;
    }
    let min = |v: &[f64]| v.iter().copied().fold(f64::INFINITY, f64::min);
    let max = |v: &[f64]| v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let rects = match numbers.len() {
        0 => Vec::new(),
        4 => vec![PdfRect::new(numbers[0], numbers[1], numbers[2], numbers[3])],
        n if n % 8 == 0 => numbers
            .chunks_exact(8)
            .take(MAX_PDF_RECTS)
            .map(|q| {
                let xs = [q[0], q[2], q[4], q[6]];
                let ys = [q[1], q[3], q[5], q[7]];
                PdfRect::new(min(&xs), min(&ys), max(&xs), max(&ys))
            })
            .collect(),
        _ => return None,
    };
    Some(Anchor::Pdf {
        page,
        frame: PdfFrame::UserSpace,
        rects,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_pdf_place_reads_as_user_space_and_normalises_on_the_page() {
        let read = Anchor::from_row(
            Some(&PosKind::PdfRect),
            Some("p1:h:144,712,208.8,712,144,697,208.8,697"),
            None,
        );
        assert_eq!(
            read,
            Some(Anchor::Pdf {
                page: 1,
                frame: PdfFrame::UserSpace,
                rects: vec![PdfRect::new(144.0, 697.0, 208.8, 712.0)],
            })
        );
        let sticky =
            Anchor::from_row(Some(&PosKind::PdfRect), Some("p2:t:300,600,320,620"), None).unwrap();
        assert_eq!(sticky.page(), Some(2));
        let b = PageBox::new([0.0, 0.0, 612.0, 792.0], None, 0).unwrap();
        let Anchor::Pdf { rects, frame, .. } = read.unwrap().normalised(Some(&b)) else {
            unreachable!()
        };
        assert_eq!(frame, PdfFrame::Page);
        let r = rects[0];
        assert!((r.x0 - 144.0 / 612.0).abs() < 1e-9 && (r.y0 - 80.0 / 792.0).abs() < 1e-9);
    }

    #[test]
    fn crop_and_rotation_place_a_mark_on_the_page_as_shown() {
        // A mark in the top-left quarter of an unrotated, uncropped page.
        let mark = PdfRect::new(0.0, 396.0, 306.0, 792.0);
        let at = |rotate| {
            PageBox::new([0.0, 0.0, 612.0, 792.0], None, rotate)
                .unwrap()
                .from_user_space(&mark)
        };
        assert_eq!(at(0), PdfRect::new(0.0, 0.0, 0.5, 0.5));
        assert_eq!(at(90), PdfRect::new(0.5, 0.0, 1.0, 0.5));
        assert_eq!(at(180), PdfRect::new(0.5, 0.5, 1.0, 1.0));
        assert_eq!(at(270), PdfRect::new(0.0, 0.5, 0.5, 1.0));
        assert_eq!(at(-90), at(270));
        // Cropped to the top half: the mark is the left half of what shows.
        let cropped = PageBox::new(
            [0.0, 0.0, 612.0, 792.0],
            Some([0.0, 396.0, 612.0, 792.0]),
            0,
        )
        .unwrap();
        assert_eq!(
            cropped.from_user_space(&mark),
            PdfRect::new(0.0, 0.0, 0.5, 1.0)
        );
        assert_eq!(cropped.shown_size(), (612.0, 396.0));
        // A CropBox that reaches past the MediaBox is cut to it; one outside it is ignored.
        let wide = PageBox::new(
            [0.0, 0.0, 612.0, 792.0],
            Some([-50.0, -50.0, 700.0, 900.0]),
            0,
        );
        assert_eq!(wide.unwrap().shown_size(), (612.0, 792.0));
        let outside = PageBox::new([0.0, 0.0, 612.0, 792.0], Some([700.0, 0.0, 800.0, 10.0]), 0);
        assert_eq!(outside.unwrap().shown_size(), (612.0, 792.0));
        assert_eq!(PageBox::new([0.0, 0.0, 0.0, 792.0], None, 0), None);
        let turned = PageBox::new([0.0, 0.0, 612.0, 792.0], None, 90).unwrap();
        assert_eq!(turned.shown_size(), (792.0, 612.0));
    }

    #[test]
    fn unreadable_forms_are_kept_as_stored() {
        for bad in [
            "p1:z:1,2,3,4",
            "p1:h:1,2,3",
            "p1:h:nan,0,1,1",
            "pdf;v=1;page=2;frame=page;r=0.1,0.2,0.3,0.4",
            "somewhere",
        ] {
            assert_eq!(
                Anchor::from_row(Some(&PosKind::PdfRect), Some(bad), None),
                Some(Anchor::Unknown {
                    kind: Some("pdf_rect".into()),
                    pos0: Some(bad.into()),
                    pos1: None
                }),
                "{bad}"
            );
        }
        let newer = Anchor::from_row(
            Some(&PosKind::Unknown("pdf_quad".into())),
            Some("q1"),
            Some("v2"),
        )
        .unwrap();
        assert_eq!(
            newer,
            Anchor::Unknown {
                kind: Some("pdf_quad".into()),
                pos0: Some("q1".into()),
                pos1: Some("v2".into())
            }
        );
        assert_eq!(Anchor::from_row(None, None, None), None);
        assert!(matches!(
            Anchor::from_row(Some(&PosKind::KoreaderPage), Some("3:1,2@45"), None),
            Some(Anchor::Unknown { .. })
        ));
    }

    #[test]
    fn every_other_kind_reads_as_its_sources_wrote_it() {
        assert_eq!(
            Anchor::from_row(
                Some(&PosKind::KoreaderXpointer),
                Some("/body/DocFragment[12]/body/p[3]/text().0"),
                Some("/body/DocFragment[12]/body/p[3]/text().41"),
            ),
            Some(Anchor::KoreaderXpointer {
                start: "/body/DocFragment[12]/body/p[3]/text().0".into(),
                end: Some("/body/DocFragment[12]/body/p[3]/text().41".into()),
            })
        );
        assert_eq!(
            Anchor::from_row(
                Some(&PosKind::KoreaderPage),
                Some("3:96.5,220"),
                Some("3:402,236.5@90"),
            ),
            Some(Anchor::KoreaderPage {
                start: PagePoint {
                    page: 3,
                    x: 96.5,
                    y: 220.0,
                    turn: None
                },
                end: Some(PagePoint {
                    page: 3,
                    x: 402.0,
                    y: 236.5,
                    turn: Some(90)
                }),
            })
        );
        assert_eq!(
            Anchor::from_row(
                Some(&PosKind::EpubCfi),
                Some("epubcfi(/6/4!/4/2/1:0)"),
                None
            ),
            Some(Anchor::EpubCfi {
                cfi: "epubcfi(/6/4!/4/2/1:0)".into()
            })
        );
        assert_eq!(
            Anchor::from_row(Some(&PosKind::KindleLocation), Some("180"), Some("183")),
            Some(Anchor::KindleLocation {
                start: 180,
                end: Some(183)
            })
        );
        assert!(matches!(
            Anchor::from_row(Some(&PosKind::KindleLocation), Some("loc 9"), None),
            Some(Anchor::Unknown { .. })
        ));
    }

    proptest! {
        #[test]
        fn a_preview_place_reads_back_its_quads(
            page in 1u32..5000,
            quads in proptest::collection::vec((0u32..60_000, 0u32..80_000, 1u32..5_000, 1u32..2_000), 1..6),
            tag in prop_oneof![Just('h'), Just('u'), Just('s')],
        ) {
            let p = |n: u32| f64::from(n) / 100.0;
            let groups: Vec<[f64; 8]> = quads
                .iter()
                .map(|&(x, y, w, h)| {
                    let (x0, y0, x1, y1) = (p(x), p(y), p(x + w), p(y + h));
                    [x0, y1, x1, y1, x0, y0, x1, y0]
                })
                .collect();
            let slices: Vec<&[f64]> = groups.iter().map(|g| &g[..]).collect();
            let text = crate::preview::pdf_place(page, tag, &slices);
            let Some(Anchor::Pdf { page: read, frame, rects }) =
                Anchor::from_row(Some(&PosKind::PdfRect), Some(&text), None)
            else {
                return Err(TestCaseError::fail(text));
            };
            prop_assert_eq!(read, page);
            prop_assert_eq!(frame, PdfFrame::UserSpace);
            prop_assert_eq!(rects.len(), quads.len());
            for (r, &(x, y, w, h)) in rects.iter().zip(&quads) {
                let close = |a: f64, b: f64| (a - b).abs() < 0.006;
                prop_assert!(close(r.x0, p(x)) && close(r.y0, p(y)));
                prop_assert!(close(r.x1, p(x + w)) && close(r.y1, p(y + h)));
            }
        }

        #[test]
        fn normalising_stays_on_the_page(
            media in (0u32..1000, 0u32..1000, 1u32..2000, 1u32..2000),
            rotate in -720i64..720,
            r in (0u32..3000, 0u32..3000, 0u32..3000, 0u32..3000),
        ) {
            let (x, y, w, h) = media;
            let b = PageBox::new(
                [f64::from(x), f64::from(y), f64::from(x + w), f64::from(y + h)],
                None,
                rotate,
            )
            .unwrap();
            prop_assert!(b.rotate.is_multiple_of(90) && b.rotate < 360);
            let r = PdfRect::new(f64::from(r.0), f64::from(r.1), f64::from(r.2), f64::from(r.3));
            let n = b.from_user_space(&r);
            for v in [n.x0, n.y0, n.x1, n.y1] {
                prop_assert!((0.0..=1.0).contains(&v));
            }
            prop_assert!(n.x0 <= n.x1 && n.y0 <= n.y1);
        }

        #[test]
        fn no_stored_text_panics(text in "\\PC{0,80}") {
            for kind in [
                PosKind::PdfRect,
                PosKind::KindleLocation,
                PosKind::KoreaderXpointer,
                PosKind::KoreaderPage,
            ] {
                let _ = Anchor::from_row(Some(&kind), Some(&text), Some(&text));
            }
        }
    }
}
