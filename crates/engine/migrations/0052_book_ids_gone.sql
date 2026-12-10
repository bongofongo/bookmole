-- Book ids that have gone, so that a record saved by id can be told from a
-- record of a book that held the same id before, and can find the book it
-- became.

-- ---------------------------------------------------------------------------
-- `book_ids_gone`: this device's own; never synced. Each id a row of `books`
-- here has lost, with the `created_at` the book had when it went: removed for
-- good, folded into another book here or on another device, or deleted by a
-- sync. `books.id` has no AUTOINCREMENT, so once the book holding the highest
-- id goes, the next book takes that id; a client still holding a record of
-- the book that went must not write into the one that took its id.
--
-- * `id`: the `books.id` that went.
-- * `created_at`: that book's `books.created_at` when it went.
-- * `gid`: the sync id of the book, where a sync removed the row or a fold
--   was declared to sync; through it a record of the book finds the row that
--   holds it now, when sync joined it to another. NULL where the row went
--   otherwise, and until the sync step that removed it ends.
--
-- The latest going of an id is its row with the greatest rowid. Empty before
-- this version: ids that went earlier are not known.
-- ---------------------------------------------------------------------------
CREATE TABLE book_ids_gone (
    id         INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    gid        BLOB,
    UNIQUE (id, created_at)
);

CREATE TRIGGER book_ids_gone_ad AFTER DELETE ON books BEGIN
    INSERT OR REPLACE INTO book_ids_gone (id, created_at) VALUES (old.id, old.created_at);
END;
