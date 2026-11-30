-- The book store: a folder the reader picks where Bookmole itself holds a
-- library's ebook files, laid out as `Author/Title/Title.ext` so the reader
-- can open the folder and find a book. Separate from `book_files` (0010),
-- whose content-addressed files under the data directory are keyed on the
-- sha256 alone; here the same bytes under two books are two records, each with
-- its own file.
--
-- ---------------------------------------------------------------------------
-- `file_home`: at most one row, this library's choice on this device.
--
-- * `home` is where the library's files live: 'calibre' (calibre holds them and
--   Bookmole records where) or 'bookmole' (the store holds them). No row means
--   'calibre', what every library did before this table existed.
-- * `root` is the store's folder, absolute. NULL means the default, a folder
--   beside the notes vault in the data directory.
-- * `store_id` is a random id this library writes into a marker file in the
--   store's folder when the folder is chosen or first used. A folder without
--   the marker (an empty mount point, someone else's folder) is not this
--   library's store, and nothing is written into it. NULL until first used.
-- * `calibre_copy_owed_since` is when the reader made Bookmole the home, so the
--   one copy of calibre's files into the store is owed; `calibre_copy_done_at`
--   is when that copy finished. Making calibre the home again clears neither;
--   making Bookmole the home again owes a new copy.
--
-- Not synced (the sync registry does not name it): a folder is a fact about one
-- computer.
-- ---------------------------------------------------------------------------
CREATE TABLE file_home (
    id                      INTEGER PRIMARY KEY CHECK (id = 1),
    home                    TEXT NOT NULL CHECK (home IN ('calibre', 'bookmole')),
    root                    TEXT,
    store_id                TEXT,
    calibre_copy_owed_since INTEGER,
    calibre_copy_done_at    INTEGER,
    updated_at              INTEGER NOT NULL
);

-- ---------------------------------------------------------------------------
-- `store_files`: one file of one book, by what it is: format, content hash and
-- size. Nothing here says where the file is or whether this device has it, so
-- the row can later travel between devices unchanged.
--
-- * `book_id` has no foreign key: removing a book leaves its file in the store
--   and the trigger below sets `book_id` NULL and stamps
--   `unreferenced_since`. NULL means the book is gone, never "unknown".
-- * `format` is lowercased, as `files::format_of` derives it.
-- * `(book_id, sha256)` is unique: the same bytes added to one book twice are
--   one row; under two books they are two rows.
-- ---------------------------------------------------------------------------
CREATE TABLE store_files (
    id                 INTEGER PRIMARY KEY,
    book_id            INTEGER,
    format             TEXT NOT NULL,
    sha256             TEXT NOT NULL,
    size               INTEGER NOT NULL,
    original_name      TEXT,
    added_at           INTEGER NOT NULL,
    unreferenced_since INTEGER
);
CREATE UNIQUE INDEX idx_store_files_book_sha ON store_files(book_id, sha256);

-- ---------------------------------------------------------------------------
-- `store_file_places`: where this device holds a `store_files` row's file.
-- No row means this device does not hold it. Never synced.
--
-- * `rel_path` is relative to the store's folder, joined with `/`. Two keys
--   are kept beside it, each the path's caseless form, so two books whose
--   folders differ only by case never share one on a disk that ignores case:
--   `path_key` for the whole path (unique) and `folder_key` for its folder.
-- * `pending_path` is set while the file is moving there (a new file arriving
--   from `.incoming/`, or a book's folder following its new title), with
--   `pending_key` its key. Opening the library finishes the move. While it is
--   set the old path stays recorded, so a crash leaves both paths recorded and
--   the file at one of them.
-- * `copied_from` is the absolute path a calibre file was copied from, so an
--   interrupted copy from calibre resumes without hashing what it already has.
-- * `verified_at` is the last time the reader asked for the file to be hashed;
--   `damaged_at` is set when that hash or size disagreed with the record, with
--   `damaged_sha256` the hash it found, and both are cleared by a later verify
--   that agrees. Only a file this device found damaged so is ever replaced in
--   place; any other file at a recorded path is left as it is.
-- ---------------------------------------------------------------------------
CREATE TABLE store_file_places (
    file_id      INTEGER PRIMARY KEY REFERENCES store_files(id) ON DELETE CASCADE,
    rel_path     TEXT NOT NULL,
    path_key     TEXT NOT NULL UNIQUE,
    folder_key   TEXT NOT NULL,
    pending_path TEXT,
    pending_key  TEXT UNIQUE,
    copied_from  TEXT,
    verified_at    INTEGER,
    damaged_at     INTEGER,
    damaged_sha256 TEXT
);
CREATE INDEX idx_store_file_places_folder ON store_file_places(folder_key);
CREATE INDEX idx_store_file_places_copied ON store_file_places(copied_from);

CREATE TRIGGER store_files_unreferenced AFTER DELETE ON books
BEGIN
    UPDATE store_files
       SET book_id = NULL, unreferenced_since = unixepoch()
     WHERE book_id = OLD.id;
END;
