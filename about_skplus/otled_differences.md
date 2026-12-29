# Where otled differs from the SKPlus outliner, on purpose

`otled` is to work as the outliner of SideKick Plus 1.00A does: the same keys,
the same result in the file, the same arrangement on the screen. What the real
program does is recorded under `testdata/cases/` and described in
`outliner_behavior.md`. This is the one list of the places where otled departs
from it by intent. Anything else that differs is a bug.

The last section is the other list: what otled copies although it looks wrong
in SKPlus. Those are the places where it is likely to depart next.

## Keys SKPlus does not have

| Key | Does |
|-----|------|
| `a-=` | *Headline Open One Level*, as `kp+` |
| `a--` | *Headline Close One Level*, as `kp-` |
| `ca-=` | *Headline Open All Levels*, as `c-kp+` |
| `ca--` | *Headline Close All Levels*, as `c-kp-` |
| `c-4` | save changes and exit from the outline or an open note |
| `c-k q` | leave without saving; asks "Abandon changes? (Y/N)" if the outline changed |
| `a-h` | list what the saves took away, and bring a headline of it back ("What the saves took away") |
| `a-bksp` | take back the latest change: to the outline, or in a note's window to the note ("Taking changes back") |
| `as-bksp` | put back the change that `a-bksp` took back last |
| `a-[` | hoist the cursor's headline: it and those under it are the whole outline for a while ("Hoisting") |
| `c-k [` | hoist the marked block: its headlines, each with those under it, are all that shows ("Hoisting") |
| `a-]` | leave the hoist |
| `a-left` | go back to where `f2` left for a WikiWord's headline ("WikiWords") |
| `a-right` | go forward again, to where `a-left` came from |
| `a-m`, Arg then `a-m` | move the current branch under a root and stay or follow ("Moving") |
| `a-x` | mark the cursor's headline done, with `@!` and today's date, or take that mark away ("Time tags") |
| `a-f` | list the filters, and show the headlines that one of them finds ("Time tags") |
| `a-r` | run the filter again |
| `kp-center`, `f10` | start Arg for a selection or editable text |
| `as-c` | copy a selection to the session clipboard |
| `as-x` | cut a selection to the session clipboard |
| `a-y` | use the first line of the desktop clipboard as an editable argument |
| `a-t` | Tell shows what the next key or two-key sequence does in the current view without running it |

The first four are for a keyboard without a numeric keypad.

The keypad's Enter is Enter, with any modifier: Alt with it is *Insert
Headline Deeper Level*, as `a-enter` is. In SKPlus the keypad's Enter does
what Enter does, but Alt with it does nothing (`enter-keypad-alt`).

## Keys that SKPlus has for something else

| Key | In SKPlus | In otled |
|-----|-----------|----------|
| `c-left`, `c-right` | promote or demote a headline | previous or next word in a headline or note, as with `c-a` and `c-f` |
| `c-c` | *Go to Next Screen*, as `pgdn` | export the selection or the session clipboard to the desktop |
| `c-s` | *Go to Previous Character* | swap the current and next character or reverse a one-line selection |
| `c-v` | *Options Insert Mode*, as `ins` | import desktop text into the session clipboard |
| `ins` | *Options Insert Mode* | paste from the session's text clipboard |
| `f2` | save the outline | follow a reference or open a note link. Triple Arg then `f2` saves |
| `f3`, `f4` | *New Outline*, *Print* | find forward and backward |
| `c-q l` | *Delete Undo Headline*, in a note *Delete Undo Line* | nothing: otled has an undo of its own on `a-bksp` ("Taking changes back") |
| `c-d` | *Go to Next Character*, as `right` | *Insert Time & Date at Cursor* |
| `a-d` | nothing | edit the last argument or the selected text |
| `c-k w` | *Block Write to File*: the block as a text file | the block, or else all that is in sight, as a separate .OTL file ("A part of the outline as a file of its own") |

### Retired shortcuts

Use the dedicated keys below in the outline and in notes. The replay
translates SKPlus shortcuts only when they are commands. In particular,
the former otled aliases `a-c` and `a-d` for page down and right are gone.
With a selection, Alt+Shift+X cuts it. Alt+X toggles the done mark
on a headline without Arg.

| SKPlus shortcut | Current key |
|---|---|
| `c-left`, `c-right` in the outline | `s-tab` to promote, `tab` to demote |
| `c-e`, `c-x`, `c-s`, `c-d` | `up`, `down`, `left`, `right` |
| `c-r`, `c-c` | `pgup`, `pgdn` |
| `c-h`, `c-g`, `c-m` | `bksp`, `del`, `enter` |
| `c-t` | `c-del` (*Delete Word*, forward from the cursor). `c-bksp` deletes back to the previous word on the same line. |
| `c-q s`, `c-q d` | `home`, `end` |
| `c-q e`, `c-q x` | `c-home`, `c-end` |
| `c-q r`, `c-q c` | `c-pgup`, `c-pgdn` |
| `c-q t` | `c-d` |
| `c-q y` | Arg then `end del` |
| `c-k b`, `c-k k` | `f7`, `f8` |

In a note *Delete Word* still sets the previous position for `c-q p`.
The dedicated keys in the following cases leave it alone where SKPlus's
letter shortcuts set it. The replay checks this difference
in the 16 `note-position-set-` cases for delete, delete-before, delete-rest, down, join,
left, line-end, line-start, note-end, note-start, page-down, page-up, right,
up, window-end and window-start.

Arg then `end del` deletes the selected suffix. From beyond the text,
`end` moves back to its end (`col-past-end-delete-rest`). With nothing
selected, `del` leaves Arg active.

Two SKPlus insertion commands are unassigned in the outline. The replay
checks the resulting differences in these recordings.

- `c-i` (*Insert Tab*) used to add spaces to the next tab stop in a
  headline (`tab-at-start`, `tab-mid`, `tab-twice`, `tab-at-end`,
  `previous-kept-tab`). In an open note, `c-i` still works like `tab`.
- `c-q u` (*Insert Time & Date at End of File*) used to append a dated
  headline (`date-at-end`, `date-at-end-deep`, `date-at-end-hidden`,
  `date-at-end-previous`). An empty outline stays empty in both programs
  (`date-at-end-empty`).

## The file

- SKPlus exits on `esc` in the outline. In otled, pressing `esc` once
  too often after closing a note or canceling a prompt just shows the
  exit key. Use `c-4` to exit. A failed save keeps the editor open.
- `c-o` opens another outline in the same session. SKPlus uses numbered
  Outlook windows with default filenames. Here the list shows other
  `.OTL` files beside the open outline, most recently modified first.
  `tab` switches between that order and alphabetical order. With Arg, use a typed or
  selected filename or the filename starting at the cursor. An omitted
  extension defaults to `.OTL`. The destination must exist. The editor
  checks it before saving changes and keeps the current outline open on
  failure or cancellation. Switching resets undo and jump histories.
- The first file is named on the command line (`otled FILE.OTL`); SKPlus asks for it.
  A file that does not exist starts a new outline, as in SKPlus.
- `c-k d` saves from the outline. Three Arg presses
  before `f2` save from either view. Bare `f2` follows a reference or
  opens a link in the note ("URLs" and "WikiWords").
- When the terminal reports focus lost for 30 seconds, otled saves a
  changed outline, including any open note, and quietly clears the dot.
  The focus report carries across the startup directory picker too.
  Returning sooner cancels the timer. Time in the focused editor never
  triggers a save. Pending commands, questions, date words, lists and
  Help defer autosave. A failure or an outside edit pauses autosave
  until a manual save succeeds. `c-k q` can discard only changes since
  the latest save, including an autosave.
- Only one otled session can edit an outline at a time, including a new
  outline before its first save. Another session opens a read-only snapshot
  and says why. It can search, copy, and export to another file. Reopen after
  the writer exits to edit the latest contents.
- Otled locks a persistent empty sibling named `.NAME.OTL.lock`. It releases
  the lock when it switches files or exits. The operating system releases
  the lock after a crash. If otled cannot lock the sibling, it shows the
  reason and opens for browsing.
