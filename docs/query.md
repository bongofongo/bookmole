# Queries

One small language finds things in a Bookmole library. The same text works in the command line
(`bookmole query`), in the API (`Query` and `ParseQuery`) and in any app built on it.

A query looks in one of three places, its **scope**:

- **items**: the books, papers and other things in the library;
- **passages**: the passages marked in them (highlights, with any annotation);
- **notes**: the notes in the vault.

```
author:eliot year:1850..1880 -state:finished
```

finds items by an author whose name contains "eliot", first published between 1850 and 1880, that
you have not finished. *Middlemarch* (1871) is one.

## The shape of a query

| You write | It finds |
|---|---|
| `dorothea` | free text: the word anywhere it is searched (see below) |
| `dorot*` | words that start with `dorot` (in passages and notes; see below) |
| `"unhistoric acts"` | the words in this order |
| `title:middlemarch` | a field holding a value |
| `title:"the mill"` | a value with spaces, in quotes |
| `a b` | both `a` and `b` |
| `a OR b` | either; `OR` is written in capitals |
| `-a` | leaves out what `a` finds |
| `(a OR b) c` | parentheses group |
| `field:(…)` | a query of another scope, for fields that take one |

The space between terms binds tighter than `OR`, so `a b OR c` means `(a b) OR c`: both `a` and
`b`, or else `c`. Write `a (b OR c)` for `a` with either of the others. Use parentheses when in
doubt; they cost nothing. Field names are case-blind and have aliases, so
`Authors:Eliot` is read as `author:Eliot`.

Inside quotes, `\"` is a quote and `\\` is a backslash. Everything else is taken as it is, so
`"100% pure"` looks for the percent sign and `title:"Who's afraid"` for the apostrophe.

Free text works differently in each scope:

- **items**: a word or phrase is found anywhere inside the title, authors, series or ISBN, case
  and accents ignored, so `eliot` finds George Eliot's books and `march` finds *Middlemarch*. A
  trailing `*` changes nothing there. Text of fewer than three letters is looked for in the
  title, authors and series only, and more slowly.
- **passages** and **notes**: a word matches a whole word of a passage's text, its app's note or
  your annotation, or of a note's title or body, case ignored and endings folded (`vocations`
  finds *vocation*). A trailing `*` matches words that start with what comes before it. Several
  words must all be there; a phrase in quotes must be there in that order.

Free text with no letters or digits in it (`"..."`) finds everything.

A query holds at most 256 terms (words, phrases and fields, those of its sub-queries included), or
fewer when many of them follow links or references. It nests at most 6 deep: each `(`, each `-` and
each sub-query is a level inside the one around it. One word or value holds at most 4,096 bytes,
and all of them together at most 16,384.

### Canonical text

Every query has one canonical form: canonical field names, single spaces, the fewest parentheses
that keep its meaning and quotes only where they are needed. `ParseQuery` returns it, and it is
what a saved query should keep. `Authors:eliot  (dorothea)` reads back as `author:eliot dorothea`.

## Numbers and dates

Fields that take a number (`year`, `page`) accept:

| You write | It finds |
|---|---|
| `year:1871` | exactly 1871 |
| `year:1850..1880` | 1850 to 1880, both included |
| `year:1850..` / `year:..1880` | from 1850 / up to 1880 |
| `year:>1850`, `year:>=1850`, `year:<1880`, `year:<=1880` | comparisons |
| `year:..` | any value at all: the field is filled in |

Fields that take a date (`added`, `marked`, `created`, …) accept days, months and years, and the
same ranges and comparisons:

| You write | It finds |
|---|---|
| `marked:2024` | any time in 2024 |
| `marked:2024-03` | any time in March 2024 |
| `marked:2024-03-05` | that day |
| `marked:today`, `marked:yesterday` | that day |
| `marked:7d` | the last 7 days, today included; also `2w`, `3m`, `1y` |
| `marked:2023..2024-06` | from the start of 2023 to the end of June 2024 |
| `marked:>2024-03` | after March 2024 |
| `marked:<=2024` | up to the end of 2024 |

A day is a calendar day where you are: the caller says what today is and how far its zone is from
UTC. On the command line that is `--utc-offset` in minutes (`--utc-offset 60` for an hour east);
without it, days are cut in UTC.

A KOReader or Kindle passage carries the time its own clock showed, with no zone. That is already
your clock, so `marked` reads it as written, wherever you are now. Every other passage is dated by
an instant (the one its app recorded, or when it was added to the library if it has none), which
falls on the day it was where you are.

## Items

Removed items are left out unless the query names `removed`.

### Fields of items

