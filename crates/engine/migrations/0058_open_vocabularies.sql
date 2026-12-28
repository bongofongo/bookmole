-- ---------------------------------------------------------------------------
-- `copies.form` and `copies.tenure` lose their CHECK vocabularies, as
-- `highlights.origin` and `highlights.pos_kind` did in 0050. Each is synced,
-- and a newer build may write a word this one does not know: the row must be
-- stored and the word kept, not refused. The engine checks the words it
-- writes and reads an unknown one as such (`open_string_enum!`).
--
-- The clauses are cut from the stored CREATE TABLE text, SQLite's documented
-- in-place schema edit, which is safe for removing a CHECK constraint
-- (https://sqlite.org/lang_altertable.html#otheralter). A rebuild (create,
-- copy, drop, rename) would not do: with foreign keys on, as they are while
-- this runs, dropping the old table deletes its rows first and that cascades,
-- taking copy places and the copies highlights name with it; and every
-- trigger on the table, sync's change capture among them, goes with it.
--
-- Only the exact clause text the earlier migrations wrote is replaced, so
-- whatever else the stored text holds stays. `learned_from` and `have_now`
-- keep their CHECKs. No rows are read or written.
-- ---------------------------------------------------------------------------
PRAGMA writable_schema = ON;

UPDATE sqlite_schema
   SET sql = replace(
                 replace(sql,
                         'CHECK (form IN (''file'', ''print'', ''app''))',
                         ''),
                 'CHECK (tenure IN (''own'', ''borrowed'', ''rented'', ''subscription'', ''unrecorded''))',
                 '')
 WHERE type = 'table' AND name = 'copies';

-- Reloads this connection's schema from the edited text.
PRAGMA writable_schema = RESET;

-- The edit replaces only the exact text, so a library whose stored text holds
-- a clause in another form (spacing, case) would keep it. The update fails
-- there rather than finish with a vocabulary still enforced.
CREATE TEMP TABLE open_vocabularies_left (n INTEGER);
CREATE TEMP TRIGGER open_vocabularies_left BEFORE INSERT ON open_vocabularies_left
WHEN NEW.n > 0
BEGIN
    SELECT RAISE(ABORT, 'a CHECK vocabulary on copies is still in the schema');
END;
INSERT INTO open_vocabularies_left
SELECT count(*)
  FROM (SELECT upper(replace(replace(replace(replace(sql, ' ', ''), char(9), ''), char(10), ''),
                             char(13), '')) AS flat
          FROM sqlite_schema WHERE type = 'table' AND name = 'copies')
 WHERE instr(flat, 'CHECK(FORMIN(') > 0 OR instr(flat, 'CHECK(TENUREIN(') > 0;
DROP TABLE open_vocabularies_left;

-- A schema change moves the schema cookie, so every other connection to this
-- file reloads its schema before its next statement instead of enforcing the
-- clauses it read earlier.
CREATE TABLE open_vocabularies_reload (x);
DROP TABLE open_vocabularies_reload;

-- ---------------------------------------------------------------------------
-- `sidecar_seen.parsed_by`: the version of the sidecar reading that cached the
-- row. A scan trusts a row only if this build's reading made it; a row an
-- earlier reading cached, which may have yielded less from the same file, is
-- read again. Rows from before this column read as 0.
-- ---------------------------------------------------------------------------
ALTER TABLE sidecar_seen ADD COLUMN parsed_by INTEGER NOT NULL DEFAULT 0;
