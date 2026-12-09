-- What a marked passage needs to be cited and shown where it sits on a page,
-- whichever app marked it: the page as the document prints it, what kind of
-- mark it is, and vocabularies an app not yet known can be written into.
-- Also the index a citation key is found by.

-- ---------------------------------------------------------------------------
-- `highlights.page_label`: synced. The page as the document itself numbers
-- it (`xiv`, `1234`, `A-3`), which is what a citation gives. `page` stays the
-- page's position in the file, counted from 1.
--
-- NULL means the source gave no label. Not back-filled: no row recorded one,
-- and `page` is not a label (the fourth page of a file is often its page ii
-- or its page 1234).
-- ---------------------------------------------------------------------------
ALTER TABLE highlights ADD COLUMN page_label TEXT;

-- ---------------------------------------------------------------------------
-- `highlights.mark`: synced. What kind of mark the source made, lowercase:
-- `highlight`, `underline`, `strikeout`, `note` (a note pinned to a place,
-- marking no words), `text` (words typed onto the page). No CHECK, like the
-- vocabularies below. NULL means the source did not say.
--
-- Back-filled only for marks read from a PDF, whose stored position already
-- records the kind as the letter after the page (`p3:h:...`). Every other row
-- stays NULL: nothing kept says what it was.
-- ---------------------------------------------------------------------------
ALTER TABLE highlights ADD COLUMN mark TEXT;

UPDATE highlights
   SET mark = CASE substr(pos0, instr(pos0, ':') + 1, 2)
                  WHEN 'h:' THEN 'highlight'
                  WHEN 'u:' THEN 'underline'
                  WHEN 's:' THEN 'strikeout'
                  WHEN 't:' THEN 'note'
                  WHEN 'f:' THEN 'text'
              END
 WHERE pos_kind = 'pdf_rect'
   AND pos0 GLOB 'p[0-9]*:[a-z]:*';

-- ---------------------------------------------------------------------------
-- `highlights.origin` and `highlights.pos_kind` lose their CHECK lists. Each
-- vocabulary is written by the engine, which is the constraint that holds,
-- and a newer build may write a word an older one does not know (another
-- app's marks, another unit of position), which the older one must keep, not
-- refuse.
--
-- The two constraints are taken out of the table's definition where it is
-- stored, the way SQLite documents for a change that alters no stored row.
-- Rebuilding the table instead would delete, through their foreign keys,
-- every flashcard and citation made from a highlight. The columns are added
-- above first: adding a column edits the same stored text.
--
-- The CHECK on `text_unavailable` stays: it is a 0 or a 1, not a vocabulary.
-- ---------------------------------------------------------------------------
PRAGMA writable_schema = ON;

UPDATE sqlite_master
   SET sql = replace(replace(sql,
       'CHECK (origin IN (''koreader'', ''preview'', ''apple_books'', ''kindle'', ''kindle_app'', ''user''))', ''),
       'CHECK (pos_kind IN (''koreader_xpointer'', ''kindle_location'', ''epub_cfi'', ''pdf_rect''))', '')
 WHERE type = 'table' AND name = 'highlights';

PRAGMA writable_schema = RESET;

-- Refuses the whole migration unless the table's definition now holds exactly
-- one CHECK, the one on `text_unavailable`: a definition that spelled either
-- list another way would keep it. Creating and dropping a table also makes
-- every other open connection read the definition again.
CREATE TABLE highlight_vocabularies_opened (done INTEGER NOT NULL CHECK (done = 1));
INSERT INTO highlight_vocabularies_opened (done)
SELECT COALESCE((SELECT (length(sql) - length(replace(upper(sql), 'CHECK', ''))) = 5
                        AND sql LIKE '%CHECK (text\_unavailable IN (0, 1))%' ESCAPE '\'
                   FROM sqlite_master
                  WHERE type = 'table' AND name = 'highlights'), 0);
DROP TABLE highlight_vocabularies_opened;

-- ---------------------------------------------------------------------------
-- An item's citation key is its `item_fields` row named `citation-key` (the
-- CSL variable), so it syncs with who gave it like every other detail. Two
-- items may hold the same key for a while, as when two devices each give it
-- before they sync, so the index is not unique.
-- ---------------------------------------------------------------------------
CREATE INDEX idx_item_fields_citation_key ON item_fields(value COLLATE NOCASE)
 WHERE field = 'citation-key';