- Every save keeps the version of the file that it replaces, in a folder
  `.kbackup` beside the file, as `NAME.OTL.YYYYMMDD_HHMMSS`: the time (by
  this machine's clock) at which that version was written, which the kept
  file has for its own time too. This is what k_edit does with a file it
  saves (its backup mode `undel`), in the same folder and under the same kind
  of name. SKPlus keeps no backup.
  - Nothing in `.kbackup` is ever written over or removed. A name that is
    already occupied gets a numeric suffix such as `-2`. A retry reuses a
    backup with the same contents and modification time. History uses the
    preserved modification times to order saves across a clock change.
  - A save and its backup keep only permission bits common to the
    original file and the versions observed during the save. Removing the
    file before confirmation does not relax the saved permissions.
    A file that lacks write permission opens read-only. If it becomes
    read-only while the outline is open, otled refuses to replace it.
  - A save of what the file already holds writes nothing and keeps nothing;
    a manual save still says "Saved". A manual save after the cursor has
    moved or a headline was closed does write, since the file holds those.
  - If the old version cannot be kept, the file is not saved, and the status
    line says why.
  - A kept version can be opened as any outline (`otled
    .kbackup/NAME.OTL.YYYYMMDD_HHMMSS`), and is not saved over: a save there
    is refused, and `c-k q` leaves it as it is.
- A save writes a new file beside the old one and moves it over, so that a
  crash in the middle leaves the old file whole. SKPlus writes in place.
- If the file was changed by something else since otled read or saved it,
  a manual save asks before overwriting it. The answer applies to the version seen when the
  question appeared. Two otled saves in the same folder take turns. On a
  filesystem with atomic exchange, an external replacement during the final
  write is also kept. Its path stays on screen until `esc`. On filesystems with
  ordinary rename alone, an outside writer can still race the final check.
  SKPlus does not look.
- The marks of the block (attribute bit 04h) are written whether the block
  shows or not. SKPlus writes them only while the block shows, and after a
  load it does not show: a file that SKPlus loads and saves again has lost
  its block (`block-hide`, `block-hide-after-save`,
  `block-go-start-not-shown`, `block-copy-not-shown`,
  `block-transfer-not-shown`, `block-delete-not-shown`,
  `search-marked-not-shown`).
- A space that SKPlus left unfolded where a headline's text straddled two pages
  of its heap is folded like any other (one byte shorter, read back the same).
  See "Text" in `otl_file_format.md`.

## A part of the outline as a file of its own

SKPlus's *Block Write to File* (`c-k w`) writes the marked block to a text
file, laid out as the *Options Write* menu says, and its handbook warns
against the extension OTL for it. To get headlines into another outline
SKPlus copies a block between two outlines that are open at once. otled has
neither. Its `c-k w` writes an .OTL file.

- With the block showing, it writes the block: what *Block Copy* takes (see
  "Copying, transferring and deleting a block" in `outliner_behavior.md`),
  but with the notes, which *Block Copy* leaves behind. The block's
  headlines that are under no other one of it are the new outline's top
  level.
- With no block showing, it writes the outline as it is in sight. While a
  headline is hoisted that is the hoisted headline and those under it, and
  while a block is hoisted its parts, one after another; otherwise it is
  the whole outline, a copy under another name.
- It asks for the file's name on the status line, and says there which of
  the three it is about to write. `esc`, or `enter` without a name, writes
  nothing.
- A name without a folder is beside the outline's file, one that starts
  with `~/` is in the home folder, and a name without an extension gets
  `.OTL`. No folder is made.
- A different existing outline can be replaced after confirmation. Only
  `y` confirms. `n` or `esc` returns to the name. otled reserves the file,
  checks it again after confirmation, asks again on a change and backs up
  the version it replaces. The active file and its aliases, kept versions,
  files locked by another writer and invalid outlines are refused.
- A paste too long for the filename or a Search Replace field offers the
  number of characters that fit. Only `t` inserts the shortened text.
  `enter` and `esc` cancel the paste and leave the field alone.
- The outline is not changed: the dot stays as it is, the block stays
  marked, and there is nothing for `a-bksp` to take back. The new file is
  not opened. To move headlines out of the outline, delete the block after
  writing it (`c-k y`).
- No headline is marked in the new file. Its cursor is on the block's first
  headline, or where it is in what is in sight.
- Nobody can read the new file who cannot read the outline's.
- A save writes the whole outline to its own file, including when hoisted.

## What the saves took away

SKPlus has nothing of this. It stands on the versions that the saves keep
("The file").

- `a-h` puts a list in the outline's place: every headline that is in one
  version of the file and not in the next, the newest save first. The
  versions are the kept ones and the file as it is on disk; what has been
  changed since the last save is in no row.
- Two versions are compared by what their headlines say, since the file
  gives a headline no name that lasts (`src/compare.rs`). A headline whose
  text was changed is no row, and one that moved is no row.
- A headline with others below it that went with it is one row. One that
  went from under a headline that stayed is a row of its own.
- A note that lost lines is a row too: the headline as it was before, with
  its old note. A note that only got more lines is no row.
- A row has when the save was (the date and the time to the minute, as in a
  kept version's name), the headline's text, how many headlines below it
  went with it and whether notes did, and the headline it was under.
- A row whose text the outline has again is drawn paler.
- `up` and `down` choose, `pgup` and `pgdn` go a window's rows, `esc` closes
  the list. Arg asks for literal text. `f3` or `f4` finds a row with that
  text in a headline or note, as the Search Options say. Press either
  key again to find another match in that direction.
- `enter` brings the chosen row back: the headline as it was, with those
  below it and their notes. It only adds: nothing in the outline is changed
  or removed, and nothing is saved until a save.
  - It goes after the nearest headline that was before it under the same
    headline, and after all under that one; if none of those is left, it is
    the first under the headline it was under. Headlines are found by their
    text.
  - The first headline of the outline goes back to the outline's start.
  - If the outline has neither, it goes after the cursor's headline and all
    under that, at that headline's level.
  - A headline whose note lost lines goes after the one that is there,
    using its title after the save if the save also renamed it. Ties
    favor the same parent and then the nearest saved position.
  - The cursor goes to it, a closed headline above it is opened, and the
    status line says where it went.

## A headline's text

- A headline holds up to 131071 characters, the new `.otl` format's field
  limit (one byte per CP437 character). SKPlus holds 254, lets a 255th in
  when it is typed before the headline's end, saves it, and loses it at the
  next load (`type-limit-insert`, `type-limit-full-insert`,
  `type-limit-append`). otled grows headlines to the new limit and refuses
  a character past it, so that what is saved is what comes back. If a file
  already has a longer headline, otled keeps all of it and lets the cursor
  reach its end. A replacement can preserve or shorten that length.
- A character that is refused is not shown. SKPlus draws it at the cursor's
  farthest place although the headline does not have it (`type-limit-append`,
  `char-right-260-type`, `col-farthest-up-type`). The cursor's farthest
  place, and the column it keeps going up, are bounded by the new limit
  instead of SKPlus's 254, so recordings that move that far differ
  (`char-right-260-type`, `char-right-300-left-type`, `col-farthest-up`,
  `col-farthest-up-type`, `col-farthest-up-left`,
  `col-farthest-up-left-type`).
- A refused character is named on the status line, with the reason: the
  headline is full, or the character is not in code page 437, which is all an
  .OTL file can hold. The curly quotes and long dashes that a paste brings are
  taken as the plain ones.
- Typing always inserts, in a headline and in a note. In otled `ins` pastes
  from the internal clipboard, `c-v` imports from the desktop clipboard, and
  the status line has no "Insert". The 33 recordings whose keys switch
  SKPlus's mode (`type-overwrite`, `tab-overwrite`, `enter-overwrite`,
  `note-type-overwrite`, `note-open-own-insert-mode` and the others with
  `ins` or a first `c-v` among their keys) stay as the record of what SKPlus
  does in overwrite mode, and are not replayed. Every recording that is
  replayed ends with SKPlus in insert mode.

## The time and date

- *Insert Time & Date at Cursor* is on `c-d` in otled and `c-q t` in
  SKPlus. SKPlus types `12:54pm Dec 05,2026`. otled types `20261205_1254 Sat `,
  the date, the time and the weekday by this machine's clock, with a space
  behind for what is typed next. That is what k_edit's `dttag` types.
- At a headline's end, the cursor moves past the trailing space even
  though the headline's text omits it.
- A headline without room for all of it gets none of it, and the status
  line says that a headline holds 131071 characters. SKPlus puts its date
  in and cuts the headline off behind its 255th character. The recorded
  `date-no-room` starts at 252 characters, so under the new limit the date
  fits and only its saved file differs.
- In a note the date goes in as a paste of one line does, and the note's
  undo takes it back.

## What counts as a change

Editing a headline or note, changing the outline's shape, or changing
marks with `f7` or `f8` turns on the dot and makes `c-4` save. As in SKPlus,
`c-k l` alone leaves the dot alone. Undo and redo compare the current
contents with the last saved version, including unsaved `f7` or `f8` marks.

SKPlus counts these as changes too, though they change nothing:

- `del` at the end of a headline's text or beyond it (`delete-char-at-end`,
  `col-past-end-delete`, `no-join-on-del`, `no-join-on-del-wordstar`);
- `bksp` beyond the end, which only moves the cursor
  (`col-past-end-delete-before`);
- a space at the end, which is not kept (`trail-type`,
  `trail-type-home-end`, `trail-type-leave-and-back`);
- *Block Mark Start* or *Block Mark End* that marks what is marked already
  (`block-start-after-save`);
- *Block Transfer* that leaves the block where it is
  (`block-transfer-after-save`);
- *Block Copy* that finds nothing to copy, the marked headlines being hidden
  under one that is not marked (`block-copy-hidden-mark`);
- N at "Delete hidden headlines (Y/N)?" (`delete-headline-closed-no`);
- a *Search Replace* that puts a text in the place of the same text
  (`replace-by-the-same`);
- in a note, a space at the end of a line or beyond it, which is not kept
  (`note-space-at-end`, `note-close-spaces`, `note-wrap-free-cursor-space`),
  `bksp` at the note's start and beyond the end of a line
  (`note-bksp-note-start`, `note-bksp-past-end`), and `del` at the note's end
  (`note-del-note-end`).

