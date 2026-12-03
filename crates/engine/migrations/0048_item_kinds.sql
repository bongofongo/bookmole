-- Items that are not books: a kind for every item, identifiers other than an
-- ISBN, and the bibliographic details a paper or a chapter has and a book
-- lacks. `books` keeps its name; its rows are items of any kind.
--
-- No CHECK constraint on any vocabulary column here (`kind`, `scheme`,
-- `field`, `source`, `provider`): each vocabulary is written by the engine,
-- which is the constraint that holds, and a newer build may write a word an
-- older one does not know, which the older one must keep, not refuse.

-- ---------------------------------------------------------------------------
-- `books.kind`: synced. What the item is (`book`, `paper`, `chapter`, ...),
-- lowercase. NULL means not known: nothing has said what the item is.
--
-- Back-filled `book` only where the row carries an ISBN. Every other row (a
-- title alone, a PDF, an EPUB) may be a paper, a report or a book, and stays
-- NULL rather than guessed. Only synced columns decide it, so every device
-- back-fills a book alike: which files a device holds is its own.
-- ---------------------------------------------------------------------------
ALTER TABLE books ADD COLUMN kind TEXT;

UPDATE books SET kind = 'book'
 WHERE isbn_10 IS NOT NULL
    OR isbn_13 IS NOT NULL;

-- ---------------------------------------------------------------------------
-- `item_identifiers`: synced. An identifier of an item other than its ISBN,
-- which stays in `books.isbn_10` and `books.isbn_13`.
--
-- * `scheme`: the identifier's scheme as the engine names it (`doi`,
--   `arxiv`).
-- * `value`: the identifier normalised by its scheme, so one identifier is
--   one value however it was written.
-- * `source`: who said the item has it (`user`, a provider, a file).
-- * `created_at`: unix seconds.
--
-- The same identifier on two items is allowed, so the index on it is not
-- unique: two devices can each give it to their own item before they sync,
-- and both rows must arrive. The engine then makes the two items one.
-- ---------------------------------------------------------------------------
CREATE TABLE item_identifiers (
    book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    scheme     TEXT NOT NULL,
    value      TEXT NOT NULL,
    source     TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (book_id, scheme, value)
);
CREATE INDEX idx_item_identifiers_value ON item_identifiers(scheme, value);

-- ---------------------------------------------------------------------------
-- `item_fields`: synced. One bibliographic detail of an item, named by its
-- CSL variable (`container-title`, `volume`, `issue`, `page`, `editor`, ...).
--
-- * `value`: plain text, or CSL-JSON text for a list of names.
-- * `source`: who supplied it; a `user` value is never overwritten by a
--   provider.
-- * `fetched_at`: unix seconds.
-- ---------------------------------------------------------------------------
CREATE TABLE item_fields (
    book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    field      TEXT NOT NULL,
    value      TEXT NOT NULL,
    source     TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY (book_id, field)
);

-- ---------------------------------------------------------------------------
-- `item_suggestions`: not synced. A record a provider offered for an item,
-- kept on this device until the reader takes it or dismisses it.
--
-- * `provider`: which provider offered it.
-- * `key`: the record's identity at that provider, so the same offer made
--   again is one row.
-- * `record`: the record, as JSON the engine writes.
-- * `found_at`, `dismissed_at`: unix seconds; `dismissed_at` NULL while the
--   offer stands.
-- ---------------------------------------------------------------------------
CREATE TABLE item_suggestions (
    id           INTEGER PRIMARY KEY,
    book_id      INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    provider     TEXT NOT NULL,
    key          TEXT NOT NULL,
    record       TEXT NOT NULL,
    found_at     INTEGER NOT NULL,
    dismissed_at INTEGER,
    UNIQUE (book_id, provider, key)
);

-- ---------------------------------------------------------------------------
-- Telling a removal made without knowing of a fold from one made knowing of
-- every fold, so that a fold another device made, which kept the book in the
-- library, is never hidden by a removal that did not know of it.
--
-- * `book_folds`: synced. One row per fold of two books into one (a reader's,
--   or two items found to be one): `mark`, a random token. When two books
--   become one, their rows become the one book's.
-- * `books.removal_token`: synced. A random token naming the removal that put
--   the book in Recently deleted, written with `removed_at`.
-- * `book_removal_knew`: synced. The folds each removal knew of: one row per
--   fold mark the book held on the device that removed it, at that moment.
--
-- A book in Recently deleted holding a fold mark that its removal
-- (`removal_token`) did not know is brought back. NULL `removal_token`: no
-- removal under these rules, which knew of no fold. No back-fill: no book has
-- been folded under these rules yet.
-- ---------------------------------------------------------------------------
ALTER TABLE books ADD COLUMN removal_token TEXT;

CREATE TABLE book_folds (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    mark    TEXT NOT NULL,
    PRIMARY KEY (book_id, mark)
);

CREATE TABLE book_removal_knew (
    book_id       INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    removal_token TEXT NOT NULL,
    mark          TEXT NOT NULL,
    PRIMARY KEY (book_id, removal_token, mark)
);

-- ---------------------------------------------------------------------------
-- `item_join_cursor`: not synced. Where the last pass making items one stopped,
-- as the identifier (`scheme`, `value`) it tried last, so the next pass starts
-- after it and every shared identifier is tried in turn. At most one row.
-- ---------------------------------------------------------------------------
CREATE TABLE item_join_cursor (
    id     INTEGER PRIMARY KEY CHECK (id = 1),
    scheme TEXT NOT NULL,
    value  TEXT NOT NULL
);
