-- ---------------------------------------------------------------------------
-- `item_candidates.retry_wait` and `retry_due`: not synced, like their table.
-- When a provider was asked about an identifier and failed (an error, an
-- answer too large or unreadable, no answer in time), `retry_wait` is how
-- long, in seconds, it then waits to be asked about again: an hour after the
-- first such failure, doubling after each, to at most 30 days. `retry_due` is
-- when that wait ends, in Unix seconds: the time of the failure plus the
-- wait. Asking nobody (no provider's turn was free, a provider had asked to
-- be left alone, none is switched on) leaves both as they are, so an
-- identifier already due stays due. A `retry_due` further off than
-- `retry_wait` from now was written under a clock since set back, and is due.
-- An answer removes the row, and with it the wait.
--
-- NULL where no attempt has failed since these columns were added, so a row
-- from before them is asked about as soon as it was then.
-- ---------------------------------------------------------------------------
ALTER TABLE item_candidates ADD COLUMN retry_wait INTEGER;
ALTER TABLE item_candidates ADD COLUMN retry_due INTEGER;
