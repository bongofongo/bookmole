-- Book ids that have gone, so that a record saved by id can be told from a
-- record of a book that held the same id before.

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
--
-- Empty before this version: ids that went earlier are not known.
-- ---------------------------------------------------------------------------
CREATE TABLE book_ids_gone (
    id         INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (id, created_at)
) WITHOUT ROWID;

CREATE TRIGGER book_ids_gone_ad AFTER DELETE ON books BEGIN
    INSERT OR IGNORE INTO book_ids_gone (id, created_at) VALUES (old.id, old.created_at);
END;
