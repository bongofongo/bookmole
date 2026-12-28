-- ---------------------------------------------------------------------------
-- When a passage was marked, as the query language sorts and filters passages
-- by it (`marked:`, and the default order): the source's own stamp, else when
-- the row was stored. The expression must stay exactly the one the engine
-- writes (`marked_sql`), or SQLite does not use the index. Only a date-shaped
-- stamp reaches strftime: it reads 'now' as the present, which an index
-- refuses. Indexes only.
-- ---------------------------------------------------------------------------
CREATE INDEX idx_highlights_marked ON highlights
    ((COALESCE(CASE WHEN ko_datetime GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*'
                    THEN CAST(strftime('%s', ko_datetime) AS INTEGER) END, created_at)), id);
