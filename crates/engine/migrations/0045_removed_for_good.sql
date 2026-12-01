-- Removal for good: a book that has waited its 30 days in Recently deleted, or
-- that the reader asked to remove now, is deleted on every device. Its notes
-- stay notes with no book, and no file is deleted from disk. Everything here
-- but `books_gone` is this device's own and never syncs.

-- ---------------------------------------------------------------------------
-- `books_gone`: synced. One row for each book removed for good, written in the
-- transaction that removes it, before the book is deleted, so that a device
-- receiving the deletion can tell a removal for good from a fold of two books
-- into one.
--
-- * `book`: the book's id in sync, 32 lowercase hex digits.
-- * `at`: the removing device's clock when it removed the book.
--
-- Empty before this version: no book was removed for good.
-- ---------------------------------------------------------------------------
CREATE TABLE books_gone (
    book TEXT NOT NULL PRIMARY KEY,
    at   INTEGER NOT NULL
);

-- `books.held_isbn`: synced. An ISBN a book in Recently deleted keeps for the
-- reader without claiming it: work rescued from a book removed for good goes to
-- a new book that holds the old book's ISBN here, since as an ISBN it would
-- join that new book to one the reader added again with it. Restoring the book
-- makes it its ISBN again where no other book has it. NULL for every book
-- before.
ALTER TABLE books ADD COLUMN held_isbn TEXT;

-- `book_removals.now_asked`: 1 when the reader asked on this device to remove
-- the book for good now. It goes at the next removal, which follows a sync that
-- read the whole log, whatever is left of its 30 days. 0 for every book before.
ALTER TABLE book_removals ADD COLUMN now_asked INTEGER NOT NULL DEFAULT 0;

-- ---------------------------------------------------------------------------
-- `removal_notices`: what removals for good did that the reader should hear
-- of, kept until the reader dismisses them.
--
-- * `kind`: 'removed', this device removed the book for good; 'removed_elsewhere',
--   another device removed for good a book this device showed in the library
--   (a restore made here reached the server after the removal, or the removal
--   never reached this device before it went); 'moved', work written here that
--   the device removing the book never saw was moved to `book_id`, a new book
--   in Recently deleted.
-- * `title`, `authors`: the book as this device knew it.
-- * `book_id`: the new book of a 'moved' notice; NULL for the others, and once
--   that book is gone too.
-- * `at`: this device's clock for removals when it happened.
-- ---------------------------------------------------------------------------
CREATE TABLE removal_notices (
    id      INTEGER PRIMARY KEY,
    kind    TEXT NOT NULL CHECK (kind IN ('removed', 'removed_elsewhere', 'moved')),
    title   TEXT NOT NULL,
    authors TEXT NOT NULL DEFAULT '[]',
    book_id INTEGER REFERENCES books(id) ON DELETE SET NULL,
    at      INTEGER NOT NULL
);

-- `removal_purge`: one row while books removed for good here may still name
-- files in their synced file fields, which the sync kernel's purge clears once
-- the deletion has been collected, so that the server can let the files go.
CREATE TABLE removal_purge (
    id INTEGER PRIMARY KEY CHECK (id = 1)
);

-- ---------------------------------------------------------------------------
-- `book_files_left`: files of the content store (`book_files`) whose book was
-- removed for good, here or on another device. Their bytes stay on disk at
-- the address `sha256` and `format` give; this is what lists them. A row goes
-- when the reader removes the file. Empty before this version: no book was
-- removed for good with this record kept.
-- ---------------------------------------------------------------------------
CREATE TABLE book_files_left (
    sha256        TEXT PRIMARY KEY,
    format        TEXT NOT NULL,
    original_name TEXT,
    size          INTEGER NOT NULL,
    title         TEXT NOT NULL,
    left_at       INTEGER NOT NULL
);

CREATE TRIGGER book_files_left_behind BEFORE DELETE ON books
BEGIN
    INSERT OR IGNORE INTO book_files_left (sha256, format, original_name, size, title, left_at)
    SELECT sha256, format, original_name, size, OLD.title, unixepoch()
      FROM book_files WHERE book_id = OLD.id;
END;

-- A file a book records again is that book's, no longer left.
CREATE TRIGGER book_files_left_taken AFTER INSERT ON book_files
BEGIN
    DELETE FROM book_files_left WHERE sha256 = NEW.sha256;
END;
