-- Book files in the book store travel between a reader's devices: each
-- `store_files` row syncs, and names its file so that a device which does not
-- hold it can fetch it when the reader asks.
--
-- `content` is the file's reference as the sync kernel writes it: one format
-- byte (1), the 32 bytes of `sha256`, then `size` as an unsigned LEB128
-- integer. It says nothing `sha256` and `size` do not; it is there because the
-- kernel finds the files a library refers to by that column alone.
--
-- NULL means the row names no file: a file left at its path when the book's
-- good copy was stored beside it (it belongs to no book), a row whose book was
-- removed before this version, or a hash not in the shape the engine writes.
-- The row still syncs as any row does; the file's bytes stay on the device that
-- holds them and are never sent.
--
-- Back-filled for every row of a book whose hash is 64 lowercase hex digits,
-- from that row's own `sha256` and `size`.
ALTER TABLE store_files ADD COLUMN content BLOB;

UPDATE store_files
   SET content = unhex(
         '01' || sha256
         || printf('%02x', (size & 127) | (CASE WHEN size >> 7 > 0 THEN 128 ELSE 0 END))
         || CASE WHEN size >> 7 > 0
                 THEN printf('%02x', ((size >> 7) & 127) | (CASE WHEN size >> 14 > 0 THEN 128 ELSE 0 END))
                 ELSE '' END
         || CASE WHEN size >> 14 > 0
                 THEN printf('%02x', ((size >> 14) & 127) | (CASE WHEN size >> 21 > 0 THEN 128 ELSE 0 END))
                 ELSE '' END
         || CASE WHEN size >> 21 > 0
                 THEN printf('%02x', ((size >> 21) & 127) | (CASE WHEN size >> 28 > 0 THEN 128 ELSE 0 END))
                 ELSE '' END
         || CASE WHEN size >> 28 > 0
                 THEN printf('%02x', ((size >> 28) & 127) | (CASE WHEN size >> 35 > 0 THEN 128 ELSE 0 END))
                 ELSE '' END
         || CASE WHEN size >> 35 > 0
                 THEN printf('%02x', ((size >> 35) & 127) | (CASE WHEN size >> 42 > 0 THEN 128 ELSE 0 END))
                 ELSE '' END
         || CASE WHEN size >> 42 > 0
                 THEN printf('%02x', ((size >> 42) & 127) | (CASE WHEN size >> 49 > 0 THEN 128 ELSE 0 END))
                 ELSE '' END
         || CASE WHEN size >> 49 > 0
                 THEN printf('%02x', ((size >> 49) & 127) | (CASE WHEN size >> 56 > 0 THEN 128 ELSE 0 END))
                 ELSE '' END
         || CASE WHEN size >> 56 > 0
                 THEN printf('%02x', (size >> 56) & 127)
                 ELSE '' END)
 WHERE book_id IS NOT NULL
   AND size >= 0
   AND length(sha256) = 64
   AND sha256 NOT GLOB '*[^0-9a-f]*';

-- A device asks for its copy of a file by content alone.
CREATE INDEX idx_store_files_sha ON store_files(sha256);

-- ---------------------------------------------------------------------------
-- `store_file_asks`: files the reader asked for on this device that have not
-- arrived. A download is placed only as a record asked for here, never as
-- another book's record of the same bytes. Never synced. A row goes with its
-- record, once the record's file is on this device, and once its book is
-- removed.
-- ---------------------------------------------------------------------------
CREATE TABLE store_file_asks (
    file_id  INTEGER PRIMARY KEY REFERENCES store_files(id) ON DELETE CASCADE,
    asked_at INTEGER NOT NULL
);
