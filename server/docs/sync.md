# Sync

How an app keeps places, bookmarks, highlights, favorites, finished books, the
reading history and some of its settings the same on every device. Read and
starred articles are not part of it: they travel through the Google Reader
interface (`/api/greader.php`).

All bodies are JSON. Every request but the first carries
`Authorization: Bearer <token>`.

## Signing in

`POST /sync/sign-in` `{"name", "password", "device"}` →
`{"token", "books", "feeds"}`

`device` is what people will see in the list of their devices. `books` is always
true, `feeds` what the account is called in the Google Reader interface. An app
keeps the token and forgets the password. The token is also accepted as the password for
OPDS (Basic) and for Google Reader (`ClientLogin`). 401: wrong name or password,
429: too many tries, wait ten minutes. A token that was taken back answers 401.

`POST /sync/sign-out` `{}` with the token ends it.

## Sending and asking

`POST /sync`

```json
{ "since": 41, "clock": 1700000000000,
  "changes": [{ "doc": "book:…", "kind": "place", "id": "", "at": 1700000000000, "value": { … } }] }
```

```json
{ "now": 44, "more": false, "changes": [ … ] }
```

- `since` is the `now` of the last answer, 0 the first time. It is a counter of
  the server and says nothing about the time of day. While `more` is true, ask
  again with the new `now`.
- `clock` is what the device's clock says while it sends (ms since 1970). When it
  is wrong by more than a minute, the server corrects the times it is sent.
- `changes` in the answer: everything new since `since`, also what was just sent,
  and what counts instead of anything sent that was too old.
- `refused`: places in the sent list (from 0) of what the server will never take.
  Drop them.
- `takes` in the request: `["send"]` from an app that loads the books sent to it.
  The answer then has `device`, what this device is called in changes of the kind
  `send`, and `devices`, all of the account that do so, each as `[device, name]`.
- `again`: true when the server knows less than the app does, because an older
  copy of it was put back. The answer starts from 0. Send everything you have
  once more.

At most 2000 changes and 4 MB per request (413), 16 KB per value, 200,000 things
per account.

## Changes

| | |
|---|---|
| `doc` | `book:<uuid>` as in OPDS, `file:<sha256>` for a file that is only on a device, `article:<number>`, the Google Reader id in decimal, `app:settings` for settings |
| `kind` | `place`, `mark`, `favorite`, `finished`, `opened`, `send`; for `app:settings` only `setting` |
| `id` | the mark, 1 to 64 of `A-Z a-z 0-9 - _`, chosen at random by the device that makes it; for `send` the `device`; for `setting` its name, up to 200 visible ASCII letters; `""` for the other kinds |
| `at` | when it happened, ms since 1970 |
| `value` | see below; `null` takes it back, and that is remembered |

For each `doc`, `kind` and `id` the newest `at` counts; at the same moment the
greater JSON text. So it does not matter in which order changes arrive, and
sending one twice changes nothing: repeat a request that got no answer.

An app changing something it already knows an `at` of uses the larger of its
clock and that `at` + 1, so that a slow clock cannot lose what its user just did.
It takes over what the server answers, except where it has something newer
waiting to be sent.

**`favorite`, `finished`, `opened`**: `true`. `at` is when.

**`send`**: `true` asks the device `id` to load the book, only for `book:`. The
device answers with `null` once it has it.

**`setting`**: text. Ours are `menu` (the pages in their order, as JSON, hidden
ones with a `-` in front), `library` (its `sort` and whether it shows `series`,
as JSON) and `fulltext:<feed>` (`1` for a feed whose articles load their full
text). An app takes only the names it knows.

**`place`**

| | |
|---|---|
| `c` | the chapter: its number in the spine, from 0 |
| `f` | how far into the chapter, 0 to 1 |
| `q` | up to 64 letters of the text there |
| `all` | how far into the book, 0 to 1 |
| `own`, `by` | the exact place in the words of the program `by` |

Of an article, `c` is 0, and there is no place at its start or once it was read
to its end. PDF files and comics have `p` (the page, from 0) and `all` instead.
To find a place: `own` when `by` is the same program, else look for `q` in
chapter `c` near `f`, else `f`, else `all`.

**`mark`**: a place, and

| | |
|---|---|
| `type` | `bookmark` or `highlight` |
| `text` | the marked words |
| `note` | what the reader wrote |
| `color` | `blue`, `yellow`, `green` or `pink` |

## Comics for small screens

`/opds/download/<id>/cbz/?fit=1264x1680` gives a comic whose pages are no larger
than that screen, for readers that would only scale them down. It is sent while
it is made, so its length is not known. 1264x1680 is the only size; with another
one, for archives the server cannot read, and while it makes two others, the
comic comes as it is.