| Field | Aliases | Value | Finds items |
|---|---|---|---|
| `kind` | | one word | of this kind, as the item shows it (the kind you gave it, else the one its sources give): `kind:book`, `kind:paper` |
| `title` | | text | whose title contains it |
| `author` | `authors` | text | with an author whose name contains it |
| `tag` | `tags` | text | with this tag, whole and case-blind |
| `year` | | number | first published in that year, or published if that is all that is known |
| `lang` | `language` | text | in this language: `lang:en` also finds `en-GB` |
| `series` | | text | whose series contains it |
| `publisher` | | text | whose publisher contains it |
| `isbn` | | an ISBN | with this ISBN, written as 10 or 13 digits, with or without hyphens |
| `doi` | | a DOI | with this DOI: `doi:10.1000/182`, or a doi.org link |
| `arxiv` | | an arXiv id | with this arXiv id: `arxiv:2401.00001` |
| `zotero` | | a Zotero item | linked to this Zotero item: `zotero:users/42/items/ABCD2345`, or a `zotero://select/…` or zotero.org link in quotes |
| `citekey` | `citation-key` | text | cited by this key, case-blind: `citekey:eliot1871` |
| `list` | | text | on the list of this name, whole and case-blind |
| `state` | | `reading`, `finished`, `put-down` or `unread` | whose current reading is in this state; `unread` is never opened |
| `started` | | date | with a reading started then |
| `finished` | | date | with a reading finished then |
| `added` | | date | added to the library then |
| `removed` | | date | removed then; `removed:..` finds every removed item |
| `copy` | | `file`, `print`, `app` or `none` | of which you have a copy in this form now; `none` is no copy you have now (a copy you no longer have does not count) |
| `has` | | `cover`, `notes`, `passages` or `file` | that have one |
| `ref` | | a reference | named by this permanent reference: `ref:3f…`, or `ref:bookmole://item/3f…` |
| `passage` | `passages` | a passages query | with a passage the sub-query finds |
| `note` | `notes` | a notes query | with a note the sub-query finds |
| `part-of` | | an items query, or a reference | that are a part of an item the sub-query finds, or of the item this reference names |
| `has-part` | | an items query, or a reference | that have a part the sub-query finds, or the item this reference names as a part |
| `links-from` | | a notes query, a title, or a note's reference | linked to (by `bookmole://item/…`) from a note the sub-query finds, or from the note of this title or reference |

Examples:

```
middlemarch
author:eliot -kind:poem
tag:victorian state:unread copy:print
passage:(marked:30d)              items with a passage marked in the last 30 days
note:(kind:question) -state:finished
passages:()                       items with any passage at all
```

Sorts: `relevance`, `changed` (the default without free text: most recently changed first),
`title`, `progress` (furthest through first), `author`, `year` (newest first).

## Passages

Passages of removed items are left out unless an `item:(…)` sub-query names `removed`. This
holds wherever a passages query appears on its own, so `cites:(colour:yellow)` among notes does
not count a note that cites only a passage of a removed item, while `cites:(item:(removed:..))`
finds it. An item's own passages, in `passage:(…)` and `has:passages`, go with the item: a
removed item that a query names `removed` to find is found by its passages too, so
`removed:.. passage:(colour:yellow)` finds it.

### Fields of passages

| Field | Aliases | Value | Finds passages |
|---|---|---|---|
| `item` | `book` | an items query, or a reference | in an item the sub-query finds, or the item this reference names |
| `colour` | `color` | one word | marked in this colour: `colour:yellow` |
| `origin` | | one word | marked in this app: `koreader`, `apple-books`, `kindle`, `kindle-app`, `preview`, `zotero`, `user` |
| `marked` | | date | marked then |
| `page` | | number | on this page |
| `label` | `page-label` | text | on the page the document numbers so, whole and case-blind: `label:xiv` |
| `mark` | | `highlight`, `underline`, `strikeout`, `note` or `text` | marked this way, where the app that marked it said |
| `has` | | `note`, `annotation` or `citation` | with a note from the app that marked it, an annotation of yours, or a note citing it |
| `ref` | | a reference | named by this permanent reference, bare or as `bookmole://passage/…` |
| `cited-by` | | a notes query | cited by a note the sub-query finds |
| `links-from` | | a notes query, a title, or a note's reference | linked to from a note the sub-query finds, or from the note of this title or reference: by `bookmole://passage/…`, by `[[Title#^p-…]]`, or by `bookmole://note/…#^p-…` |

Examples:

```
item:(middlemarch) colour:yellow
"unhistoric acts"
item:(author:eliot) marked:2024 -has:annotation
cited-by:(kind:question)
links-from:"Finale"                the passages the note “Finale” links to
```

Sorts: `relevance`, `marked` (the default without free text: newest first), `item` (by title, then
page), `page`.

