-- What changed in this library, in order, for whatever follows it: a widget,
-- a notification, an index kept elsewhere. Nothing here is synced: each
-- device keeps the changes its own database saw, those another device sent
-- included.
--
-- The rows are written by triggers the engine creates when it opens the
-- library, one set per table it reports on, so an event commits or rolls back
-- with the write it tells of. No migration creates those triggers: they follow
-- each table's columns, and the engine re-creates them when the columns
-- change.

-- ---------------------------------------------------------------------------
-- `events`: one row per row written, oldest first.
--
-- * `seq`: the event's place in the log. Never reused, even once pruned.
-- * `at`: unix milliseconds when the write was made.
-- * `entity`: the table that was written. A row of a table keyed by another
--   row (a tag of an item, a body of a note) tells of that row.
-- * `entity_id`: the id of the row told of, or NULL for a table whose rows
--   have none.
-- * `key`: for a table whose rows have no id, the key that names the row,
--   never text the reader wrote (a dismissed shelf's source and rowid, a
--   device's id). NULL otherwise.
-- * `change`: `added`, `changed` or `removed`; `applied` for the row that
--   closes a page of changes another device sent; `upgraded` for the row
--   that says migrations ran, which tell nothing of what they rewrote.
-- * `fields`: for `changed`, a JSON array of the columns whose values
--   changed. NULL otherwise.
-- * `facet`: a JSON object of the few words the engine needs to tell what
--   kind of change this was (a reading's status, whether an item is
--   removed), or NULL. Never text the reader wrote, a title or a value of
--   any other column: the log is not a second copy of the library.
-- * `ref`: the smallest permanent reference the item, passage, note or list
--   told of had when the write was made, read before a removal. NULL where
--   it had none then.
-- * `remote`: 1 when the write came from another device by sync.
-- * `nonce`: random, so a cursor naming this event can tell it from another
--   event given the same `seq`, as in a library restored from a backup.
--
-- Kept for 30 days, and the newest 1,000 longer than that.
-- ---------------------------------------------------------------------------
CREATE TABLE events (
    seq       INTEGER PRIMARY KEY AUTOINCREMENT,
    at        INTEGER NOT NULL,
    entity    TEXT NOT NULL,
    entity_id INTEGER,
    change    TEXT NOT NULL,
    fields    TEXT,
    facet     TEXT,
    key       TEXT,
    ref       TEXT,
    remote    INTEGER NOT NULL DEFAULT 0,
    nonce     INTEGER NOT NULL DEFAULT (random() & 4294967295)
);

-- An event told of an entity is read with the removal that ended it, if any.
CREATE INDEX events_removed ON events(entity, entity_id, seq) WHERE change = 'removed';
-- An event before an upgrade keeps only the reference it was written with.
CREATE INDEX events_upgraded ON events(seq) WHERE change = 'upgraded';

-- ---------------------------------------------------------------------------
-- `event_log`: one row.
--
-- * `epoch`: random, written once. A cursor names it, so a cursor kept from
--   another library, or from this one before it was made again, is told
--   apart.
-- * `remote`: 1 only inside a transaction applying what another device sent;
--   the triggers copy it into each event. Set back to 0 before that
--   transaction commits, and when the library opens.
-- * `triggers`: the version of the triggers last installed. A build installs
--   its own only where this is not newer than the version it writes.
-- ---------------------------------------------------------------------------
CREATE TABLE event_log (
    id       INTEGER PRIMARY KEY CHECK (id = 1),
    epoch    TEXT NOT NULL,
    remote   INTEGER NOT NULL DEFAULT 0,
    triggers INTEGER NOT NULL DEFAULT 0
);
INSERT INTO event_log (id, epoch, remote) VALUES (1, lower(hex(randomblob(8))), 0);
