-- Covers no provider can give back travel between a reader's devices. A cover
-- downloaded from `cover_url` does not: every device can download it again
-- from the same address.
--
-- Two references, each in the form the sync kernel writes: one format byte
-- (1), the SHA-256 of the image, then its size in bytes as an unsigned LEB128
-- integer. Both sync, and every device fetches the images they name without
-- being asked.
--
-- * `reader_cover`: the cover the reader chose for the book. Only the reader
--   writes it; no import or provider does.
-- * `file_cover`: the cover taken from the book's own file or copied from
--   calibre.
--
-- A device shows the reader's cover if one is named, else the file's, else
-- the one `cover_url` gives. `cover_path` stays this device's own: the file
-- here that holds the shown cover's bytes, once they are here.
--
-- NULL in both means the book's cover, if it has one, is what `cover_url`
-- gives, or one this device held before this version and has not yet named
-- (see `cover_backfill`). Neither is back-filled here: a reference needs the
-- image's bytes, which SQL cannot read.
ALTER TABLE books ADD COLUMN reader_cover BLOB;
ALTER TABLE books ADD COLUMN file_cover BLOB;

-- ---------------------------------------------------------------------------
-- `cover_backfill`: books whose cover this device held before covers synced
-- and whose recorded origin says no provider gives it back: the book's file
-- or calibre (`kind` 'file') or the reader (`kind` 'reader'). A cover with no
-- recorded origin, or a provider's, stays this device's own: before this
-- version a cover downloaded from its URL was named like one from a file.
-- The engine names each once this device has read what other devices sent,
-- so that a cover named elsewhere first is never replaced by an older one
-- held here; a row goes once its book is looked at. Never synced.
-- ---------------------------------------------------------------------------
CREATE TABLE cover_backfill (
    book_id INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
    kind    TEXT NOT NULL CHECK (kind IN ('file', 'reader'))
);

INSERT INTO cover_backfill (book_id, kind)
SELECT b.id, CASE p.source WHEN 'user' THEN 'reader' ELSE 'file' END
  FROM books b
  JOIN field_provenance p ON p.book_id = b.id AND p.field = 'cover_path'
 WHERE b.cover_path IS NOT NULL
   AND p.source IN ('epub', 'calibre', 'user')
   AND b.cover_path NOT LIKE 'url-%'
   AND b.cover_path NOT LIKE '%/url-%'
   AND b.cover_path NOT LIKE '%\url-%';

-- ---------------------------------------------------------------------------
-- `declined_covers`: covers another device named that this device refused,
-- by the SHA-256 of their bytes: larger than a cover may be, refused before
-- any byte is fetched, or bytes that are not an image within the limits,
-- thrown away on arrival. A content never changes, so a refusal stands while
-- a book names it, and goes once none does. `reported` is 1 once a sync has
-- said so. Never synced; such a cover is never shown here.
-- ---------------------------------------------------------------------------
CREATE TABLE declined_covers (
    sha256      BLOB PRIMARY KEY,
    declined_at INTEGER NOT NULL,
    reported    INTEGER NOT NULL DEFAULT 0
);

-- Books are found by the covers they name when their bytes arrive.
CREATE INDEX idx_books_reader_cover ON books(reader_cover) WHERE reader_cover IS NOT NULL;
CREATE INDEX idx_books_file_cover ON books(file_cover) WHERE file_cover IS NOT NULL;
