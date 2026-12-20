# Events

A Bookmole library keeps a log of what changes in it: an item added, a reading finished, a
passage marked, a note written, a list reordered. An app reads the log to keep itself up to date
without reading the whole library again, and a script reads it to act on what changed. The log is
the same whether the change was made in the app, by the command line, by an import, by a program
writing to the database directly, or by another of your devices through sync.

The command line reads it with `bookmole events`; the API with `EventsAfter`, `EventCursorNow`
and `WaitForEvents`.

```
$ bookmole events
     1  2026-12-04 09:12:03Z  item added                    item #1 (books)
     2  2026-12-04 09:12:03Z  identifier changed            item #1 (item_identifiers)
     3  2026-12-04 09:40:51Z  reading started               reading #1 (readings)
     4  2026-12-04 21:05:17Z  passage added                 passage #1 (highlights)
     5  2026-12-04 21:06:02Z  item changed                  item #1 (books)  rating
next: `bookmole events --after 9c1f0a64e2b7d815.5.2611714437`
```

Here *Middlemarch* was added with its ISBN, opened, a passage of it marked, and then rated.

## What an event holds

An event says which thing changed and how. It never holds what the thing now says: no title, no
passage text, no note body. To learn what changed, read the thing by its id. The log is therefore
not a second copy of anything private in the library, and it cannot fall out of step with it.

| Field | Holds |
|---|---|
| `seq` | its place in the log; later events have larger numbers |
| `at_ms` | when the write was made, in Unix milliseconds |
| `kind` | what happened, as one word (see below) |
| `entity` | what kind of thing changed: `item`, `reading`, `passage`, `note`, `list`, `copy`, `flashcard`, `rating_scale`, `not_duplicate`, `stored_file`, `shelf` or `device`; `sync` and `library` for the two markers below |
| `id` | the thing's local id, as the rest of the API uses it |
| `key` | for a thing with no id, the key that names it, never text you wrote: a dismissed shelf's source and this library's number for it (`goodreads:3`), a device's id |
| `ref` | its permanent reference, where it has one, the same on every device |
| `table` | the table written |
| `change` | `added`, `changed` or `removed` (`applied` for `sync_applied`, `upgraded` for `library_upgraded`) |
| `fields` | for `changed`, the names of the columns whose values changed |
| `remote` | whether the write came from another device by sync |
| `sync` | for `sync_applied` only: see below |
| `upgrade` | for `library_upgraded` only: `from_version` and `to_version` |

A thing is often kept in more than one table. An item's tags, identifiers and extra fields are
kept apart from the item, so changing a tag is told as `tag_changed` of the item, with `table`
`book_tags`; the `id` is the item's. A note's body and citations are told as `note_changed` of the
note, and a list's entries as `list_changed` of the list. A row moved from one thing to another,
such as a Goodreads id linked to another item, is told to both: once with the `id` it left, once
with the one it joined.

| Entity | Its tables |
|---|---|
| `item` | `books`, `book_tags`, `item_identifiers`, `external_ids`, `item_fields`, `item_reader_values`, `item_relations`, `reading_events`, `book_files`, `device_books`, `item_suggestions`, `book_removals`, `item_refs` |
| `reading` | `readings` |
| `passage` | `highlights`, `annotation_alternatives`, `passage_refs` |
| `note` | `notes`, `note_bodies`, `citations`, `review_ratings`, `note_refs` |
| `list` | `book_lists`, `book_list_entries`, `list_refs` |
| `copy` | `copies`, `copy_places` |
| `flashcard` | `flashcards` |
| `rating_scale` | `rating_scales`, `rating_map` |
| `not_duplicate` | `not_duplicates` |
| `stored_file` | `store_files`, `store_file_places` |
| `shelf` | `dismissed_shelves` |
| `device` | `device_names` |

`device_books` links an item to a copy a reader holds, by the fingerprint KOReader gives the
file; linking a sidecar to an item, or a reader's copy found again, is an `item_changed` of the item.
`item_suggestions` holds the records providers offered for an item; taking or dismissing one is an
`item_changed` too. `item_reader_values` holds what the reader set on an item over what providers
say, and `item_relations` ties two items, such as a part to its whole: a tie is told to both items. `book_removals` is what Recently deleted keeps of an item's removal.

