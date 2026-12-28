# The .OTL file format

How SideKick Plus 1.00A (Outlook, its outliner) stores an outline. Every
statement here rests on at least one of three things, described under
"Evidence" at the end:

- **code**: the load and save routines of `SKPOTL.EXE`, disassembled;
- **files**: the 152 complete `.OTL` files kept under `~/SKPLUS`;
- **run**: the real program, driven in DOSBox, loading and saving test files.

Where a statement rests on the code alone, it says so.

All multi-byte numbers are little-endian. Characters are code page 437.

## File

```
file    = magic section section
magic   = 1A 93
section = record* 1A
```

- The magic is the word 931Ah. Anything else gets "File is not an outline"
  (but see "Scrambled files" below).
- SKPlus reads two sections, one after the other, and keeps only the second.
  It writes the first one empty, so in practice a file starts `1A 93 1A`.
  Records put in the first section are read and thrown away (code, run).
- The second section is the outline: a root record, then one record per
  headline, depth first, in the order they show on screen.
- The `1A` that closes a section is looked for only where a record would
  start. If the file simply ends, SKPlus's reader acts as if a `1A` followed
  (code), so it loads a cut-off file without complaint. `otl` refuses one.

Every file SKPlus writes therefore starts with these nine bytes and ends
with `1A`:

```
1A 93  1A  FF 00 FF FF FF FF
magic  |   root record: no text, FF, attr 00, open FFFF, delta -1
       first section, empty
```

## Record

| Bytes | Field |
|------:|-------|
| n     | the headline's text, packed (below); there is no length |
| 1     | terminator, `FF` |
| 1     | attribute bits |
| 2     | open word |
| 2     | delta: signed level change from the record before |
| 2 + m | only if attribute bit 80h is set: note length m, then the note |

The root record has no text, attribute 00, open word FFFF and delta -1. It
is the invisible parent of the top-level headlines.

The delta is a signed 16-bit integer and the note length is an unsigned
16-bit integer. The writers in this repository reject a climb of more than
32,768 levels in one record or a note longer than 65,535 bytes.

### Text

Reading, byte by byte:

| Byte        | Meaning |
|-------------|---------|
| `10`-`7F`   | that character |
| `81`-`FE`   | the character `byte AND 7Fh`, then a space |
| `80`        | the next byte is a character as it stands |
| `FF`, `00`-`0F` | end of the text |

- `A0` is thus two spaces, and `hi there` is stored as `68 E9 74 68 65 72 65`.
- The `80` escape carries what the other rules cannot: characters below 10h
  and from 7Fh up, such as the line-drawing characters (run).
- SKPlus always ends the text with `FF`. Its reader also stops at any byte
  below 10h, keeps that byte with the headline, and writes it back in place
  of the `FF` (code, run). No file of its own making has one.
- A headline holds at most 254 characters; the reader drops the rest (code,
  run). SKPlus's own editor can make one of 255, by a character typed before
  the end of a headline of 254, and saves all 255; the next load loses the
  last (cases `type-limit-insert`, `type-limit-full-insert`).

Writing: a space is folded into the high bit of the byte before it, unless
it is the first character of the headline or that byte already has its high
bit set. Characters below 10h or from 7Fh up are written as `80` and the
character.

Three quirks of SKPlus's writer:

1. A headline's text can straddle two 4096-byte pages of the heap SKPlus
   keeps texts in. The writer handles the two pieces separately, so if the
   second piece starts with a space, that space is written as a plain `20`
   instead of being folded. It reads back the same. One headline in
   `OUTLINE.OTL` has carried such a space through 66 saves (files, code).
2. A space after an escaped character is folded into the escaped byte:
   tab then space comes out as `80 89`, which reads back as the single
   character 89h (code only).
3. A headline that starts with the character 1Ah is written as is, and the
   reader then takes that byte for the end of the outline (code only).

`otl`'s writer folds every space it can (so it differs from quirk 1 by that
one byte), never folds into an escaped character, and escapes a leading 1Ah.
SKPlus reads all three correctly.

### Attribute bits

