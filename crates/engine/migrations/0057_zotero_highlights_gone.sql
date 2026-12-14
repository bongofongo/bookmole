-- ---------------------------------------------------------------------------
-- `zotero_highlights_gone`: local, never synced. The id of each Zotero
-- highlight deleted on this device, and `seq`, which grows with every such
-- delete. Highlight ids are reused: a highlight inserted later, here or by
-- sync, can take the id of one deleted, even within the same second. A Zotero
-- read records the id of the highlight it wrote and the `seq` it saw then; a
-- larger `seq` for that id here means the row it wrote is gone, whatever row
-- holds the id now.
--
-- One row per id, so it grows only with the ids ever used. Nothing points at
-- `highlights`, which would delete the row with the highlight.
-- ---------------------------------------------------------------------------
CREATE TABLE zotero_highlights_gone (
    id  INTEGER PRIMARY KEY,
    seq INTEGER NOT NULL
);

CREATE INDEX idx_zotero_highlights_gone_seq ON zotero_highlights_gone(seq);

CREATE TRIGGER zotero_highlight_gone AFTER DELETE ON highlights
WHEN old.origin = 'zotero'
BEGIN
    INSERT INTO zotero_highlights_gone (id, seq)
    VALUES (old.id, (SELECT coalesce(max(seq), 0) + 1 FROM zotero_highlights_gone))
    ON CONFLICT (id) DO UPDATE SET seq = excluded.seq;
END;