A table added by a newer build of Bookmole than the one reading the log is told with the table's
name as its entity and `other` as its kind.

### What `id` and `ref` mean over time

An `id` names a thing on this device while it exists. Once a thing is deleted for good, its id can
be given to a new thing, so an old event's `id` may name something else now. Read the event's
`ref` to tell them apart: it is the permanent reference the thing had when the write was made
(read before the thing went, for a removal), or, where it had none then, the one it was given
later, as long as it was not deleted in between and the library was not upgraded since. An event
never carries the reference of a later thing that was given the same id. Say *Romola* has the id
7 and is deleted for good, and *Silas Marner* is added and given 7 in its place: the events of
*Romola* keep the reference *Romola* had, or none, and never *Silas Marner*'s.

## Kinds

| Kind | When |
|---|---|
| `item_added` | an item is added |
| `item_changed` | anything of an item changes: its title, rating, cover, extra fields, files |
| `item_removed` | an item goes to Recently deleted (`change` is `changed`), or is deleted for good (`removed`) |
| `item_restored` | an item comes back from Recently deleted |
| `reading_started` | a reading is begun |
| `reading_put_down` | a reading is put down |
| `reading_picked_up` | a reading put down or finished is taken up again |
| `reading_finished` | a reading is finished |
| `reading_changed` | anything else of a reading: its page, its dates |
| `reading_removed` | a reading is deleted |
| `passage_added`, `passage_changed`, `passage_removed` | a passage is marked, changed or removed |
| `note_created`, `note_changed`, `note_removed` | a note is written, changed or removed |
| `list_changed` | a list is made, renamed, removed, or its entries change |
| `copy_changed` | a copy of an item's file is made, moved or removed |
| `flashcard_changed` | a flashcard is made, changed or removed |
| `identifier_changed` | an ISBN or other identifier of an item changes |
| `tag_changed` | a tag is put on an item or taken off |
| `annotation_alternative_changed` | an annotation set aside when two versions of a passage met |
| `ref_changed` | a permanent reference is given to something |
| `sync_applied` | a page of changes from another device was applied (see below) |
| `library_upgraded` | the library was brought up to a newer layout when it opened (see below) |
| `other` | any other write; `table` and `change` say what it was |

One action in the app can write more than once, and then it is told more than once. Deleting an
item moves it to Recently deleted and then removes it, so it is two `item_removed` events, the
first `changed`, the second `removed`. Opening a reading for the first time and setting its page
is `reading_started` and then `reading_changed`. A client should treat each event as "look at
this thing again", not as a count of actions.

Some columns are kept by Bookmole itself: a sorting form of the title, the size of a cover, the
time of the last write. A write that changes only those tells nothing, and they are never named in
`fields`. A write that changes nothing at all tells nothing either.

A few tables are never told of: which source gave each field of an item (the item's own change is
told), the index of links and block ids read from note bodies (the note's own change is told),
sync's records of what was folded together or removed for good (the things folded or
removed are told), and Bookmole's own records of work it has done, such as the readers paired with
this library. Every table is either told of or named as never told of, with a reason; a test fails
when a new table is neither.

## Cursors

A cursor is where a reader stopped, written like `9c1f0a64e2b7d815.5.2611714437`. Ask for the
events after it, and keep the `next` cursor each page gives back to ask from next time. A page holds at most
1,000 events and is never more than one asked for; when it is full, ask again from its `next`.

`EventCursorNow` gives a cursor at the newest event, for a reader that cares only about what
happens from now on. `EventsAfter` with no cursor reads from the oldest event kept.

The first part names the library's log, so a cursor from another library is not read as if it were
this one's. The second is the `seq` of the last event read. The third is a check drawn at random
for that event, so a cursor still names the same event when the library is restored from an older
backup and its `seq` numbers are given again to new events. A cursor with no third part names the
start of the log, before any event kept.

## How long events are kept

Events are kept for 30 days, and the newest 1,000 are kept however old they are. Older ones are
removed when the library opens and, a little at a time, as new ones are written.

A cursor older than what is kept, or one from another library, gets the error
`cursor_expired`, whose detail holds the oldest cursor kept:

