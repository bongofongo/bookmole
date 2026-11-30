-- What the reader calls each device of a synced library. The sync server lists
-- a library's devices by key alone, so without a name a reader cannot tell
-- which one to remove.
--
-- * `device_id` is the device's id as the sync server lists it: 32 lowercase
--   hex digits.
-- * `name` is what the device was last called. A device names itself when it
--   creates or joins a library, and the reader can rename any device from any
--   other; the latest name wins.
--
-- Synced. A removed device keeps its row, since the server goes on listing it.
-- Leaving a library clears the table: the names are that library's.
--
-- Nothing to back-fill: a device that synced before this names itself at its
-- next sync, from the name it was given then.
CREATE TABLE device_names (
    device_id TEXT PRIMARY KEY NOT NULL,
    name      TEXT NOT NULL
);
