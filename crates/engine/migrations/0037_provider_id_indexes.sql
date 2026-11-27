-- Books are looked up by their Open Library and Google Books ids.
--
-- Two books with neither ISBN that share a provider id may be one book, and
-- the reader is told so. Asking that about the few books a sync just brought
-- in read every row of `books` once per id until now. Plain indexes, so the
-- question costs a lookup; nothing is unique, and an empty id is indexed like
-- any other and never matched.
CREATE INDEX idx_books_openlibrary_key ON books(openlibrary_key);
CREATE INDEX idx_books_googlebooks_id  ON books(googlebooks_id);
