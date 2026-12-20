# Links in notes

A note is a markdown file in the vault. Bookmole reads the links in it, whichever editor wrote
them, and keeps an index of them beside the library: what each link names, where in the body it
sits, and which notes link to each item, passage, note and list. The index is read again from
the file whenever the note changes, in Bookmole or in another editor, so adding, removing or
moving a link is enough. Bookmole changes a note's text only when asked to: linking an unlinked
mention of another note's title turns that mention into `[[Title]]`, or `[[Title|as written]]`
when the case differs. It never rewrites a link already there and never adds a block id.

## The forms Bookmole reads

By title, as most markdown note apps write them:

| Written | Links to |
|---|---|
| `[[Dorothea]]` | the note titled *Dorothea* |
| `[[Dorothea\|Miss Brooke]]` | the same note; the text after `\|` is only what is shown |
| `[[Dorothea#Marriage]]` | the heading *Marriage* in that note |
| `[[Dorothea#^ardour]]` | the block `ardour` in that note (see below) |
| `[[Dorothea#Marriage\|her choice]]` | the heading, shown as *her choice* |
| `[[Dorothea\\|Miss Brooke]]` | the same as `[[Dorothea\|Miss Brooke]]`: inside a table, the backslash keeps the pipe from ending the cell |
| `[[#Marriage]]` | a heading in the note the link is written in |
| `![[Dorothea]]` | an embed: any of the above with `!` in front |

A title is matched with the case of ASCII letters ignored: `[[dorothea]]` reaches *Dorothea*,
but other letters must match as written, so `[[élan]]` does not reach *Élan*. A link to a title
no note has yet is kept, and reaches the note as soon as one with that title is written, here or
on another device.

By reference, as a markdown link whose address is a `bookmole://` link:

| Written | Links to |
|---|---|
| `[the growing good](bookmole://passage/<ref>)` | a passage |
| `[Middlemarch](bookmole://item/<ref>)` | an item |
| `[Dorothea](bookmole://note/<ref>)` | a note |
| `[Victorian novels](bookmole://list/<ref>)` | a list |
| `[Dorothea](bookmole://note/<ref>#Marriage)` | a heading, or `#^block` a block, in a note |
| `![the growing good](bookmole://passage/<ref>)` | an embed of the passage |
| `[quoted](bookmole://note/<ref>#^p-<passage ref>)` | the block in a note that quotes a passage, and that passage (see below) |

A reference is the 26 letters and digits that name one row on every device and for good (see
[References](query.md#references)); `bookmole ref passage 12` prints the link for passage 12.
A link by reference keeps reaching the same row when it syncs to another device, and when two
items are merged and the passage it names is folded into its twin. A reference not known here
yet, perhaps because it has not synced, is kept and reached once it arrives. A link whose kind
this version does not know is kept as written and listed, not dropped. A query string
(`?…`) after the reference is ignored; a `#` fragment after it is kept. Markdown links to
anything other than `bookmole://` are not part of the index.

## Blocks

A block id is a `^` and letters, digits and hyphens ending a paragraph or a list item, after a
space or on the block's last line by itself:

```
Her full nature spent itself in channels which had no great name on the earth. ^channels
```

`[[Finale#^channels]]` then links to that paragraph. A `^` ending a line in the middle of a
paragraph is text, as is one in a heading. Bookmole reads block ids, and shows where a linked
block sits, but never writes one into a note.

A block whose id is `p-` and a passage's reference stands for that passage. If the note *Finale*
quotes a passage and marks it

```
> But the effect of her being on those around her was incalculably diffusive. ^p-<ref>
```

then `[[Finale#^p-<ref>]]` is a link to the note *Finale* and also a link to the passage, and is
listed among the backlinks of both. So is `[…](bookmole://note/<Finale's ref>#^p-<ref>)`. When Bookmole itself writes a link to a passage, it writes
`[text](bookmole://passage/<ref>)`.

## What is not read

Code is found as CommonMark finds it, and nothing in code is a link: not in a fenced block
(```` ``` ```` or `~~~`, with or without a language after it), not in a block indented four
spaces, and not in an inline code span (`` `[[Dorothea]]` ``). A code span ends with its
paragraph, list item or heading, and a backtick after a backslash (`` \` ``) opens none. Code
inside a link's text leaves it a link: `` [the `growing` good](bookmole://passage/<ref>) ``.

A backslash before a link's `[` makes it text: `\[[Dorothea]]` is no link, and `\![[Dorothea]]`
is a link but not an embed. Inside a link's text `\]` is a bracket, not its end. Where brackets
are nested, as in `[[[[Dorothea]]]]`, the innermost `[[Dorothea]]` is the link and the brackets
around it are text. A link must sit on one line. Text that only looks like part of a link, such
as `[[` with no `]]`, is left alone. A byte order mark opening the file is not text.

## Seeing links

```
bookmole links Finale                     what "Finale" links to, and what links to it
bookmole backlinks passage <ref>          the notes that link to a passage
bookmole backlinks item middlemarch       … to an item, by id, reference, ISBN or title
bookmole backlinks note Dorothea          … to a note, by id, reference or title
bookmole backlinks list 3                 … to a list
```

Each takes `--json`. `backlinks` takes an id, a reference or a `bookmole://` link of its kind.
In the API, `NoteLinksOut` lists a note's links in body order, with each one's position in the
body, and `BacklinksTo` lists the links that reach an item, passage, note or list, with the
note each is written in.

In queries, `links-to:` and `links-from:` follow links among notes, and `links-from:` among
passages and items finds what notes link to; see [query.md](query.md).