## Taking changes back

SKPlus has *Delete Undo Headline* (`c-q l`): it puts back the text of the
cursor's headline as it was, once, until the cursor leaves the headline or
another command is given. It does not bring back a deleted headline, part
two that were joined, or take back a new headline, a promote, a move, a
paste or a replacement. In a note its *Delete Undo Line* does the same for
the cursor's line. otled has neither. It has an undo of its own, for every
change:

- In the outline `a-bksp` takes back the latest change to the outline, and
  pressed again the one before it, back to the outline as otled read it.
  `as-bksp` puts back what was taken back, until the outline is changed in
  another way.
- One change is what one key did to the headlines: to their texts, their
  notes and their levels, to which there are and in what order. So a
  headline deleted with all under it is one change, and so are a join, a
  new headline, a promote or demote, a move, a block command, a paste, the
  time and date, and a headline brought back with `a-h`. Characters typed
  one after another in a headline are one change. In a *Search Replace*
  each Y is one change, and A is one change for all the places it replaced.
- Opening and closing headlines, marking a block and moving the cursor are
  no changes: nothing of them is taken back by itself. The headlines that a
  change comes back to are as they were then, open or closed, marked or
  not. A move keeps later marks and folds on surviving rows. So do
  untouched headlines between parts of a block edit or replacement.
  Undoing an edit that left the note alone keeps the note's own history.
- The cursor goes where it was before the change, or after it. If that
  headline is hidden by now, what hides it is opened.
- A note's window has the note's own undo on the same two keys ("Notes"),
  key by key. For the outline, all that one visit to a note's window
  changed is one change unless you saved during that visit. A save starts
  a new undo step for subsequent edits. A headline that comes back has its note with the
  note's own changes.
- A save ends nothing: after it `a-bksp` still goes back. After `a-bksp` or
  `as-bksp` the dot for a changed outline is on, unless the outline is then
  what was last saved, or what was read if there was no save.
- The changes are kept while otled runs, and no longer. Across runs the
  kept versions are the way back ("What the saves took away").
- The 91 recordings whose keys press `c-q l` (`undo-headline`,
  `undo-after-delete-word-twice`, `note-undo-typed`, `replace-undo` and the
  others) stay as the record of what SKPlus's undo does, and are not
  replayed. Six of them switch the typing mode too: with the 33 of "A
  headline's text", 118 of the 1,213 recordings are not replayed.

## Hoisting

SKPlus always has the whole outline in its window. otled can hoist a
headline, as other outliners do (MORE had the name for it). The two keys
are the ones that GrandView 2.0 had for it:

- `a-[` hoists the cursor's headline. It stands at the window's top, on
  the top level, with all that is under it, and nothing else of the outline
  shows. The status line names it after the file, behind a `▲`, if the
  window has room for both.
- Every command then has these headlines for the whole outline: the keys
  that move, the outline's start and end, new headlines, promote and
  demote, the block commands, the time and date at the outline's end.
  Find and *Search Replace* look in them alone.
- A headline that is made beside the hoisted one, on its level, shows with
  it, and is beside it afterwards.
- `a-]` leaves the hoist: the outline is whole again, with the cursor on
  the headline it is on. The window is where it was when the headline was
  hoisted, so that hoisting a headline and leaving it again moves nothing;
  if the cursor has gone where that window would not show it, the window
  moves as little as it takes. A headline can be hoisted inside a hoist,
  and each `a-]` leaves one, and gives back the window of its own.
- `a-[` on a headline that has everything in sight under it already
  says "Nothing is outside this headline", and `a-]` with nothing
  hoisted "No headline is hoisted".
