# Drop-in dir for real PDFs

Copy one or more `.pdf` files here and
`bookmole::pdf::tests::a_real_pdf_reports_a_plausible_length` reads every
one of them. `crates/engine/tests/real_pdfs.rs` reads them too
and prints, for each, the identifiers it names and where, whether it states a
title, and how many of its annotations were read and how many of those have no
text, then each annotation's page, page label, kind, words and note, to be read
against the page; it is a measurement, offline, and asserts only that nothing
panics.
`crates/cli/tests/pdf_helper.rs` reads each one through the PDF helper and
asserts that every reading equals the same reading in-process, and reads
three public books (`d2l-en.pdf`, `RLbook2020.pdf`, `stacks-book.pdf`) whole
when they are here. Set `BOOKMOLE_REAL_PDFS` to folders separated as in
`PATH` to read PDFs from somewhere else instead.
Anything here except this README and `.gitkeep` is **gitignored**
— your books never get committed.

With poppler-utils installed,
`cargo test -p bookmole --test real_pdfs -- --ignored --nocapture` reads the
same marks a second way: it prints how many highlights, underlines and
strike-outs have the words `pdftotext -bbox` places under their quads, and each
one that differs.

## Why this exists at all

`pdf.rs` generates its own synthetic documents, and they cover *shape*: a page
count, a title, an absent `/Info`, a document with no catalog, a truncated
file. What they do not cover is a **cross-reference stream** with the page tree
inside a compressed object stream, which is what essentially every PDF written
since 1.5 actually is — and building one by hand would mean writing a Flate
encoder into a test fixture to prove that a dependency can read its own format.

So the shape coverage is committed and the realism coverage is a drop-in, the
same split `crates/engine/tests/fixtures/koreader/real/` uses and the same one
`corpus/` uses at a larger scale.

## Absence is loud

With no `.pdf` here the test prints

```
SKIPPED: a_real_pdf_reports_a_plausible_length — no .pdf in …
```

and passes. With `BOOKMOLE_REQUIRE_FIXTURES=1` set it **fails** instead.
That is the rule every fixture-gated test in the engine follows: a test that
returns silently when its fixture is missing is green without asserting
anything, which `epub.rs` did for months.

Do not set `BOOKMOLE_REQUIRE_FIXTURES=1` globally in CI — this directory is
absent by design there, exactly like the KOReader `real/` one.
