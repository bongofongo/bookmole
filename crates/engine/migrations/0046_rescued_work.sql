-- `books.rescued_from`: synced. On a book made to hold rescued work, the title
-- of the book removed for good that the work was written on: work a device
-- wrote that the device removing the book never saw is moved, when the removal
-- reaches it, to a new book in Recently deleted, which every device then
-- shows. Written once, when that book is made, and kept if it is restored.
-- NULL for every other book, and for a book made so before this version, whose
-- making no row records but a notice the reader may have dismissed.
ALTER TABLE books ADD COLUMN rescued_from TEXT;

-- A book of rescued work exists only because of work the device removing its
-- book never saw, so it is newer work wherever it arrives in Recently deleted,
-- however that work is dated. Its 30 days still start at its arrival.
DROP TRIGGER book_removals_arrived;
CREATE TRIGGER book_removals_arrived AFTER INSERT ON books
WHEN NEW.removed_at IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO book_removals (book_id, since, newer_work)
    VALUES (NEW.id, NULL, NEW.rescued_from IS NOT NULL);
END;
