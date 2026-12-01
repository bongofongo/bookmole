-- A note's markdown file on this device, kept in step with the note's synced row and body.
--
-- A note's text travels between devices as rows (`notes`, `note_bodies`). Each device writes
-- the file into its own vault, and may overwrite a file there only when it is provably this
-- device's own unchanged copy: what the reader edited in the file is never written over.
-- Nothing here is synced.

-- ---------------------------------------------------------------------------
-- `note_files`: what this device last wrote to, or read in full from, a file
-- in the vault, by the file's vault-relative path (as `notes.file_path`
-- spells it). A file whose bytes hash to `file_sha256` is this device's own
-- copy: its text is in the index, and so is sent, and an update from another
-- device may replace it.
--
-- * `note_id`: the note the file was written for. No foreign key: the record
--   outlives its note, so that a note deleted on another device is known to
--   have left a file here. NULL once that note is gone.
-- * `file_sha256`: NULL when the file at `path` is not one this device wrote
--   or read in: it was there before the note's text arrived, and is never
--   overwritten.
-- * `body_sha256`: the note's body, trailing whitespace trimmed, as last
--   written, read in, or reported as in conflict here. A body that differs
--   is one that arrived since.
--
-- Not back-filled: the hashes need the files' bytes, which SQL cannot read.
-- The engine records a file whose body matches the index when it next looks.
-- ---------------------------------------------------------------------------
CREATE TABLE note_files (
    path        TEXT PRIMARY KEY,
    note_id     INTEGER,
    title       TEXT NOT NULL,
    file_sha256 TEXT,
    body_sha256 TEXT NOT NULL,
    at          INTEGER NOT NULL
);
CREATE INDEX idx_note_files_note ON note_files(note_id);

-- ---------------------------------------------------------------------------
-- `note_files_due`: notes whose row or body another device changed and whose
-- file this device has not yet brought in line. Written in the transaction
-- that applies the change, so a sync interrupted before the files are written
-- leaves them to the next sync or open. A row goes once the file is dealt
-- with. No foreign key, for the same reason as above.
--
-- * `contested`: 1 when another device's body won a conflict over an edit
--   made here, in the transaction that applied it. Such a note's file is
--   kept whatever its hash, and the arrival is written beside it.
-- ---------------------------------------------------------------------------
CREATE TABLE note_files_due (
    note_id   INTEGER PRIMARY KEY,
    contested INTEGER NOT NULL DEFAULT 0
);

-- ---------------------------------------------------------------------------
-- `note_files_looked`: notes with no record in `note_files` whose file this
-- device looked at and left as it was: a path it may not resolve, a file that
-- holds other text, a body too long to write. Looked at again only when the
-- note's path changes, another device changes the note, or the file's size or
-- modification time (`modified`, nanoseconds since the epoch) changes. NULL
-- size and time: nothing was there, or the path was not looked up at all.
-- ---------------------------------------------------------------------------
CREATE TABLE note_files_looked (
    note_id  INTEGER PRIMARY KEY,
    path     TEXT NOT NULL,
    size     INTEGER,
    modified INTEGER
);

-- ---------------------------------------------------------------------------
-- `note_file_notices`: files in the vault that need the reader, because sync
-- did not write over or remove them.
--
-- * `conflict`: another device's text arrived while the file at `path` held
--   the reader's own edit. The file was kept; the arrival was written beside
--   it at `copy_path`, whose bytes hash to `copy_sha256` while it is still
--   this device's copy. Gone once the copy is.
-- * `moved`: the note moved to `moved_to` on another device, and the file at
--   its old `path` held the reader's edit, so it was left. Gone once the file
--   at `path` is.
-- * `deleted`: the note was deleted on another device, and its file at
--   `path` was left. Gone once that file is.
--
-- `note_id` is NULL for a note that is gone; `copy_path`, `copy_sha256` and
-- `moved_to` are NULL for the kinds they do not describe.
-- ---------------------------------------------------------------------------
CREATE TABLE note_file_notices (
    id          INTEGER PRIMARY KEY,
    kind        TEXT NOT NULL CHECK (kind IN ('conflict', 'moved', 'deleted')),
    note_id     INTEGER,
    title       TEXT NOT NULL,
    path        TEXT NOT NULL,
    copy_path   TEXT,
    copy_sha256 TEXT,
    moved_to    TEXT,
    at          INTEGER NOT NULL,
    UNIQUE (kind, path)
);
