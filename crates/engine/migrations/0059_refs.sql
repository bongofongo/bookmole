-- ---------------------------------------------------------------------------
-- Permanent references: synced. A reference names an item, a passage, a note
-- or a list on every device and for good, as `bookmole://<kind>/<ref>`. It is
-- what a note or another app writes down, so it never changes and is never
-- reused; a local id is neither.
--
-- * `ref`: 16 bytes as 26 characters of lower-case Crockford base32. Made the
--   first time something asks for one: the row's sync id where it has one, so
--   two devices asking for the same synced row make the same reference, and
--   random bytes otherwise.
-- * the owner: the row it names. A row may hold several references (two made
--   before the devices heard of each other, or those of rows folded into it);
--   each resolves, and the smallest is the one shown. A row folded into
--   another takes its references with it; a deleted row's go with it.
-- * `created_at`: unix seconds when the reference was made.
--
-- No row exists until something asks for a reference, or until a row is folded
-- into another in a library that syncs: the row kept then holds a reference
-- that equals its sync id, for the fold to point at. Nothing is back-filled.
-- ---------------------------------------------------------------------------
CREATE TABLE item_refs (
    ref        TEXT NOT NULL PRIMARY KEY,
    book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_item_refs_book ON item_refs(book_id);

CREATE TABLE passage_refs (
    ref          TEXT NOT NULL PRIMARY KEY,
    highlight_id INTEGER NOT NULL REFERENCES highlights(id) ON DELETE CASCADE,
    created_at   INTEGER NOT NULL
);
CREATE INDEX idx_passage_refs_highlight ON passage_refs(highlight_id);

CREATE TABLE note_refs (
    ref        TEXT NOT NULL PRIMARY KEY,
    note_id    INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_note_refs_note ON note_refs(note_id);

CREATE TABLE list_refs (
    ref        TEXT NOT NULL PRIMARY KEY,
    list_id    INTEGER NOT NULL REFERENCES book_lists(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_list_refs_list ON list_refs(list_id);

-- ---------------------------------------------------------------------------
-- A reference to a row folded away: synced, and owned by nothing, so it
-- outlives the row and reaches every device in any order. Rows are only ever
-- added: two devices folding one row into different rows leave both.
--
-- * `ref`: a name of the row folded away, in the form of a reference: one it
--   held, or a sync id of its group, which is what any device makes for it.
-- * `into_ref`: the sync id of the row it was folded into, held as that row's
--   reference, or one of its references where it has no sync id. A reference
--   no `*_refs` row holds names what its `into_ref`s name, the nearest along
--   the folds first and the smallest held reference among equally near ones.
-- * `created_at`: unix seconds of the fold.
-- ---------------------------------------------------------------------------
CREATE TABLE folded_refs (
    ref        TEXT NOT NULL,
    into_ref   TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (ref, into_ref)
) WITHOUT ROWID;
