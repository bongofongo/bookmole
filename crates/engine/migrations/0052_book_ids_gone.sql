-- Book ids that have gone, and dates books have had, so that a record saved
-- by id can be told from a record of a book that held the same id before, and
-- can find the book it became.

-- ---------------------------------------------------------------------------
-- `book_ids_gone`: this device's own; never synced. Each id a row of `books`
-- here has lost, with the `created_at` the book had when it went: removed for
-- good, folded into another book here or on another device, or deleted by a
-- sync. `books.id` has no AUTOINCREMENT, so once the book holding the highest
-- id goes, the next book takes that id; a client still holding a record of
-- the book that went must not write into the one that took its id. Each date
-- a row of `books` has had before another was written over it (a fold gives
-- the book kept the earlier date), so that a record read before finds it.
--
-- * `id`: the `books.id`.
-- * `created_at`: the book's `books.created_at` when it went, or the date
--   written over.
-- * `gid`: for a going, the sync id of the book, where a sync removed the row
--   or a fold was declared to sync; through it a record of the book finds the
--   row that holds it now, when sync joined it to another. NULL where the row
--   went otherwise, until the sync step that removed it ends, and for a date
--   written over.
-- * `redated`: 1 where the row stayed and only its date changed.
--
-- Rows are in the order of what they record, by rowid: the book holding an id
-- from one going to the next is one book. Empty before this version: what
-- happened earlier is not known.
-- ---------------------------------------------------------------------------
CREATE TABLE book_ids_gone (
    id         INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    gid        BLOB,
    redated    INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX book_ids_gone_id ON book_ids_gone (id);

CREATE TRIGGER book_ids_gone_ad AFTER DELETE ON books BEGIN
    INSERT INTO book_ids_gone (id, created_at) VALUES (old.id, old.created_at);
END;

CREATE TRIGGER book_ids_gone_au AFTER UPDATE OF created_at ON books
WHEN new.created_at IS NOT old.created_at BEGIN
    INSERT INTO book_ids_gone (id, created_at, redated) VALUES (old.id, old.created_at, 1);
END;
