-- Covers no provider can give back travel between a reader's devices: one the
-- reader chose, one taken from a book's own file, one copied from calibre.
-- A cover downloaded from `cover_url` does not: every device can download it
-- again from the same address.
--
-- `books.cover_file` is the cover's reference as the sync kernel writes it: one
-- format byte (1), the SHA-256 of the image, then its size in bytes as an
-- unsigned LEB128 integer. It syncs, and every device fetches the image it
-- names without being asked. `cover_path` stays this device's own: the file
-- here that holds those bytes, once they are here.
--
-- NULL means the book's cover, if it has one, is what `cover_url` gives, or a
-- cover this device held before this version and has not yet named (see
-- `cover_backfill`). It is never back-filled here: a reference needs the
-- image's bytes, which SQL cannot read.
ALTER TABLE books ADD COLUMN cover_file BLOB;

-- ---------------------------------------------------------------------------
-- `cover_backfill`: books whose cover this device held before covers synced,
-- from a file rather than downloaded from `cover_url`, and whose
-- `cover_file` is still to be written from that file. The engine works
-- through it once this device has read what other devices sent, so that a
-- cover another device named first is never replaced by an older one held
-- here; a row goes once its book is looked at. Never synced.
-- ---------------------------------------------------------------------------
CREATE TABLE cover_backfill (
    book_id INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE
);

INSERT INTO cover_backfill (book_id)
SELECT id FROM books
 WHERE cover_path IS NOT NULL
   AND cover_path NOT LIKE 'url-%'
   AND cover_path NOT LIKE '%/url-%'
   AND cover_path NOT LIKE '%\url-%';

-- ---------------------------------------------------------------------------
-- `declined_covers`: covers another device named that this device refused,
-- by the SHA-256 of their bytes: larger than a cover may be, refused before
-- any byte is fetched, or bytes that are not an image within the limits,
-- thrown away on arrival. A content never changes, so a refusal stands. Never
-- synced; such a cover is never shown here.
-- ---------------------------------------------------------------------------
CREATE TABLE declined_covers (
    sha256      BLOB PRIMARY KEY,
    declined_at INTEGER NOT NULL
);

-- Books are found by the cover they name when its bytes arrive.
CREATE INDEX idx_books_cover_file ON books(cover_file) WHERE cover_file IS NOT NULL;
