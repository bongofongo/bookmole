-- ---------------------------------------------------------------------------
-- `item_candidates`: not synced. An identifier a file added to the library
-- names (a DOI, an arXiv id, an ISBN in its text) that no provider has yet
-- answered about, because none could be reached when the file was added.
-- Kept on this device, which read the file, until a provider answers; then
-- the row goes, whatever the answer was.
--
-- Until a provider's record for it is found to be the file's (its title is
-- one the file states), it is not taken as the item's identifier: in
-- `item_identifiers` it would make this item one with any other that holds
-- it, and a paper's pages name the DOIs of the works it cites.
--
-- * `scheme`, `value`: as `item_identifiers` holds them, or `isbn` and an
--   ISBN as `books` holds it.
-- * `found_in`: where in the file it was read (`xmp`, `info`, `arxiv-stamp`,
--   `first-page`, `copyright-page`, `epub`).
-- * `titles`: the titles the same file states, as a JSON array of text, that
--   a later answer is checked against.
-- * `tried_at`: unix seconds of the last time a provider was asked; NULL
--   when none has been yet.
-- ---------------------------------------------------------------------------
CREATE TABLE item_candidates (
    book_id  INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    scheme   TEXT NOT NULL,
    value    TEXT NOT NULL,
    found_in TEXT NOT NULL,
    titles   TEXT NOT NULL,
    tried_at INTEGER,
    PRIMARY KEY (book_id, scheme, value)
);