```json
{"code": "cursor_expired", "message": "…", "detail": {"now": "event_cursor", "oldest": "9c1f0a64e2b7d815.4119"}}
```

A cursor whose event is gone for another reason, such as a library restored from a backup taken
before it, gets the same error.

A reader that gets it has missed something: it should read again whatever it keeps of the library,
then carry on from `oldest`. On the command line:

```
$ bookmole events --after 9c1f0a64e2b7d815.5.2611714437
Error: the events after that cursor are no longer kept, or it is another library's — `bookmole events --after 9c1f0a64e2b7d815.4119` reads all that is kept
```

## Waiting for events

`WaitForEvents` answers as soon as there is an event after the cursor, or with an empty page when
its `timeout_ms` (at most 60,000) runs out. Ask again from the `next` it gives. A change made in the
same program wakes it as the write is committed. A change made by another program writing to the
same library is seen within a fifth of a second: the waiter checks whether the database has been
written, without reading the log, five times a second.

`bookmole events --follow` does the same until it is interrupted, printing each event as it is
written. With `--json` each page is printed as one line of JSON. After each page, and when it is
interrupted, it prints the cursor to carry on from to stderr.

## When the log cannot be kept

A library opened by a version of Bookmole that wrote no events, or one whose tables a newer version
changed, has its event triggers put back when it opens. If that fails and some table would change
without being told of, the library does not open: the error says the event log could not be kept,
rather than letting changes go untold. A library last opened by a newer Bookmole keeps that
version's triggers.

## Changes from other devices

When sync brings changes made on another of your devices, each is told like a change made here,
with `remote` true. Say *Middlemarch* is added on a laptop; on the phone, after it syncs:

```
    12  2026-12-04 21:30:44Z  item added                    item #7 (books)  [from another device]
    13  2026-12-04 21:30:44Z  sync applied                  events 12 to 12: item  [from another device]
```

The `id` is the phone's own; the `ref` is the same on both.

Each page of changes sync applies ends with one `sync_applied` event. Its `sync` holds the first
and last `seq` of the events that page wrote and the entities they tell of, so a client can wait
for it and then look again once, instead of after every event.

Each change that arrives is told exactly once. A page is applied in one transaction with its
events: if applying it fails part-way, neither the changes nor their events are kept, and when it
is applied again they are told then. Changes this device made itself are never told again when
they come back from the server.

Rarely, sync's own machinery ends the transaction while a page is being applied. What the page
wrote after that point is kept, but it is no longer marked as another device's, and other
programs may write in between. Bookmole then writes a `sync_applied` with `uncertain` true in its
`sync`, covering the events from the start of the page to that moment, and applies the page
again. In that range, an event marked local may in fact have come from another device; an event
marked remote always did. A client that cares should look again at everything the range names.

## When the library is upgraded

A newer Bookmole may change how the library is laid out the first time it opens it. What that
upgrade rewrites is not told event by event. Instead, once it is done, one `library_upgraded`
event says the layout went from `from_version` to `to_version`. A client that keeps anything of
the library should read it all again, as it would after `cursor_expired`. A new library tells
none, and opening one that is already up to date tells none.

An upgrade may also delete things for good without telling of each, which frees their ids. So an
event written before a `library_upgraded` keeps only the reference it was written with, and is
never given one found later.

## From the API

```json
{"method": "event_cursor_now"}
{"method": "events_after", "params": {"cursor": "9c1f0a64e2b7d815.5.2611714437", "limit": 100}}
{"method": "wait_for_events", "params": {"cursor": "9c1f0a64e2b7d815.5.2611714437", "timeout_ms": 30000}}
```

`event_cursor_now` answers with the cursor as text; the other two with a page:

```json
{
  "events": [
    {
      "seq": 6,
      "at_ms": 1796424647378,
      "kind": "reading_finished",
      "entity": "reading",
      "id": 1,
      "key": null,
      "ref": null,
      "table": "readings",
      "change": "changed",
      "fields": ["status", "finished_at"],
      "remote": false,
      "sync": null,
      "upgrade": null
    }
  ],
  "next": "9c1f0a64e2b7d815.6.390517642"
}
```

A client should accept kinds and `change` values it does not know: a newer Bookmole may tell of
more.
