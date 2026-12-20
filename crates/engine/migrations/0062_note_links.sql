-- ---------------------------------------------------------------------------
-- `note_links`, rebuilt: one row per link as written, rather than one per
-- title a note links to. Local and derived: every row is read from a note's
-- body, so nothing here syncs and the table can take a new shape at will.
--
-- * `from_note`, `ordinal`: the note the link is written in, and its place
--   among that note's links, from 0, in body order. The key.
-- * `form`: how it is written. `wikilink` is `[[...]]`; `embed` is `![[...]]`
--   or `![...](bookmole://...)`; `uri` is `[...](bookmole://...)`.
-- * `target_title`: the title a wikilink names, as written but trimmed. NULL
--   for a URI, and for `[[#Heading]]`, which names a place in its own note.
-- * `to_note`: the note a wikilink reaches by title (its own note for
--   `[[#Heading]]`), NULL until one has that title. NULL for a URI: a link by
--   reference is resolved when read, through the reference tables, so a
--   reference that arrives later or moves with a fold needs no rewrite here.
-- * `target_kind`, `target_ref`: what a URI names, as `bookmole://<kind>/<ref>`
--   spells it; for `[[Title#^p-<ref>]]` and `bookmole://note/<note>#^p-<ref>`,
--   `passage` and that reference. Both canonical when the kind is known and
--   the reference reads; otherwise as written, so a newer kind or a typo is
--   listed rather than lost.
-- * `note_ref`: for `bookmole://note/<note>#^p-<ref>`, the note's reference,
--   resolved when read like `target_ref`. NULL otherwise.
-- * `fragment_kind`, `fragment`: `heading` or `block` and its text, from what
--   follows `#` (a block without its `^`). NULL for none.
-- * `span_start`, `span_end`: the link's bytes in the body. NULL only for a
--   row carried over below, until its note's links are read again.
--
-- The two indexes of 0008 come back with the same names and collations: the
-- NOCASE one is what back-resolution by title uses. `target_ref` and
-- `note_ref` gain one each, for finding every link to a passage, item, note
-- or list.
-- ---------------------------------------------------------------------------
CREATE TABLE note_links_new (
    from_note     INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    ordinal       INTEGER NOT NULL,
    form          TEXT NOT NULL,
    target_title  TEXT,
    to_note       INTEGER REFERENCES notes(id) ON DELETE SET NULL,
    target_kind   TEXT,
    target_ref    TEXT,
    note_ref      TEXT,
    fragment_kind TEXT,
    fragment      TEXT,
    span_start    INTEGER,
    span_end      INTEGER,
    PRIMARY KEY (from_note, ordinal)
);

-- The old rows, in the order they were written, so every reader keeps its
-- answers until the links are read again from the bodies.
INSERT INTO note_links_new (from_note, ordinal, form, target_title, to_note)
SELECT from_note,
       row_number() OVER (PARTITION BY from_note ORDER BY rowid) - 1,
       'wikilink',
       target_title,
       to_note
  FROM note_links;

-- Nothing refers to `note_links`, so neither the drop nor the rename touches
-- another table.
DROP TABLE note_links;
ALTER TABLE note_links_new RENAME TO note_links;

CREATE INDEX idx_note_links_to     ON note_links(to_note);
CREATE INDEX idx_note_links_target ON note_links(target_title COLLATE NOCASE);
CREATE INDEX idx_note_links_ref    ON note_links(target_ref);
CREATE INDEX idx_note_links_note_ref ON note_links(note_ref);

-- Notes by title as a link names them, case folded as NOCASE folds it: what
-- `links-to:"Title"` and a link's resolution by title search.
CREATE INDEX idx_notes_title ON notes(title COLLATE NOCASE);

-- ---------------------------------------------------------------------------
-- `note_blocks`: block ids read from note bodies, a `^id` ending a line.
-- Local and derived, like `note_links`. The first of two with one id in a
-- note is the one kept. Bookmole reads block ids and never writes one.
-- ---------------------------------------------------------------------------
CREATE TABLE note_blocks (
    note_id    INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    block      TEXT NOT NULL,
    span_start INTEGER NOT NULL,
    span_end   INTEGER NOT NULL,
    PRIMARY KEY (note_id, block)
);

-- ---------------------------------------------------------------------------
-- `note_links_due`: notes whose links are to be read again from the body
-- stored for them, once, when the library next opens. Only notes with a
-- stored body that the full-text index holds: a note left out of the index
-- has no links, and one with no stored body keeps the rows carried over.
-- ---------------------------------------------------------------------------
CREATE TABLE note_links_due (
    note_id INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE
);

INSERT INTO note_links_due (note_id)
SELECT n.id
  FROM notes n
 WHERE EXISTS (SELECT 1 FROM note_bodies b WHERE b.note_id = n.id)
   AND EXISTS (SELECT 1 FROM notes_fts f WHERE f.rowid = n.id);