| Bit | Meaning |
|-----|---------|
| 80h | A note follows the record. |
| 40h | Shown at the left edge, whatever its level. SKPlus honors and keeps the bit (run). It has code that flips it, turning the indent into leading spaces and back, but no key or menu entry in `SKPOTL.EXE` leads there, and no file has the bit. |
| 20h | The cursor was on this headline when the file was saved. Exactly one record has it in a file that SKPlus wrote. After a load the cursor is on the first headline all the same, and this headline is the previous position, where `c-q p` goes; with the bit on two records it is the later one, and with the bit on none there is no previous position (run). |
| 08h | A later headline is a sibling of this one. SKPlus ignores the stored value and works the bit out again from the deltas as it loads (code). |
| 04h | The headline is in the marked block (*Block Mark Line*, *Start*, *End*). See below. |
| 10h, 02h, 01h | Unused: never set in a file, and nothing in the outliner's code tests or sets them. |

Marks do not survive a plain load and save. After a load the marked
headlines are marked but not shown as such, the state *Block Mark
Hide/Display* (`c-k-h`) toggles, and the save writes bit 04h only for marks
that are showing. Load, `c-k-h`, save keeps them; load, save drops them (run).

### Open word

Bit 0 set means open: the headlines under this one show. Bit 0 clear means
closed: they are hidden and the headline gets the arrow symbol. SKPlus writes
`FFFF` and `FFFE`.

- A headline with nothing under it can be closed too; it shows no arrow
  (run). *Headline Open One Level* (`kp+`) opens the deepest level that is
  showing and closes each headline it reveals, with or without children, so
  that only one more level appears; that is where most closed leaves come
  from. *Headline Close One Level* (`kp-`) closes the deepest headlines that
  still show something (files, run).
- The low byte has one bit per window. A window that shows an outline which
  another window already shows takes the next free bit, so each can open and
  close headlines on its own (code only). With one window per outline it is
  always bit 0.
- SKPlus changes only the bit it is using and writes the rest back as read:
  `FFFD` came back as `FFFD`, and showed as open (run).

### Delta

The headline's level minus the level of the record before it. The root is at
-1, so the root's own delta is -1 and the first headline's is +1.

Reading (code, run):

| Delta | Result |
|-------|--------|
| above 0 | a child of the record before, one level down, whatever the number |
| exactly 2 | the end of the outline: this record and all that follow are dropped |
| 0 | the next sibling of the record before |
| below 0 | up that many levels, then the next sibling |

The "exactly 2" case is an accident: the routine that reads a record returns
the delta, and uses 2 to report the end of the section. SKPlus never writes
a delta above +1.

### Note

Bit 80h set: a 16-bit length, then that many bytes of text, not packed. Lines
end with CR LF.

## Scrambled files

The loader also accepts a first word of 1A41h (`41 1A`) or 1A93h (`93 1A`).
For such a file it unscrambles each 128-byte block before use: working back
from the end of the block, every word is XORed with the scrambled word that
follows it, and the last word with the block's first word. The 1.00A writer
never scrambles. I have no such file and `otl` rejects them (code only).

## What otl does with all this

- Reads exactly what is described above; the root record is not shown as a
  headline.
- Refuses a file without the magic, and one that ends before its closing
  `1A` (an unfinished write).
- `--validate` reports what SKPlus would not have written: a wrong sibling
  bit, unused attribute bits, a delta above +1, an open word other than
  FFFF or FFFE, a terminator other than FF, more or fewer than one cursor,
  records in the first section, bytes after the end.
- Text and notes are decoded as code page 437 unless `--enc` says otherwise.
  The library's ASCII writer substitutes one `?` per non-ASCII character.
- The record writer derives bit 80h from the presence of a note, including
  an empty one. It checks the text terminator and the 16-bit note length
  before appending the record. The canonical dump shows unused attribute
  bits as a hexadecimal mask.

## Evidence

### Code

`SKPOTL.EXE` here is the outliner-only build made by `INSTALL.EXE` from
SideKick Plus 1.00A: 204,960 bytes, SHA-256 starting `6a0abeb26853185b`. The
outliner's code is the segment at 1E39h in the load image; file offset =
1E390h + 340h + the offsets below.

The same 26,352 bytes of code sit, unchanged, in the stock `SKPLUS.EXE`
(from file offset 19F40h) and in `SKMAIN.BIN` (from 56E90h), so the offsets
below hold for any build that includes Outlook. To find the segment in
another build, search for `41 1A 93 1A 1A 93`; it is at offset 54F3.

Only these routines were read, about a fifth of the segment. There is no
full listing. `tools/skdis.py` disassembles any stretch of the segment, and
finds what refers to a routine or to a field of a headline.

