-- ---------------------------------------------------------------------------
-- `item_reader_values`: synced. What the reader said of an item's details and
-- of its kind, kept apart from what providers and files say (`item_fields`,
-- `books.kind`), so the two never compete in sync: reader acts order among
-- reader acts, provider writes among provider writes. An item shows the
-- reader's say where there is one, else the providers'.
--
-- * `field`: a detail's name (a CSL variable: `volume`, `page`, ...), or
--   `kind` for what the item is. No detail is named `kind`.
-- * `value`: the reader's value; '' where the reader cleared it, so the item
--   shows none; NULL where the reader gave it back to the providers. A
--   clearing and a giving back are rows, not deletions: sync orders them
--   against an edit made elsewhere only as writes to the same row.
-- * `set_at`: when the reader acted, in Unix milliseconds, and always later
--   than every act on the same field of any item that the device holding it
--   held then. When two books are made one, the later act on each field is
--   kept.
--
-- Back-filled from what the reader said before this table, which was written
-- over the providers' values: each `item_fields` row whose source is `user`,
-- and each book whose `kind` the reader owned (a `field_provenance` row for
-- `kind` whose source is `user`), with '' for a kind the reader cleared.
-- `fetched_at` was when the reader acted, in seconds. Those rows stay where
-- they are, and what reads the providers' values passes over them, so a
-- provider writes those fields again.
--
-- Every device back-fills from its own rows. Devices that had not synced
-- before upgrading may have held different values, and then any one of them
-- may be kept; sync every device before upgrading.
-- ---------------------------------------------------------------------------
CREATE TABLE item_reader_values (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    field   TEXT NOT NULL,
    value   TEXT,
    set_at  INTEGER NOT NULL,
    PRIMARY KEY (book_id, field)
);

CREATE INDEX idx_item_reader_values_field_set_at
    ON item_reader_values(field, set_at);

CREATE INDEX idx_item_reader_values_citation_key
    ON item_reader_values(value COLLATE NOCASE)
 WHERE field = 'citation-key';

INSERT INTO item_reader_values (book_id, field, value, set_at)
SELECT book_id, field, value, fetched_at * 1000
  FROM item_fields
 WHERE source = 'user' AND field != 'kind';

INSERT INTO item_reader_values (book_id, field, value, set_at)
SELECT p.book_id, 'kind', COALESCE(b.kind, ''), p.fetched_at * 1000
  FROM field_provenance p
  JOIN books b ON b.id = p.book_id
 WHERE p.field = 'kind' AND p.source = 'user';
