-- Books are looked up by their ISBNs however they are spelt.
--
-- An ISBN is kept as it was typed, so a book is found by its ISBN as it
-- compares: what follows the last colon, without hyphens or white space, in
-- capitals (`isbn_spelling_sql` in storage/books.rs writes that expression).
-- Saving a book and joining the books that share an ISBN asked that of every
-- row of `books` until now. Each index holds one column's spelling, written
-- exactly as `isbn_spelling_sql` writes it for that column: SQLite uses an
-- index on an expression only for a query that names the same expression.
-- Nothing is unique, and an ISBN no book holds is not indexed.
CREATE INDEX idx_books_isbn_10_spelt ON books(upper(replace(replace(replace(replace(replace(replace(substr(isbn_10, length(rtrim(isbn_10, replace(isbn_10, ':', ''))) + 1), char(45), ''), char(32), ''), char(9), ''), char(10), ''), char(12), ''), char(13), ''))) WHERE isbn_10 IS NOT NULL;
CREATE INDEX idx_books_isbn_13_spelt ON books(upper(replace(replace(replace(replace(replace(replace(substr(isbn_13, length(rtrim(isbn_13, replace(isbn_13, ':', ''))) + 1), char(45), ''), char(32), ''), char(9), ''), char(10), ''), char(12), ''), char(13), ''))) WHERE isbn_13 IS NOT NULL;
