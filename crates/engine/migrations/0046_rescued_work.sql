-- `books.rescued_from`: synced. On a book made to hold rescued work, the title
-- of the book removed for good that the work was written on: work a device
-- wrote that the device removing the book never saw is moved, when the removal
-- reaches it, to a new book in Recently deleted, which every device then
-- shows. Written once, when that book is made, and kept if it is restored.
-- NULL for every other book, and for a book made so before this version, whose
-- making no row records but a notice the reader may have dismissed.
ALTER TABLE books ADD COLUMN rescued_from TEXT;
