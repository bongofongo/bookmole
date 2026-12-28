# Anchors

An anchor says where a passage sits in its file. Bookmole stores it in three columns of the
`highlights` table, `pos_kind`, `pos0` and `pos1`, next to `page`, `page_label` and `mark`. This
page says what they hold, for anyone reading the database or writing a tool that does.

## By kind

| `pos_kind` | `pos0` | `pos1` | `page` |
|---|---|---|---|
| `koreader_xpointer` | the KOReader xpointer of the first character | that of the last | the page KOReader showed, when it said |
| `koreader_page` | the first point of the passage, `page:x,y` or `page:x,y@turn` | the last point, in the same form | the page KOReader showed |
| `epub_cfi` | the EPUB CFI of the passage, a range or a point | unused | when the source said |
| `kindle_location` | the first Kindle location, in decimal | the last, when the source gave a range | when the source said |
| `pdf_rect` | `p{page}:{tag}:{numbers}`, below | unused | the page, counted from 1, as in `pos0` |

`page` is the page's place in the file, counted from 1. `page_label` is the page as the document
itself numbers it (`xiv`, `1234`), when the source said. `mark` says what kind of mark the source
made: `highlight`, `underline`, `strikeout`, `note` (a note pinned to a place, marking no words) or
`text` (words typed onto the page).

A row may hold a `pos_kind`, or a `pos0` form, that a later version of Bookmole added. An earlier
version keeps such a row and its `pos0` and `pos1` exactly as they are, and never rewrites them.

## KOReader page points

KOReader keeps a passage in a document it pages (PDF, DjVu) as two points. Each is the page,
counted from 1, and a point in the page's own units measured from the top left of the whole page
as drawn. Where KOReader wrote a turn other than 0, it follows after `@`: 90, 180 or 270 are
degrees an older KOReader drew the page turned by, and the point is in that turned page; 1 to 3
are the screen's rotation mode when KOReader took the PDF's own annotations in.

## PDF positions

A PDF position is `p{page}:{tag}:{numbers}`. The tag is one letter for the kind of mark (`h`
highlight, `u` underline, `s` strikeout, `t` a note, `f` text typed onto the page). The numbers
are the marked quadrilaterals, eight numbers each, or a single rectangle of four, all in PDF user
space: points as the file states them, before any cropping or rotation, with `y` growing upward.

To place a mark on the page as a reader shows it, apply the page's CropBox (cut to its MediaBox),
then its `/Rotate`, measure from the shown page's top-left corner and divide by its width and
height. Bookmole does this when it has the page's boxes; the stored row stays in user space.
