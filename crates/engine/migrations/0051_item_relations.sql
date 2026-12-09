-- Parts of a work, and what this device last read from Zotero.
--
-- No CHECK constraint on any vocabulary column here (`relation`, `source`,
-- `item_type`), as since 0048: the engine writes each vocabulary, and a newer
-- build may write a word an older one must keep.

-- ---------------------------------------------------------------------------
-- `item_relations`: synced. Item `book_id` stands in `relation` to item
-- `other_id`. Both are rows of `books`, of any kind.
--
-- * `relation`: lowercase. `part-of`: `book_id` is a part of `other_id` (a
--   chapter of an edited volume, a paper of an issue or proceedings, a poem
--   of a collection). An item may be part of several.
-- * `position`: the part's place among the other's parts, where a source
--   gave one. NULL where none did. Two parts may hold the same position (two
--   devices each gave it); reads break the tie, nothing renumbers.
-- * `locator`: where in the other it sits, as printed (`123-145`,
--   `xi-xxiv`).
-- * `source`: who said so (`user`, a provider). In the key, as in
--   `book_tags`: each source states its own row for a pair, so one source's
--   statement never overwrites another's, on this device or through sync.
--   Reads show the user's row, and a provider's only where the user has none.
-- * `created_at`: unix seconds, when the source first said so.
--
-- `not-part-of`, from `user`: the reader says `book_id` is not a part of
-- `other_id`. It hides what providers state of the pair; their rows stay, so
-- a provider saying it again changes nothing.
--
-- Nothing here stops an item being a part of itself, or two items being
-- parts of each other: two devices can each write half of that before they
-- sync. The engine refuses to write either and never follows one round.
-- ---------------------------------------------------------------------------
CREATE TABLE item_relations (
    book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    relation   TEXT NOT NULL,
    other_id   INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    position   INTEGER,
    locator    TEXT,
    source     TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (book_id, relation, other_id, source)
);

CREATE INDEX idx_item_relations_other ON item_relations(other_id, relation);

-- ---------------------------------------------------------------------------
-- `zotero_libraries`, `zotero_items`: not synced. What this device last read
-- from the Zotero running beside it. Another device has its own Zotero or
-- none. What every device should have of an item (its details, its Zotero
-- id, its marks) is written to the tables that sync.
--
-- * `library`: `library` for the user's own, `groups/<id>` for a group's, as
--   the `zotero` identifier spells it.
-- * `zotero_libraries.version`: the library version last read whole.
-- * `zotero_items.version`: the item's version when it was read.
-- * `parent_key`: the item a note, an attachment or an annotation hangs
--   under; NULL for an item of its own.
-- * `data`: the item as Zotero gave it, as JSON.
-- * `read_at`: unix seconds.
--
-- An item's book is found through its `zotero` identifier, which follows the
-- book through folds; no column here names it.
-- ---------------------------------------------------------------------------
CREATE TABLE zotero_libraries (
    library TEXT PRIMARY KEY,
    name    TEXT,
    version INTEGER NOT NULL,
    read_at INTEGER NOT NULL
);

CREATE TABLE zotero_items (
    library    TEXT NOT NULL,
    key        TEXT NOT NULL,
    version    INTEGER NOT NULL,
    item_type  TEXT NOT NULL,
    parent_key TEXT,
    data       TEXT NOT NULL,
    read_at    INTEGER NOT NULL,
    PRIMARY KEY (library, key)
);

CREATE INDEX idx_zotero_items_parent ON zotero_items(library, parent_key);
