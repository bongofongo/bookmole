-- ---------------------------------------------------------------------------
-- The references folded into another, found from the one they were folded
-- into: what a row's backlinks follow, since a link may be written with a
-- name of any row folded into it. The primary key serves the other way.
-- Indexes only.
-- ---------------------------------------------------------------------------
CREATE INDEX idx_folded_refs_into ON folded_refs(into_ref);
