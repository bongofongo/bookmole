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
-- Back-filled `book` only where the row itself says so: it carries an ISBN,
-- or an EPUB file is held for it. A row with neither (a title alone, a PDF)
-- may be a paper, a report or a book, and stays NULL rather than guessed.
-- ---------------------------------------------------------------------------
ALTER TABLE books ADD COLUMN kind TEXT;

UPDATE books SET kind = 'book'
 WHERE isbn_10 IS NOT NULL
    OR isbn_13 IS NOT NULL
    OR EXISTS (SELECT 1 FROM book_files f
                WHERE f.book_id = books.id AND f.format = 'epub');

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
