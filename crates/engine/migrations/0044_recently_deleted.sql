-- Recently deleted: a book the reader removes stays, hidden, for 30 days, and
-- can be brought back from any device until then.
--
-- `books.removed_at`: when the book was removed, in unix seconds by the clock
-- of the device that removed it. NULL means the book is in the library. Synced:
-- a removal and a restore made on two devices end as the later one. Nothing to
-- back-fill: every book was in the library before this version.
ALTER TABLE books ADD COLUMN removed_at INTEGER;
CREATE INDEX idx_books_removed ON books(removed_at) WHERE removed_at IS NOT NULL;

-- ---------------------------------------------------------------------------
-- `book_removals`: for each removed book, what this device has seen of it.
-- Never synced: each device counts the 30 days by its own clock, from when it
-- learned of the removal, so a device whose clock is wrong cannot make a book
-- go sooner anywhere else.
--
-- * `since`: this device's clock when the 30 days began here: when the removal
--   reached it, or when work on the book last arrived from a device that had
--   not heard of the removal (another device, or a reader's device pulled
--   here). The triggers below cannot read the engine's clock, so they leave it
--   NULL, and the engine writes it in the same transaction.
-- * `restart`: 1 when the 30 days begin again (a later removal arrived) and the
--   engine has not yet written when; it keeps `since` as it was, so a clock set
--   back cannot move the start earlier.
-- * `newer_work`: 1 once such work arrived: a highlight, a note, a reading, a
--   day read, a card or a copy. What this device writes itself while it knows
--   of the removal is not newer work.
--
-- A row goes with its book, and once the book is restored.
-- ---------------------------------------------------------------------------
CREATE TABLE book_removals (
    book_id    INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
    since      INTEGER,
    restart    INTEGER NOT NULL DEFAULT 0,
    newer_work INTEGER NOT NULL DEFAULT 0
);

-- A removal that reaches this device, made here or arriving, starts the 30
-- days. Work recorded after the removal's time, written on a device that had
-- not heard of it, is newer work; a later removal never unsays it.
CREATE TRIGGER book_removals_removed AFTER UPDATE OF removed_at ON books
WHEN NEW.removed_at IS NOT NULL AND OLD.removed_at IS NOT NEW.removed_at
BEGIN
    INSERT INTO book_removals (book_id, since, newer_work)
    VALUES (NEW.id, NULL,
            EXISTS (SELECT 1 FROM highlights WHERE book_id = NEW.id AND created_at > NEW.removed_at)
            OR EXISTS (SELECT 1 FROM readings WHERE book_id = NEW.id AND last_modified > NEW.removed_at)
            OR EXISTS (SELECT 1 FROM reading_events WHERE book_id = NEW.id AND created_at > NEW.removed_at)
            OR EXISTS (SELECT 1 FROM flashcards WHERE book_id = NEW.id AND created_at > NEW.removed_at)
            OR EXISTS (SELECT 1 FROM copies WHERE book_id = NEW.id AND updated_at > NEW.removed_at)
            OR EXISTS (SELECT 1 FROM notes WHERE book_id = NEW.id AND created_at > NEW.removed_at))
    ON CONFLICT (book_id) DO UPDATE
        SET restart = 1, newer_work = max(book_removals.newer_work, excluded.newer_work);
END;

CREATE TRIGGER book_removals_arrived AFTER INSERT ON books
WHEN NEW.removed_at IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO book_removals (book_id, since, newer_work) VALUES (NEW.id, NULL, 0);
END;

CREATE TRIGGER book_removals_restored AFTER UPDATE OF removed_at ON books
WHEN NEW.removed_at IS NULL AND OLD.removed_at IS NOT NULL
BEGIN
    DELETE FROM book_removals WHERE book_id = NEW.id;
END;