| Offset | Routine |
|--------|---------|
| 54F3   | the three accepted first words: `41 1A`, `93 1A`, `1A 93` |
| 55B9   | open a file and classify it by its first word |
| 56E8   | read the next 128-byte block, unscrambling if need be |
| 5769   | next byte from the block; returns 1Ah once the file has ended |
| 5896   | load one section (called twice in a row, at 5C2D and 5C30) |
| 57D3   | read one record: text, terminator, attribute, open word, delta; returns the delta, or 2 at the end |
| 586E   | read a note |
| 08D3   | hang a new headline on the tree according to its delta; sets and clears bit 08h |
| 29CB   | save: writes the magic, `1A`, then calls 2832 |
| 2832, 2844 | write every record; 2844 maps the in-memory mark and cursor to bits 04h and 20h |
| 274A   | pack one piece of text |
| 280F   | write a note |
| 27BF   | write `1A` |
| 2589   | call a routine for each piece of a text or note in the paged heap |
| 3F82, 3F5C, 3F6F | *Block Mark Line*, *Start*, *End* |
| 4264, 427B | turn shown marks into hidden ones, and back |
| 06E0   | walk the tree; goes below a headline only if its open bit is set |
| 38F9   | pick the open-word bit for a window |
| 1867   | column where a headline's text starts; no indent if bit 40h is set |
| 1CB0   | flip bit 40h; nothing refers to this address |

In memory a headline is a 16-byte block: first child (0), next sibling or,
for the last sibling, parent (2), text handle (4), then the six bytes that
go to the file unchanged, from the terminator to the delta (6-B), and the
note handle (C). That is why the terminator and the sibling bit are in the
file at all.

### Files

`make roundtrip` reads every `.OTL` under `~/SKPLUS` and compares it in
memory with the bytes written from the parsed tree. It also checks the
editor's output, allowing for its initial cursor position. In the original
check of 166 files (2026-12-03), 86 come
back byte for byte; 66 differ by the single plain space of quirk 1; 14 are
empty or cut off, snapshots the watcher took in the middle of a save, and
are rejected. None has an unused bit, a delta above +1, an open word other
than FFFF or FFFE, a terminator other than FF, or a wrong sibling bit.

The recorded cases have a different purpose. The generator deliberately
omits sibling flags that SKPlus recomputes. To test both writers against
these inputs as well as the recorded saves, run
`cargo test both_writers_agree_on_recorded_outlines`. The case
`delete-before-at-start/in.OTL` also contains recording output after the
closing section marker. The reader stops at the marker.

### Run

SideKick Plus 1.00A ran in DOSBox on an off-screen X server, with keys sent
to it and the screen captured. `testdata/skplus_features.OTL` is a file
written by `otl`'s writer that SKPlus loaded and, after `c-k-h`, saved back
byte for byte. It holds: an open word of FFFD on an open headline; a
headline with bit 40h; one whose text ends with 05h; a closed headline with
two children, one marked; line-drawing characters; leading, double and
triple spaces; a note; a marked last headline.

`tools/skplus-run.sh` does such a run: it gives SKPlus a file and some
keys, and keeps the file it saves and two pictures of its screen.
`tools/skplus-cases.py` writes the test files used here and prints the run
for each row below that ends in a save.

What the runs showed:

| Done | Result |
|------|--------|
| load the fixture, save | identical but for the two marks, which were dropped |
| load it, `c-k-h`, save | identical |
| on screen | bit 40h headline at the left edge; FFFD headline open; FFFE headline with arrow, children hidden; line-drawing characters drawn |
| `c-k-l` on a headline with two children, save | bit 04h on all three |
| `f7`, down twice, `f8`, save | bit 04h on the three headlines spanned |
| a file with deltas +3 and then +2 | +3 loaded as a child and was saved as +1; the +2 record and those after it were gone |
| a file with records in the first section | they did not appear, and the save wrote the first section empty |
| `c-i` (*Insert Tab*) on a headline, save | leading spaces added to the text; bit 40h not set |
| A > B > C > D all open, plus leaf B2 under A: `c-kp-` on A, `kp+`, save | A open; B and B2 closed; C and D untouched |
| the same, `kp+` a second time | A, B and B2 open; C closed |
| the same file, `kp-` on A, save | only C closed |
| a closed headline with nothing under it | no arrow on screen |
| marks after `c-k-h` | the marked headlines drawn as bars |
| a file with bit 20h on the fourth headline, and one with it on a hidden headline | the cursor starts on the first headline; the save puts the bit there |
| the same two files, then `c-q p` | the cursor goes to the headline that has the bit; the closed headline that hid it is opened |
