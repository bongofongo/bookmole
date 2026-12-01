-- What syncs on this device left for the reader to see, kept until it is shown,
-- since a sync that runs unasked has no one reading its outcome.
--
-- Nothing here is synced: each device keeps what its own syncs found. Leaving
-- a library clears `sync_notices` and `sync_standing`.

-- ---------------------------------------------------------------------------
-- `sync_notices`: one thing a sync told, not yet marked seen. A notice marked
-- seen is deleted.
--
-- * `kind`: what it tells, as the engine names it (`conflict`, `copied_here`,
--   ...).
-- * `key`: which one of its kind, so that a sync telling the same thing again
--   (the same field in conflict, the same note refused) refreshes the notice
--   unseen, keeping its id, instead of adding another. Empty for a kind that
--   has only one.
-- * `rev`: the telling that last told it, from `sync_notice_rev`. Marking a
--   notice seen names the `rev` that was shown, so a notice told again since
--   is not marked with it.
-- * `at`: unix seconds of the sync that last told it.
-- * `data`: what the notice carries, as JSON the engine writes, including the
--   titles of the book and note it belonged to when it was told.
--
-- Bounded: each kind keeps its newest notices only, so a sync that tells many
-- of one kind cannot push out a notice of another.
-- ---------------------------------------------------------------------------
CREATE TABLE sync_notices (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    key  TEXT NOT NULL,
    rev  INTEGER NOT NULL,
    at   INTEGER NOT NULL,
    data TEXT NOT NULL,
    UNIQUE (kind, key)
);
CREATE INDEX idx_sync_notices_rev ON sync_notices(rev, id);

-- ---------------------------------------------------------------------------
-- `sync_notice_rev`: one row counting the syncs that kept notices, so each
-- telling has a greater `rev` than every one before it. Never cleared, so a
-- listing shown before a leave can mark nothing told after it.
-- ---------------------------------------------------------------------------
CREATE TABLE sync_notice_rev (
    id  INTEGER PRIMARY KEY CHECK (id = 1),
    rev INTEGER NOT NULL
);

-- ---------------------------------------------------------------------------
-- `sync_standing`: what the last sync that succeeded found standing, which
-- holds until a later sync finds otherwise. One row, once a sync has
-- succeeded.
--
-- * `needs_update`: 1 when reading stopped at a change this version cannot
--   read.
-- * `blocked`: 1 when reading stopped at a change from a device the server
--   does not list yet.
-- * `files_stopped`, `covers_stopped`: why sending book files, or covers,
--   stopped for the whole library, as the engine names the refusal; NULL when
--   it did not, or when that sync moved no files of the kind.
-- ---------------------------------------------------------------------------
CREATE TABLE sync_standing (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    at             INTEGER NOT NULL,
    needs_update   INTEGER NOT NULL,
    blocked        INTEGER NOT NULL,
    files_stopped  TEXT,
    covers_stopped TEXT
);
