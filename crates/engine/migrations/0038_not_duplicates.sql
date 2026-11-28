-- The reader's word that two rows which look alike are two things, not one
-- recorded twice.
--
-- Copies of one book of the same form and tenure, readings finished on one
-- day or put down from one start, and books without an ISBN under one title
-- are listed as possibly one thing recorded twice. Some really are two: a
-- book read twice on one day, or borrowed twice. A row here marks one pair of
-- them. A group is left out of the listing while every pair of its rows is
-- marked; a row that joins the group later is in no pair yet, so the whole
-- group is listed again.
--
-- Each row marks one pair of copies, of readings or of books: one of the three
-- pairs is set and the other four columns are NULL. The pair names its rows by
-- reference, as any synced row names another, so a mark means the same on
-- every device although local ids differ. `_a` is the row a fold of the two
-- would keep, the same on every device, so two devices marking one pair write
-- equal rows, which the unique indexes and sync hold as one. Where they did
-- not agree on which comes first, the pair is held twice, which changes
-- nothing. A mark goes when either of its rows goes, deleted or folded away.
--
-- Nothing to back-fill: no mark was made before this.
CREATE TABLE not_duplicates (
    id         INTEGER PRIMARY KEY,
    copy_a     INTEGER REFERENCES copies(id)   ON DELETE CASCADE,
    copy_b     INTEGER REFERENCES copies(id)   ON DELETE CASCADE,
    reading_a  INTEGER REFERENCES readings(id) ON DELETE CASCADE,
    reading_b  INTEGER REFERENCES readings(id) ON DELETE CASCADE,
    book_a     INTEGER REFERENCES books(id)    ON DELETE CASCADE,
    book_b     INTEGER REFERENCES books(id)    ON DELETE CASCADE,
    created_at INTEGER NOT NULL -- unix seconds
);

CREATE UNIQUE INDEX idx_not_duplicates_copies   ON not_duplicates (copy_a, copy_b);
CREATE UNIQUE INDEX idx_not_duplicates_readings ON not_duplicates (reading_a, reading_b);
CREATE UNIQUE INDEX idx_not_duplicates_books    ON not_duplicates (book_a, book_b);

-- A row's marks are found by either side of the pair: when it is folded into
-- another or deleted.
CREATE INDEX idx_not_duplicates_copy_b    ON not_duplicates (copy_b);
CREATE INDEX idx_not_duplicates_reading_b ON not_duplicates (reading_b);
CREATE INDEX idx_not_duplicates_book_b    ON not_duplicates (book_b);
