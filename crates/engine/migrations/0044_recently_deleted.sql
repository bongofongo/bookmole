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
--   reached it, or when work on the book last arrived or was written here
--   since. NULL means "now": the triggers below cannot read the engine's
--   clock, so they leave the time for the engine to write when it next looks.
-- * `newer_work`: 1 once work on the book arrived or was written after it was
--   removed: a highlight, a note, a reading, a day read, a card or a copy.
--
-- A row goes with its book, and once the book is restored.
-- ---------------------------------------------------------------------------
CREATE TABLE book_removals (
    book_id    INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
    since      INTEGER,
    newer_work INTEGER NOT NULL DEFAULT 0
);

-- A removal that reaches this device, made here or arriving, starts the 30
-- days. Work recorded after the removal's time, written on a device that had
-- not heard of it, is newer work.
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
    ON CONFLICT (book_id) DO UPDATE SET since = NULL, newer_work = excluded.newer_work;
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

-- Work on a removed book, written here or arriving, restarts its 30 days.
CREATE TRIGGER book_removals_highlight AFTER INSERT ON highlights
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_annotation AFTER UPDATE OF annotation ON highlights
WHEN NEW.annotation IS NOT OLD.annotation
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_reading AFTER INSERT ON readings
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_reading_moved AFTER UPDATE ON readings
WHEN NEW.last_modified IS NOT OLD.last_modified
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_day AFTER INSERT ON reading_events
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_card AFTER INSERT ON flashcards
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_copy AFTER INSERT ON copies
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_copy_changed AFTER UPDATE ON copies
WHEN NEW.updated_at IS NOT OLD.updated_at
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_note AFTER INSERT ON notes
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1 WHERE book_id = NEW.book_id;
END;

CREATE TRIGGER book_removals_note_body AFTER INSERT ON note_bodies
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1
     WHERE book_id = (SELECT book_id FROM notes WHERE id = NEW.note_id);
END;

CREATE TRIGGER book_removals_note_edited AFTER UPDATE OF body ON note_bodies
WHEN NEW.body IS NOT OLD.body
BEGIN
    UPDATE book_removals SET since = NULL, newer_work = 1
     WHERE book_id = (SELECT book_id FROM notes WHERE id = NEW.note_id);
END;