## Notes

No note is left out because of its item: a note about a removed item is still found by free text
and by the fields below. `item:(…)` is an items query, though, and leaves removed items out like
any other, so `item:(mill)` finds no note about a removed *The Mill on the Floss* until it names
`removed`: `item:(mill removed:..)`.

### Fields of notes

| Field | Aliases | Value | Finds notes |
|---|---|---|---|
| `kind` | | one word | of this kind: `kind:question` |
| `title` | | text | whose title contains it |
| `item` | `book` | an items query, or a reference | about an item the sub-query finds, or the item this reference names |
| `links-to` | | a notes query, a title, or a reference | that link to a note the sub-query finds; to the notes with this title, by the title, by a reference to them, or (from the note itself) by `[[#Heading]]`, or, with no note of that title yet, by the title alone; or to what this reference names, bare or as `bookmole://<kind>/…`. A title or reference may end in `#Heading` or `#^block` to find only links to that place |
| `links-from` | | a notes query, a title, or a note's reference | linked to from a note the sub-query finds, or from the note of this title or reference |
| `cites` | | a passages query | citing a passage the sub-query finds |
| `created` | | date | created then |
| `changed` | | date | last changed then |
| `has` | | `links`, `backlinks` or `parts` | that hold a link of any kind, are linked to from another note (by title or reference), or have more than one part |
| `ref` | | a reference | named by this permanent reference, bare or as `bookmole://note/…` |

A link written with a reference that was folded into another is a link to what the other names.
Where a reference names nothing here, `links-to` finds the links written with it, and with those
folded into it.

Examples:

```
item:(middlemarch) kind:question
links-to:"Casaubon"
links-to:"Casaubon#Key to all mythologies"
links-to:bookmole://passage/3f…    notes that link to this passage
links-from:(item:(author:eliot)) -has:backlinks
cites:(colour:yellow) changed:1y
```

Sorts: `relevance`, `changed` (the default without free text: most recently changed first),
`created` (newest first), `title`.

## Order and pages

With free text, rows come best match first unless a sort is asked for; without it, in the scope's
default sort. Rows that tie keep a fixed order, so the same query always gives the same rows in
the same order.

A page holds 1 to 500 rows. Each page but the last comes with a cursor; pass it back to get the
next page. A cursor belongs to its scope, query and sort, and is refused for any other.

A cursor marks a place in the order, not a snapshot. A row whose place in the order does not
change between pages is neither repeated nor skipped. A row that changes in between can be: with
`--sort changed`, an item edited after the first page moves to the top, so later pages skip it
if it was not listed yet; with relevance, a passage whose text changed can move past the cursor or back
before it. Rows added in between show up if they fall after the cursor.

```
bookmole query --passages 'item:(middlemarch)' --limit 50
bookmole query --passages 'item:(middlemarch)' --limit 50 --cursor <the cursor it printed>
bookmole query --notes 'kind:question' --json
```

`--json` prints the page as the API returns it: `canonical`, `sort`, `rows` and `next`.

## When a query is wrong

A query that cannot be read is refused with what is wrong and where, never answered with nothing:

```
$ bookmole query 'grief shelf:read'
Error: there is no field `shelf`
  grief shelf:read
        ^^^^^
```

Other refusals name a field of another scope (``"`colour` is not a field of items; it belongs to
passages"``), a value of the wrong shape (``"`year:soon` does not work: year takes a whole number,
…"``), a date past the calendar (`added:9999`), a range that ends before it starts, an unclosed
`(` or `"`, an `OR` or `-` with nothing to work on, and a field with no value. `ParseQuery`
finds all of these without running the query. The one thing it cannot check is a range with a
relative end, such as `added:2030..7d`, which needs today to place; running the query refuses
that one.

A query built as a tree rather than typed is checked the same way: its field names must be
fields of its scope, its values must have their field's shape, a `word` must be one word, and an
`and` or `or` must hold something. Values are taken as they are and quoted when printed, so a
value can never become an operator.

## References

A permanent reference names one item, passage, note or list on every device and for good. It is
26 letters and digits, and a link carries it as `bookmole://<kind>/<reference>`.
`bookmole ref <item|passage|note|list> <id>` (or `EnsureRef` in the API) prints one, making it
the first time; nothing is given one until something asks. `ref:` takes the reference bare or
as a link of the scope's own kind, and `item:` takes one naming an item. Case does not matter,
and `i`, `l` and `o` are read as `1`, `1` and `0`. A reference this library holds nothing for
finds nothing; it may name something not yet synced here. Like any other field, `ref:` among
items finds a removed item only alongside `removed`.

Links in notes, and the forms Bookmole reads, are described in [links.md](links.md).