- What needs something outside the hoist leaves it: `a-bksp` and `as-bksp`
  when the change they take back or put back is not inside it, and `a-h`
  when the place of what it brings back is not under the hoisted headline.
  A change inside the hoist is taken back inside it. (A headline that
  `a-bksp` brings back right behind the hoist's last, on the hoisted
  headline's level, shows beside it.)
- Nothing of a hoist is in the file. A save writes the whole outline,
  hoisted or not, with the cursor's bit where the cursor is, and otled
  starts with the whole outline. The headlines outside stay as they were,
  open or closed, marked or not.
- Hoisting is no change: the dot does not come on for it, and `a-bksp` has
  nothing to take back of it.

### The hoisted block

`c-k [` hoists the marked block: headlines from anywhere in the outline
show together, and nothing else. Other outliners gather such headlines
under one headline, which moves them; here they stay where they are, and
the window shows the outline's own headlines, not copies.

- Each headline of the block that is under no other one of it is a part:
  it stands on the top level with all that is under it, marked or not, and
  the parts follow one another in the outline's order. The cursor stays on
  its headline if that is in a part, and else goes to the first part. The
  status line says "the block: 3 parts" behind the `▲`, and what the
  cursor's part is under in the outline, if it is under a headline and
  the window has room for that: "the block: 3 parts, under Bank".
- All of the above holds for it: every command has what is in sight for the
  whole outline, a search looks there alone, `a-]` leaves and gives the
  window back, `a-[` hoists a headline of a part further, a save writes the
  whole outline, and nothing of it is in the file.
- A change is made in the outline, at the place of the part it is made in:
  text and notes, and inside one part the structure too (a headline made,
  cut, joined, deleted, promoted, demoted or moved, a block copied into a
  part or transferred inside one).
- A headline that is made behind a part's last, or before its first, from
  that part, is that part's, and is beside it in the outline. A part whose
  headlines are all deleted stays an empty place between the others until
  `a-]`; a change taken back brings its headlines back into it.
- A structural edit that crosses from one part to another is refused, and
  the status line says "That would cross from one part to another": a
  headline moved up or down past its part's edge, a headline joined to the
  next part's first or the previous part's last, a block transferred from
  one part into another, a block deleted that is in several parts. So is what would take a part's first headline off the top
  level (demoting it under the part before): "A part's first headline
  stays on the top level". The outline, the cursor and the dot are as they
  were, and there is nothing for `a-bksp` to take back.
- `c-k [` with no block showing says "No block shows", and with a block
  that is all there is in sight "Nothing is outside the block". A block of
  one headline is hoisted as `a-[` hoists that headline.
- Replace All can edit text in several parts. One outline Undo reverses
  that batch. Undo and Redo stay in the hoist if it contains every
  affected headline and the restored cursor. A structural edit must
  still fit in one part. Restoring a headline with `a-h` outside the
  hoist leaves that hoist.
- `a-left` comes back into the parts from a WikiWord's headline outside
  them, as far as each part's first headline is still there and shows.

## Moving

- `a-m` lists the other top-level headlines in outline order. Choose by
  number or with Up and Down. Enter moves the current branch to the end
  of the chosen root's children, preserving notes, marks and folds.
  Esc cancels. The cursor stays at the next headline after the old branch
  or falls back to the preceding one. Arg then `a-m` opens the destination
  and follows the moved headline. Both require a writable outline outside
  a hoist or filter. Undo restores the whole branch in one step.
- *Go to Previous Position* (`c-q p`) says "No previous position" and does
  nothing when there is none: in a new outline, after the load of a file in
  which no headline has the cursor's bit, and once the headline that was the
  previous position has been deleted, joined to another, or moved or deleted
  with a block. SKPlus stops taking keys then, `f2` included, so nothing more
  can be saved (`previous-after-load-no-bit`,
  `previous-none-stops-skplus`, `previous-gone-delete`,
  `previous-gone-delete-hidden`, `previous-gone-join`,
  `block-transfer-previous-gone`, `block-delete-previous-gone`).

## The outline's shape

- At or beyond the end of a headline, `enter` inserts a sibling after
  the entire branch. SKPlus puts it before the visible children, which
  then belong to the new headline (`enter-at-end`, `enter-at-end-type`,
  `enter-keypad`, `enter-past-end`, `enter-twice`, `enter-wordstar`).
- `a-enter` inserts a new first child. In SKPlus the previous children
  go a level deeper under the new one (`deeper-at-end`, `deeper-closed`,
  `deeper-mid`). In otled they remain children of the original headline.
- `c-y` in the outline asks before deleting a headline with an attached
  note. If the headline also has hidden descendants, one question names
  both consequences. Answering Y on an open headline still promotes
  its children. Canceling leaves any date word unexpanded.
- When `c-y` deletes the last headline or a closed branch at the end,
  the cursor moves to the previous visible headline. SKPlus inserts a
  blank top-level headline there (`delete-headline-last`,
  `delete-headline-last-top`, `delete-headline-closed-last-yes`). In otled
  only an empty outline or hoist needs that blank headline. If the
  previous position still exists, `c-q p` goes back to it. SKPlus resets
  it to the headline before the blank one (`previous-delete-last`,
  `previous-delete-last-back`).
- At "Delete hidden headlines (Y/N)?" `esc` is a No, as at otled's own
  questions. SKPlus takes only Y or N there
  (`delete-headline-closed-other-key`).
- *Block Copy* and *Block Transfer* take every marked headline that shows.
  SKPlus leaves some out: in a marked headline's family, once an unmarked
  headline with marked headlines under it has been passed, the marked
  headlines that follow in the family. Its copy lacks them
  (`block-copy-leaves-out`), and its transfer deletes them and puts them
  nowhere (`block-transfer-loses`). In otled they go along, a level below
  the family's headline.
- Two headlines join whenever their combined text fits in 131071 characters,
  including past SKPlus's 254-character ceiling; SKPlus joins only up to 253
  together (`join-next-254`, `join-next-255`, `join-next-256`,
  `join-next-too-long`, `join-before-254`, `join-before-255`,
  `join-before-256`, `join-before-too-long`). Both headlines having notes
  still prevents a join, and hidden children of the second do not.

## Notes

- A note is shown in the outline's place, below the status line and as large
  as the terminal. SKPlus opens a window of 8 rows and 48 columns over the
  outline's corner. As there, the cursor keeps off the last row.
- While a note is open the status line holds `≡` and the headline's text
  where the file's name was. SKPlus has those on the note window's frame,
  with "Line n Col n", "Indent" and "Margin 65", which otled does not show:
  no command uses the line and column, and neither of the other two can be
  changed yet.
- The dot on the status line is the outline's, also while a note is open: the
  outline, this note included, has changed since it was saved. SKPlus's note
  window has a dot of its own, for what was changed since the window opened
  (`note-reopen-changed`).
- A space typed at the end of a line, which is not kept, wraps nothing. In
  SKPlus it wraps the line when the line is longer than the margin, and the
  cursor then comes back to the end of the text: the space is lost, and the
  word typed next joins the last one. After a word longer than the margin
  that happens every time, so that a word typed after a web address becomes
  part of the address (`note-wrap-long-word-space`,
  `note-wrap-long-word-space-text`, `note-wrap-word-66-space-text`,
  `note-wrap-short-then-long-word`, `note-wrap-wide-end-space`,
  `note-wrap-wide-end-space-text`). In otled the cursor stays behind the
  space, and the next word is cut off to a line of its own.
- A note takes up to 65,535 bytes, which is all the file can hold. SKPlus's
  Notepad holds 8192: it cuts a longer note to that when it opens the note's
  window, and saves it so (`note-over-8192-bytes`). otled says so on the
  status line when a key takes a note beyond 8192 bytes.
- A line from a file is shown and kept as it is, whatever its length. SKPlus
  breaks a line of 250 characters or more in two, saying "Line too long - CR
  inserted". In otled such a line can lose text but not gain any.
- A character that a line or the note has no room for is refused, and the
  status line says why.
- A note has an undo of otled's own in place of *Delete Undo Line*
  (`c-q l`), which is all that SKPlus's Notepad has and which takes back
  neither a deleted line, nor two lines joined, nor a paste. In a note's
  window `a-bksp` takes back the latest change to the note, and pressed
  again the one before it, back to the first change made since otled
  started; `as-bksp` puts back what was taken back, until the note is
  changed in another way. One change is what one key did, a paste, or the
  characters typed one after another with no other key between them. The
  cursor goes where it was before the change, or after it. Each note keeps
  its changes while otled runs, also while its window is closed, so a paste
  made from the outline is taken back with `f9` and `a-bksp`; they go with
  the note when its headline is joined to another. The outline has the
  same two keys for its own changes ("Taking changes back").

## Searching

`f3` and `f4` find forward and backward from the cursor. They use the
last find term or the argument given with `kp-center` or `f10`. An
argument can be typed or selected with the arrow keys. An empty Arg uses
the whole word at the cursor. A single Arg searches literally. Press Arg
twice for a regular expression. Repeating `f3` or `f4` keeps the term and
its matching mode. Find and replace use the same boundaries for Whole
Words Only. Both check the preceding character even at line end. ASCII
letters, digits and underscores count as word characters. These keys apply the search options to headlines and notes.

The status line reports the result with the original search term, even
on a repeat. A `+` means forward and a `-` means backward. Literal text
appears in quotes and regular expressions between slashes. The list of
what the saves took away has its own literal search term.

This replaces SKPlus's *Search Find* (`c-q f`) and *Search Again* (`c-l`).
The SKPlus recordings that use either command are kept for reference.
They show SKPlus matching partial words at the end of a headline with
*Whole Words Only* (`search-whole-end`, `search-whole-v`), skipping the
cursor when a new Find follows a match (`search-find-other-text`), and
tracking the previous position differently for Find and Again
(`search-previous-find`, `search-previous`, `search-previous-again-not-found`).

*Search Replace* (`c-q a`) keeps its own pair of texts and asks at each
match through the end of the current hoist or, without a hoist, the
whole outline. Find uses the same scope. A match stays within a single
headline or note line.

- Find and *Search Replace* look in the notes too, unless *Include Notes*
  says NO. SKPlus's look in the text of headlines only, and its Notepad has
  search commands of its own inside a note, which are not copied (nor
  recorded): here one search goes through both.
  - After a headline's text comes its note, line by line, and then the next
    headline. A place does not run over the end of a note's line.
  - A place in a note is shown by opening the note's window with the cursor
    on the place. `esc` closes the window as always, and the next search
    then goes on in that note from where its cursor was. That holds
    until another key is pressed in the outline; the keys of the search
    itself, and of the Search Options, are not such keys.
  - Inside a note's window `f3`, `f4` and `c-q a` start at the note's
    cursor. That's also true for *Search Replace* with *Global Search* on.
  - *Search Replace* asks about a place in a note with the note's window
    open and the text it asks about in reverse video, with the same answers
    as in a headline.
  - A replacement in a note can change line length without wrapping at
    the margin. If it would exceed the line limit (see below) or make the
    note longer than 65,535 bytes, otled stops at that match without
    replacing it. The status line says "Not replaced: a
    line of a note holds 248 characters" or "Not replaced: a note holds
    65535 bytes".
  - A replacement in a note is a change that the note's undo takes back
    (`a-bksp`), one replacement at a time, also when the note's window was
    closed while it was made. The outline's undo takes back a replacement
    in a headline.
  - Case and whole-word matching apply to notes and headlines alike.
- *Search Options* has four rows, *Ignore Case*, *Global Search*, *Include Notes*
  and *Whole Words Only*. *Include Notes* is otled's own and starts at YES.
  Five rows of SKPlus's menu are left out.
  - *Open Headlines*. Find and Replace always include hidden descendants
    and reveal a match by opening its ancestors. The additional match
    changes the saved text or the prompt and cursor in `replace-all`,
    `replace-all-ask`, `replace-all-ask-no`, `replace-all-from-middle`,
    `replace-all-local`, `replace-all-local-box-gone`, `replace-local`,
    `replace-local-exact`, `replace-local-previous` and `replace-whole`.
  - *Marked Headlines*. Marks alone have no effect (`replace-marked`).
    Hoist the block with `c-k [` to search its parts and their descendants.
  - *Ask Before Replace*. otled always asks, and the answer A replaces at
    every place that is left.
  - *Number of Times*, which is 1 as SKPlus is installed: its *Search
    Replace* then works on one place, and `c-l` on the next. otled's goes
    on from place to place to the outline's end and asks at each, until Q
    or `esc` ends it. So *Global Search* YES makes it work on the whole
    outline, as the handbook says and SKPlus's does not.
  - *Sound alike Words*, SKPlus's Soundex search, which otled does not have.
- When a *Search Replace* ends, the status line says in how many places it
  replaced ("Replaced in 3 places"), if in any. "Search string not found" is
  said only when it found no place at all. SKPlus says that whenever it
  finds fewer places than *Number of Times* says, unless it went through the
  whole outline and found some.
- The recordings show what SKPlus does with those rows. For cases
  that replay, the test sets the options as SKPlus is installed and takes the
  recorded keys of SKPlus's menu itself (`SkplusMenu` in `src/outline.rs`).
  otled's own menu cannot ask for any of it. That goes for these, which
  were copied as they looked wrong, and are out of reach now:
  - *Number of Times* counts from the first headline when *Global Search* is
    YES, not "from the current cursor position"
    (`replace-times-from-middle`), and a place answered with No is one of
    them (`replace-times-no`, `replace-times-no-yes`).
  - Not asking and finding fewer places than *Number of Times* says, SKPlus
    leaves the cursor where the search started, and not behind the last
    replacement (`replace-all`, `replace-local-exact`).

- Text typed with Arg appears on the status line after "Arg:" or "Arg x2:".
  The two texts of *Search Replace* appear after "Search for:" and then
  "Replace with:". The outline stays as it is below.
- A text offered from last time is drawn as the bar is, because the first
  character typed takes its place; SKPlus's field does not tell the two
  apart. Of a text longer than the window's room its end shows.
- A paste goes into the text asked for: the first line of it that has any
  text. A pasted URL is not asked about then.
- *Search Replace* asks for both texts every time. SKPlus, once it has a
  replacement from last time, starts on `enter` in the first field and does
  not ask for the second (`replace-remembered`).
- The question of *Search Replace* has two answers that SKPlus's does not
  have, and says so: "Replace (Y/N/A/Q)?". They are the answers of k_edit's
  `qreplace`. SKPlus's question takes neither key (`replace-ask-a`,
  `replace-ask-q`).
  - `a` or `A` replaces at the place asked about and at every place after
    it, to the outline's end, and asks no more. The options hold as for any
    search. The cursor goes behind the last replacement.
  - `q` or `Q` ends the command, as `esc` does.
- While the question is up, the text it asks about is set off on the cursor's
  headline: in reverse video on the bar's soft band, and bold and underlined
  in the terminal's own colors where the bar is reverse video itself. A
  headline can have the text in several places. SKPlus has its cursor in
  the question's box and leaves the place unmarked.
- If a replacement would lengthen a headline beyond 131071 characters,
  the command ends there with the cursor on the place, and the status
  line says "Not replaced: a headline holds 131071 characters". SKPlus caps
  a headline at 254 characters and cuts a save off behind the 255th, and
  goes on. Replacements that grow past 254 now succeed up to the new limit,
  so `replace-too-long` differs in its saved file; a single replacement that
  stops at SKPlus's 255 (`replace-too-long-full`) coincides.
- *Search Options* is a list in the outline's place, as the list of keys is:
  its four rows with their YES or NO, the cursor's row under the bar. `up`,
  `down`, `enter` and `esc` do what they do in SKPlus's menu.
- The options start, at each start of otled, as SKPlus has its own as
  installed, and *Include Notes* YES. SKPlus's *Options Save Setup*, which keeps
  them, is not built.
- The rows show a replacement at once. In SKPlus, after a *Search Replace*
  that did not ask, the rows under its box "Search string not found" still
  show the old text until the box is gone (`replace-all-local`,
  `replace-all-local-box-gone`).
- Literal find and *Search Replace* treat `?` as a question mark. SKPlus treats it
  as a single-character wildcard (`search-wildcard`, `search-wildcard-space`,
  `replace-wildcard`). Use `.` in an Arg Arg regular expression to match one
  character.

## The clipboards

After Arg, character and word movement, Home and End select text.
In a note, moving by line, page, window or to either end of the note
also extends the selection. `del` removes it without changing either
clipboard. A selection cannot cross a headline boundary.

In otled, `kp+` or `as-c` copies an Arg selection to the session clipboard
and `kp-` or `as-x` cuts it there. Without Arg, `kp+` and `kp-` open and
close headlines or type their characters in a note. `ins` pastes at the
cursor or replaces a selection as one undo step. An open note accepts
multiline text.

With a selection, `c-c` exports it to the desktop, leaving the session
clipboard intact. Without a selection,
`c-c` exports the session clipboard. In the document, `c-v` imports
desktop text into the session clipboard without inserting it.

Inside Arg, `ins` without a selection inserts a single line of session
text into the field. `a-d` edits the last field, even a canceled one,
or a copy of the current single-line selection. `a-y` starts a field
with the first line of desktop text, leaving the session clipboard
intact. Arg before `a-y` selects regex for a subsequent find.

Terminal paste goes directly into the document or active field. The
Search Replace and file name prompts also accept `c-v` to fill the field.
URLs and local paths paste like any other text, so they can live inline in
a headline. Terminal paste works as follows.

- A paste of one line goes into the text of the cursor's headline at the
  cursor. A line break at its end does not count, nor do empty lines around
  it.
- A paste of several lines goes into the note of the cursor's headline, at
  the note's end and on a line of its own, for a headline is one line; a
  headline without a note gets one. If the headline has no text, the first
  line becomes its text and the rest goes into the note. The outline stays on
  the screen, and the status line says what went where.
- A line that the headline has no room for goes into the note as well: a
  single line, or a first line together with the rest.
- With a note's window open, all of a paste goes into the note at the cursor
  and nothing is added: what was before the cursor on its line stays before
  the pasted text, and what was after it follows.
- In a note, a line that pasted text made longer than the margin is cut at
  its spaces, as typed text is, and a word is never cut: a web address stays
  whole. The lines of a paste are not joined into paragraphs, and each keeps
  the spaces it starts with.
- A paste is taken whole or not at all. If a word is longer than a line of a
  note can be, or the note would get too long, nothing is pasted and the
  status line says why. Characters are taken as typed ones are (see "A
  headline's text"), and a tab becomes spaces up to the next tab stop, eight
  columns apart.
- A pasted character that is not in code page 437 goes in in its plain form:
  `"` for a quote of any other kind, `-` for a dash, `...` for the ellipsis,
  `EUR` for the euro sign, `s` for `š`; a space without width goes. One that
  has no plain form becomes `?`. The forms are those of `iconv`, the C
  library's tool, which otled asks (`iconv -t ASCII//TRANSLIT`), so which
  characters have one goes by the locale that otled was started in. What
  code page 437 has is kept as it is (`é`, `°`, `½`, `→`). Without `iconv` a
  paste with such a character is not taken, and the status line names the
  character. A typed character is not made plain: it is refused, as before.
- otled has a few plain forms itself, where `iconv` has none or another:
  `"` for the low quote `„` (`iconv`: `,,`) and for the mark of inches `″`,
  `'` for `‚` and for the mark of feet `′`, nothing for the soft hyphen
  (`iconv`: `-`) and for the marks that join letters or part them, and a
  space for the space that does not break, which code page 437 has (its
  255) and a paste kept until now.
- The status line says how many characters of a paste were made plain and
  how many became `?`. It says nothing of a quote, a dash, a space or an
  ellipsis that became the plain one, nor of a character without width that
  went.
- In a web address or a `file://` address a pasted character that is not in
  code page 437 is written as the address itself has it (`%C5%A0` for `Š`),
  since with another character in its place the address would lead
  elsewhere. A local path has no such form, and is made plain as any text.
- While a question is open, or the list of keys or of URLs is up, a paste
  does nothing, and `c-v` does not read the clipboard.
- For `c-v` and `a-y` otled reads the clipboard itself, with the desktop's tool for
  it, `wl-paste` (Wayland): a terminal takes a text for the clipboard but
  does not hand the clipboard over. If the tool is not there, finds no
  desktop, has no text to give or gives no answer within two seconds,
  nothing is pasted and the status line says why.
- `c-c` sends the exported text through the terminal using OSC 52.
  A line feed separates the lines of a multiline export.

## URLs

To SKPlus a URL is text like any other, in a headline or a note. otled finds
them, shows where they are, and opens them. The file is the same: a URL in a
headline or note is ordinary text.

- `f2` recognizes a URL in a headline or a note. A web address starts with
  `http://` or `https://` and ends at the next space or the line's end.
  Matching quotes around it, a trailing period or comma and an unmatched
  closing bracket stay outside the address.
- A file on this computer is linked the same way, and "URL" below means
  these too: a word that starts with `file://`, and a local path, which is a
  word that starts with `/` or `~/` and has more after it. A path starts
  only at the start of a word: at the line's start, behind a space, or
  behind an opening bracket. So the slash in "and/or" or "1/2" starts none,
  but any word that does start with a slash is taken for a path.
  - For a path containing spaces, quote the filename under the cursor
    for `f2`. To have it recognized as a link in the note's list, use
    a `file://` address with `%20` for each space.
  - `f2`, with or without Arg, can open a relative path (`notes.txt`,
    `./x`) beside the current outline.
  - Whether the file is there is not looked at while drawing, only when it
    is opened: a path on a share that does not answer cannot hold up the
    screen.
- A headline whose note holds a URL shows `↗` where the note's mark `≡` is,
  in the same color; so does the status line of that note's window. URLs and
  local paths are underlined in headlines and notes.
- `f2` follows a reference in a headline or an open note. It checks
  the whole reference under the cursor before trying the links in the
  note. "WikiWords" gives the priority order. If the note has several
  links, `up` and `down` choose, `enter` opens, `c-c` copies and `esc` goes back.
- Arg followed by `f2` opens a typed or selected URL, path or WikiWord.
  An empty Arg takes the URL under the cursor in an open note or reads
  from the cursor forward. Quotes can group a path with spaces. Use
  `c-o` to switch outlines.
- Opening hands the URL to `xdg-open`, which gives it to the desktop: an
  address to the browser, a file to the program the desktop has for its
  kind, a folder to the file manager. otled itself runs nothing and does
  not wait, and the status line says which URL went. Nothing but an
  `http://`, `https://` or `file://` address or a local path is ever handed
  over.
  - A local path is handed over whole, with the home folder for its `~`; an
    address as it is written. If the path named is not there and its last
    component contains a shell wildcard (`*`, `?`, or `[...]`), that parent
    directory is handed over instead (with `~` expanded and `%` escapes read),
    when it exists and is a directory. Only the leaf is stripped: intermediate
    wildcards do not resolve, and a literal file or directory whose name
    contains a wildcard opens as it is. The status line still names the text as
    written.
  - A file that is not there is not handed over: the status line says "No
    such file" and which. For a `file://` address the file is the path in
    it, its `%20` and the like read as characters; one that names another
    computer cannot be looked for and is handed over as it is. A directory
    opens as a file does.
- Both `ins` and terminal paste offer the following choices. Importing
  with `c-v` waits for insertion, and stripping leaves the clipboard intact.
- URLs and local paths paste like any other text ("The clipboards" gives
  the rules), so a URL can live inline in a headline or in a note. In an
  open note the paste goes at the cursor. Links in prose stay with the prose.
- A paste into the outline or a note offers to strip the query from each
  `http://` or `https://` address, including addresses in prose. The preview
  highlights the query in bold amber and leaves any visible fragment
  in the normal text color. With a nonempty `NO_COLOR`, the query is
  bold and underlined. `S` strips the current query, and `K` or `enter`
  keeps it. `R K` or `R S` keeps or strips the remaining undecided
  queries. `A K` or `A S` remembers a choice for the displayed host
  and path. After `A`, `Tab` toggles a final wildcard. `esc` backs
  out of a prefix or cancels the paste at the main prompt.
- [Saved rules](../docs/editor.adoc#url-queries) take
  precedence over batch answers and skip the prompt. A new rule applies
  to later matches in the paste and is saved only if the edit succeeds.
- Stripping removes the `?` and query text and preserves any `#fragment`.
  A `?` inside a fragment, a file URL, or a local path is left alone.
  The last answer applies the paste. One undo takes it all back.
- A URL longer than a line of a note, 248 characters, is pasted all the
  same, where any other word that long is refused: when it goes into a note
  it goes on lines of its own, cut after each 248 characters. A URL or local
  path that fits in a headline is stored inline there, uncut. otled reads a
  cut URL as one again, because a URL that fills its line to the last column
  goes on with the next line, up to that line's first space. SKPlus shows the
  same lines and leaves them as they are. A URL ending on a full line can run
  into the first word on the next line. When a link goes into a note, otled
  leaves a blank line when needed to separate it from the text that follows.
  Address characters without an exact CP437 spelling are percent-encoded.

## Long lines in imported notes

New note lines take up to 248 characters (`note-line-248`). If a file
already contains a longer line, otled lets the cursor, a selection and
search reach the whole line. In `note-line-249` the cursor and visible
text therefore differ from SKPlus. Editing can preserve or shorten such
a line. Extra space on it never increases the allowance of another line.

## WikiWords

To SKPlus a word is a word. In otled a word can name a headline, as a
WikiWord names a page in a wiki, and lead to it from wherever it stands.
Nothing of it is in the file: a link is a word, and where it leads is found
by looking.

- A WikiWord is a run of ASCII letters and digits with at least two
  uppercase letters and one lowercase letter. `WikiWord` and `iOS` count.
  All-capital abbreviations such as `PDF` and `OTL` stay plain. Matching
  is case-sensitive. A word in a URL or a local path belongs to the link.
- A WikiWord's headline is a headline that begins with it: the word is the
  first run of letters and digits in the headline's text. It is looked for
  in the whole outline, also while a headline is hoisted.
- A WikiWord that has a headline is drawn in amber, the color of the
  changed dot, wherever else it stands, in a headline's text and in a note's
  window. The word that a headline begins with is that headline's name and
  drawn as any text there.
- A WikiWord that no headline begins with is drawn as any text, with an
  amber line under it. So one color
  says WikiWord, the word in it says that there is a headline to go to, and
  the line says that there is none yet. (A paler line of the text's own
  color, the first try, was hard to see at any size of font.)
- The color can be another: the variable `OTLED_WIKI_COLOR` in the
  environment names it, as `#rrggbb` or as one of the terminal's own colors
  by name (`cyan`, `lightred`, `bright blue`) or number. If it names no
  color, otled says so on the status line when it starts and keeps amber.
  The dot stays amber either way. A terminal that has not told its colors
  gets its yellow for amber, and one that cannot color a line draws it in
  the text's color.
- While the cursor is in a WikiWord that a headline begins with, in a
  headline's text, that headline shows where `f2` would go: its first word,
  which is that word, is in reverse video in the WikiWords' color. Only a
  headline that is in the window can show it, and every such headline does
  if several begin with the word. A note's window is in the outline's
  place, so nothing shows it from there.
- In either view, `f2` without Arg takes the first match in this order.
  - The URL or path beginning with `/` or `~/` under the cursor ("URLs").
  - A reference to a defined WikiWord, with the cursor in or just after
    the word. The word that defines a headline is not itself a reference.
    The cursor goes to the start of the defining headline. A note's window
    closes, hidden ancestors open and a hoist is left if necessary.
    `a-left` goes back.
  - An existing filename under the cursor, relative to the outline's directory.
  - The links in the headline's note, listed if there are several.
  - An undefined WikiWord at the cursor. otled asks "No headline begins
    with ... Make one? (Y/N)". Y makes a top-level headline at the end
    of the outline with the cursor behind the word. That is one change
    for `a-bksp`.
- If several headlines begin with the word, they are listed in the
  outline's place, as several URLs are: `up` and `down` choose, `enter` goes
  to the chosen one, `esc` goes back.

- `a-left` goes back to where `f2` left for a WikiWord's headline, and
  `a-right` goes forward again, as a browser does with its pages. otled
  keeps the places that `f2` left, the latest 100 of them:
  - a place is the headline, the cursor's place in its text, the note's
    window with its cursor if that was open, and the hoist, if a headline
    was hoisted. `a-left` puts all of it back: the note's window opens
    again, and the hoist that the way out had left is entered again;
  - each `a-left` goes one place farther back, and each `a-right` one
    forward again. Pressing `f2` from a place gone back to drops the places
    that were ahead;
  - only `f2`'s ways to a headline are kept: to a WikiWord's headline, to
    one chosen from the list, and to one that it made. A search, `c-q p`
    and the other commands that move the cursor leave no place;
  - a place stays with its headline when the outline changes around it. A
    place whose headline is deleted is no place any more, also when the
    undo brings the headline back; a hoisted headline that is gone is no
    hoist, and the place is gone to in what is left;
  - with no place to go to, otled says "No place to go back to" or "No
    place to go forward to";
  - both keys work in a note's window too, which closes for the way. The
    list is not saved with the file.
  SKPlus's own *Go to Previous Position* (`c-q p`) is as it was: one
  position, the headline only, which most commands that move set anew.

## Time tags

SKPlus knows nothing of dates in a headline. In otled a word in a headline's
text that begins with `@` can say when the headline matters, and a filter
shows the headlines that matter now. Nothing of it is in the file but the
words themselves, so SKPlus reads and writes such a file as any other.
- The tags: a day, `@261209` (December 9, 2026), which can have a time of day,
  `@261209_1500` (that day from 3 pm on); a deadline, `@<261209`, which is all
  the time before that day, or before its time of day (`@<261209_1500`); its
  opposite, `@>261209`, not before that day, which is all the time from it on;
  business hours, `@bh`, Monday to Friday from 9:00 to 17:00 by this machine's
  clock, or by the clock of one of four zones of the United States, `@bhw`,
  `@bhm`, `@bhc`, `@bhe` (Pacific, Mountain, Central, Eastern, each with
  daylight time from the second Sunday of March to the first Sunday of
  November; no holidays); a season, `@spring`, `@summer`, `@fall`, `@winter`,
  by the month (spring is March to May); and the mark of a done headline,
  `@!`, with the day it was done if it says one, `@!261209`. Capitals count
  for nothing. A day is written as year, month and day with two digits each;
  the two digits of the year are a year from 2000 to 2099. The whole year can
  be written too (`@20261209`, in each of these tags), and otled itself writes
  it only for a year outside those hundred.
- A word is a tag only where a word can begin (at the text's start, behind a
  space, behind an opening bracket or quote), and only if it is one of these:
  `@walmart`, `@bhx` and the `@` of an email address are text. The signs `<`
  and `>` stand right behind the `@` and before a date: `@<`, `@<bh` and
  `@<<20261209` are text. In a note nothing is a tag.
- A tag is drawn in cyan, as the marks are, so that a typo shows by staying
  plain. `@BH` is a tag. `BH` alone is plain text.
- While the cursor is on a tag, on any of its characters, the status line says
  what the tag is worth at that moment: the day that its digits are, by name,
  and how far off that is. "Wed Dec 9: in 2d"; "deadline Fri Dec 11: 4d away";
  "starts Mon Dec 28: in 3w"; "Mon Nov 30: 1w overdue", and "1w ago" on a
  headline that is done; "done Fri Dec 4: 3d ago"; "business hours, Eastern:
  open, 2h 50min left" or "closed, opens in 15h"; "winter: now, 2mo 3w left"
  or "spring: in 2mo 3w". A day of another year has the year ("Mon Mar 1
  2027"). The time is in the two largest of years, months, weeks and days that
  it has (`y`, `mo`, `w`, `d`: "1y 2mo", "2mo 3w", "2w 3d", "5d"), by the
  calendar, and a tag with a time of day that is less than a day off has hours
  and minutes ("2h 50min"). What otled has to say of a key comes first, until
  the next key, and a note's window and a list say nothing of a tag.
- A word behind `@` becomes the date it stands for: `@today`,
  `@tomorrow`, a day of the week (`@wed`, `@wednesday`: its next occurrence,
  and today if today is that day), a month and day (`@12/9`: in the year that
  puts it today or ahead), also with a year (`@12/9/27`, `@12/9/2027`). Behind
  `@<` or `@>` such a word becomes its date too, and keeps the sign: `@<wed`
  becomes `@<261209`. It becomes the date when the cursor leaves it. The
  cursor is at a word while it is in it or right behind it. So it leaves at a
  space, a period, a comma or a closing bracket typed behind the word, and at
  `left` or `right` once that takes it out; and any key that is not at work
  inside the word finds the date made (`enter`, a key that moves the cursor
  farther or is a command, a save, a paste). At work inside a word are the
  keys that type a character, that delete one (`bksp`, `del`) and that go by
  one (`left`, `right`). A typo costs nothing, however it is taken out: `@,`,
  `bksp`, `<12/31` and a space is `@<261231`. A tag's date is changed in its
  place, all of it or a part: `@<261231` with `12/11` typed for its digits is
  `@<261211`, and so it is with `/11` typed behind its `12` once the other
  digits are out. Who wrote the word does not matter: one that was pasted, or
  that the file had already, becomes its date as well when the cursor has
  been at it and leaves, also on its way through the headline. One that the
  cursor was never at stays. `a-bksp` takes the date back, as a change of its
  own, and puts the cursor back at the word, which becomes its date again
  when the cursor leaves it; the changes that were taken back before it can
  still be put back then. A headline without room for the date keeps the
  word, and the status line says "No room for the date: a headline holds 131071
  characters".
- `a-x` marks the cursor's headline done: `@!` with today's date, at the end
  of its text. On a headline that has a done mark it takes the mark away, each
  one if there are several. A done headline has dimmer ordinary text
  except on the cursor line and in Done this week. Each headline counts
  only its own marks. Completion leaves visibility and folding alone.
- `a-f` puts the list of filters in the outline's place: Now, Today, This
  week, Overdue, Done this week. A letter runs its filter (N, T, W, O, D),
  `enter` runs the one under the bar, and `esc` leaves.
- Now, Today and This week each have a period: this minute; today, from
  midnight to midnight; this week, from Monday to Sunday. A tag holds if its
  time and that period share a moment, and the filter finds a headline that
  has a tag, with every tag holding, and no done mark. So `@261209` holds now
  and today on December 9, and all of its week; with `_1500` it holds now from
  3 pm on; `@bh` holds now during business hours, today on a working day, and
  in any week; `@spring` holds on a day of spring, and in a week that has one.
- A deadline falls under the same rule, and so does its opposite. A date
  without a time of day names its day's first minute, so the day of a deadline
  is itself late: `@<261209` holds now and today through December 8, and no
  more on December 9. `@>261209` holds from December 9 on, with no end. Both
  on one headline make a span, since every tag has to hold: with `@>261201`
  and `@<261209` it holds from December 1 through December 8. Under This week
  each holds as long as the week has a moment of its time: a deadline through
  the week that its day is in (not if that day is the week's Monday), its
  opposite from the week of its day on. A deadline that is not done shows from
  the day it is written, however far off its day is; `@>` is what keeps a
  headline out until a day.
- Overdue finds a headline with a date before today, or with a deadline that
  has passed (at its day's first minute, or at its time of day), and no done
  mark, whatever other tags it has. `@>` is nothing that Overdue asks about.
  Done this week finds one with a done mark whose day is in this week. A
  headline with a done mark is found by no other filter.
- What a filter finds shows as the hoisted block does ("The hoisted block"):
  each headline that it finds is a part, on the top level with all that is
  under it, and one that is found under another is in that one's part. Nothing
  is marked for it. All of that section holds for the view: the commands, what
  is refused, `a-[` inside it, `a-]`, `a-left`. A filter looks at all that is
  in sight (the whole outline, or what is hoisted), inside closed headlines
  too. A headline that it found inside a closed one is hidden again when the
  view is left, unless the cursor is on it: then what hides it is opened.
- The status line names the filter behind the `▲`, counts the parts, and says
  what the cursor's part is under in the outline: "Today: 2 parts, under
  Bank".
- In a filter's view a tag is green if it holds under that filter and red if
  it does not (the terminal's green and its red), as it is at that moment: a
  tag that is changed shows it at once. Overdue colors the dates and the
  deadlines (green for one that has passed) and the done marks (red). Done
  this week colors the done marks alone (green for one of this week). A tag
  that the filter does not ask about is drawn as text. A headline hoisted
  inside the view keeps the view's colors.
- The view has what the filter found when it ran. `a-r` runs the filter again,
  and the new view takes the old one's place; so does another filter that is
  run from inside a view. The cursor stays on its headline if the new view has
  it, and goes to the next part after its place if not. Outside a view `a-r`
  runs the filter that ran last, and says "No filter has run yet" if none has.
- A filter that finds nothing makes no view, and the status line says so
  ("Nothing for Today", "Nothing is overdue"). If it was run from inside a
  view, that view is left.
- A view is no change: the dot does not come on for it, and nothing of it is
  in the file.

## The screen

- No frame, no key legend, no clock and no outline number: one status line
  at the top, and the outline below it down to the screen's last row. The
  status line holds the file's name, the dot for a changed outline, and what
  otled has to say or ask, and then a rule to the window's edge. In a narrow
  window the name gives way to what is said. Of what SKPlus has on its
  frame's top and bottom lines, two things are not there: "Insert", since
  typing always inserts, and "Line n Level n" (in a note "Line n Col n"),
  which no command uses and the indentation shows. otled still knows the
  cursor's line and level, and the replay of the recordings compares them
  with SKPlus's.
- A file in the user's home folder is named as a shell names it:
  `~/SKPLUS/OUTLINE.OTL`, not `/home/NAME/SKPLUS/OUTLINE.OTL`.
- The dot for a changed outline is a large one (`●`) and amber, so that it
  is seen without being loud: a save is owed. SKPlus's is a small dot (`•`)
  on its frame's bottom line.
- While a list is in the outline's place (the keys of `f1`, the Search
  Options, the URLs of `f2`, the filters of `a-f`, what the saves took
  away), the status line
  holds only the dot and what the list is, with its keys: the file's name
  (or the note's headline) says nothing about a list, and is left out.
- SKPlus's refusals and its questions before it deletes hidden headlines
  or replaces text are on the status line. Directional find reports a
  missed match there and leaves the cursor in the text.
  "Replace (Y/N)?" has no N behind it; `enter` is a No all the same.
- SKPlus's boxes "Find" and "Search and Replace" and its menu "Search
  Options" are not boxes over the window; see "Searching".
- The window is as large as the terminal, not 45 rows of 78 columns.
- A window that a long headline has moved sideways is back at the outline's
  left edge as soon as the cursor's column shows there: after `home`, and
  going left once the cursor is in what an unmoved window shows. SKPlus's
  window only follows the cursor, which stops two columns from its left edge.
  So after `home` it is still one column or more away, and headlines of a
  higher level are cut off at the left, "top one" showing as "p one"
  (`wide-end-home`, `wide-end-up-home`, `wide-end-file-start`,
  `search-wide-next-headline`).
- The colors are the terminal's, not SKPlus's (blue text on black, a cyan
  bar, a frame in cyan on blue). The text of headlines and notes and the
  background are the terminal's own. otled sets off these parts:

  | Part | Drawn |
  |------|-------|
  | the bar on the cursor's headline | a soft band: the terminal's background taken 22% of the way to its text color, from where the headline's text starts to the window's edge; the text on it unchanged |
  | a headline of the marked block | a cyan band: the terminal's background taken 35% of the way to cyan (`#00aaaa`, the cyan of SKPlus's bar), from where its text starts to the window's edge, as the bar; the text on it unchanged |
  | the bar on a headline of the marked block | that band, taken 30% of the way to the text color |
  | the marks `≡` and `►` | cyan, except for the dim triangle described below |
  | done headline text, dim triangles and restored entries in the recovery list | 65% of the terminal's text color and 35% of its background |
  | the dot for a changed outline | amber (`#e0a030`), on the terminal's background; on a light background the dot is darker |
  | what otled says when it has not done what a key asked ("Cannot demote here", a refused character, a key that is not a command, a save that failed) | red |
  | the rules of the status line (`═`) | dim: the text's color taken halfway to the background's |

  Cyan and red are the terminal's colors 6 and 1, so they follow its color
  scheme; the amber is otled's own, and so is the cyan of the block's band
  (a gray band, paler than the bar, could not be told from the background
  on every screen). otled asks the terminal for its two
  colors when it starts. A terminal that does not tell them gets the bar in
  reverse video, the marked block in
  reverse video with the dim attribute, the rules with the dim attribute,
  and the dot in its yellow (its color 3).
- SKPlus draws a headline of the marked block gray over the whole row, and
  the cursor's headline with its bar whether it is in the block or not. In
  otled the cursor's headline shows which it is.
- The mark of a closed headline is drawn as `▶` (U+25B6). SKPlus's
  character for it is code page 437's 16, which Unicode gives as `►`
  (U+25BA, a "pointer"). SKPlus's font draws that as a triangle about as
  wide as it is tall; today's fonts draw `►` as a flat arrowhead, and `▶`
  as the triangle. The same character in a headline's text stays `►`.
  When the closed headline is unfinished and every direct child is done,
  the triangle dims even on the cursor line. Deeper descendants have no
  effect. The headline text and note mark keep their usual styles.
- The bar on the cursor's headline starts where the headline's text starts,
  and so does the band on a headline of the marked block. SKPlus's bar
  starts one column before the text, where the mark of a note is, so the
  note's mark is on the bar. In otled the marks are before the bar and
  look the same on every headline.
- The cursor's headline has no mark before its text. SKPlus draws a half
  block (`▌`) there, in the column where a note's mark is, unless the
  headline has a note. In otled the bar alone says which headline the
  cursor is on. The same character in a headline's text stays.
- *Headline Indentation* is the option `--indent N`, not a menu entry.
- `f1` shows a list of otled's keys in the outline's place, each under the
  handbook's name for its command: the outline's keys, or a note's while a
  note is open. Any key takes the list away and does nothing else; a list
  too long for the window has pages, which `pgdn` and `pgup` turn. SKPlus's
  `f1` opens its on-line help, from the file `SKPLUS.HLP`, which otled does
  not read. For a note's commands the names are otled's: the handbook's
  chapter on the Notepad is not in `cmds_key_mappings.md`.
- Where otled shows a key, in the list of keys and on the status line, a
  function key has a capital: `F2`, `F9`. This document, the recordings and
  the tools write `f2`, and otled reads both.

## Not built

otled does what the outliner does with headlines: it moves through them,
opens and closes them, edits their text, and makes, cuts, joins, deletes,
promotes, demotes and moves them. It opens a headline's note, where the keys
that move, type and delete in a headline do the same across the note's lines,
and goes from note to note. It marks a block of headlines, shows and hides
it, goes to its ends, copies, transfers and deletes it, and writes it to a
file of its own. It finds and replaces text in headlines and in notes,
with three of SKPlus's eight Search Options plus *Include Notes*, and types
the time and date. And it has what SKPlus does not:
the sections above.

Still left out: *Block Sort*, a copy of the block of another outline,
the search for words that sound alike, Insert File, a block written as a
text file (`c-k w` writes an .OTL file here), Print, numbering, line
drawing, several outlines at once, Browse mode, the menus and
SKPlus's own help. In a note also the
Notepad's other commands: its blocks, its own search (the outline's goes
through the notes; see "Searching"), reformatting a paragraph,
and its margin, indent and tab settings (the margin is 65 and "Indent" is on,
as SKPlus is installed). A key for one of these says so on the status line.

## Copied for now, though it looks wrong

The real program is the spec, so otled does all of this as SKPlus does. But
each looks like a mistake, or is not what the handbook says, or is not what
one expects. When a recording shows another such thing, it is
copied and added here. When otled departs from one, the entry moves up into
the lists above and its recordings into `DIFFERENT_ON_PURPOSE`.

Not what the handbook says:

- *Block Mark Line* marks or unmarks the headlines under the cursor's
  headline with it, also under an open one. The handbook says that with an
  open headline the marking commands act on that headline only
  (`block-line`, `block-line-top`, `block-line-over-marked`).
- `del` at the end of a headline's text does not join the next headline to
  it. The handbook says it does, as *Delete Word* does (`no-join-on-del`,
  `no-join-on-del-type`).
- *Delete Word* at the end joins the next headline also when that one has hidden
  headlines, which the handbook says prevent it (`join-next-closed`,
  `join-next-kids`).

Looks like a mistake:

- *Search Replace* leaves the previous position as it was
  (`replace-global-previous`).
- *Block Mark Line* does not count as a change of the outline: no dot comes
  on, and exiting alone does not save the marks it set. *Block Mark Start* and
  *End* do count (`block-line`, `block-line-after-start-saved`).
- *Block Mark Line*, given while the block does not show, takes all marks
  away first. *Block Mark Start* and *End* keep them and build on them
  (`block-hide-then-line`, `block-loaded-line`, `block-hide-then-start`,
  `block-loaded-start`).
- A headline made from a marked one, and the lower part of a marked headline
  cut in two, are marked only while the block shows
  (`block-new-headline-mark-not-shown`, `block-cut-headline-mark-not-shown`,
  `block-cut-headline-hidden`).
- *Go to Start of Block* and *Go to End of Block* leave the previous position
  as it was, though every other key that goes to another headline sets it
  (`block-go-start-previous`, `block-go-end-previous`).
- A copy of a block has no notes; a transferred block keeps them
  (`block-copy-note`, `block-transfer-note`).
- *Block Delete* asks nothing. Undo it with `a-bksp`. It also deletes a
  marked headline that is hidden under one that is not marked, which a copy
  or a transfer leaves where it is (`block-delete-hidden-mark`,
  `block-delete-hidden-only`, `block-copy-hidden-mark-stays`,
  `block-transfer-hidden-mark-stays`).
- After a copy the cursor goes to the copy's first headline, unless a marked
  headline before it is hidden: then it stays where it was
  (`block-copy-hidden-mark-stays`). A copy refused with "Destination is in
  block" takes the cursor to the block's first headline once the box is
  gone; a refused transfer does not (`block-copy-inside-next-key`,
  `block-transfer-inside`).
- `bksp` at the start of a headline that cannot join the one above, because
  both have a note or their combined text would exceed 131071 characters,
  still takes the cursor to the end of the upper headline
  (`join-before-both-noted`).
- An outline without headlines, which a file can hold, takes no key at all:
  it can never get a headline (`show-empty-keys`, `empty-type`,
  `enter-empty`).
- The file holds which headline the cursor was on, and a load does not put
  the cursor there: it is on the first headline every time, and `c-q p` takes
  it to the other (`load-cursor-bit`, `load-cursor-bit-hidden`,
  `previous-after-load`). The handbook names that use of `c-q p`.
- *Go to Previous Position* forgets where the cursor was as soon as a
  headline is opened, closed, promoted, demoted or moved, or `bksp` is
  pressed at the start of a text or *Delete Word* at its end: each makes the cursor's
  own headline the previous position, also when it changes nothing or SKPlus
  refuses it (`previous-set-close`, `previous-set-promote-refused`,
  `previous-set-join-refused`).
- `c-q p` to a headline one row below the window leaves the cursor on the
  window's last row, which it otherwise keeps off, and `down` then keeps it
  there (`previous-window-one-below`, `previous-window-one-below-down`).
- After "Cannot promote here" and the like, the next key only takes the
  message away, whatever key it is (`box-then-key`, `box-then-type`). In
  SKPlus the message is in a box over the outline; in otled it is on the
  status line and covers nothing.

- On the outline's last headline `c-q z` opens that headline's own note,
  though the command is to go to the next one; `c-q w` on the first headline
  does nothing (`note-next-on-last`, `note-previous-first`).
- In a note, `tab` with the cursor at the end of the line above or beyond it
  goes to the first character of the cursor's own line, or of a line below,
  and that can be to the left. Pressed again and again, it moves an
  indented line right by its indentation each time
  (`note-tab-beyond-line-above`, `note-tab-past-line-above`,
  `note-tab-past-line-above-twice`, `note-tab-beyond-empty-then-indent`).
- From inside a note, `c-q z` and `c-q w` close the note's window even when
  there is no other note to go to (`note-next-from-note-none`,
  `note-previous-from-note-none`).
- In a note the dedicated keys leave the previous position alone
  (`note-position-kept-arrows`, see also "Retired shortcuts"). It
  is a line and a column, so text typed before it leaves it behind
  (`note-position-typed-before`).

Not what one expects:

- *Promote* and *Demote* move the one headline and not the headlines showing
  under it. An open headline with headlines under it cannot be promoted at
  all, a closed one can; demoted, an open one leaves them beside it
  (`promote-kids`, `promote-closed`, `demote-kids`).
- In an open note SKPlus ignores `f2`. otled follows references
  on `f2` and saves the whole outline on triple Arg followed by `f2`.
- In a note, typing before the margin never wraps the line, however long it
  gets; only a character typed beyond the margin does
  (`note-wrap-not-before-margin`, `note-wrap-wide-start`).
- In a note *Delete Word* removes all the spaces after the word. In a
  headline it removes just one (`note-delete-word-two-spaces`).
- In a note the cursor keeps off the window's last row going down, as in the
  outline, and `pgdn` can leave the note's last line alone at the top
  (`note-scroll-down-7`, `note-page-down-thrice`).
- `pgdn` and `pgup` are not each other's opposite. A window that cannot go
  down by a whole page stays and the cursor goes to the last headline; going
  up it moves as far as it can and the cursor keeps its row
  (`page-down-thrice`, `page-up-window-less-than-a-page`).
- `c-z` goes on scrolling until the outline's last headline is alone on the
  window's first row, in an outline that fits the window as well
  (`scroll-window-down-short-15`).
- A search stops at the outline's end and does not start over at the top,
  so what is above the cursor is never found (`search-before-cursor`,
  `search-from-last`).
- `c-u` ends a *Search Replace* at its question as `esc` does, but says
  "*** INTERRUPTED" (`replace-interrupt`).
