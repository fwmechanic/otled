//! A note while its window is open: what SKPlus's Notepad does with the note of
//! one headline.
//!
//! Like the outline, this knows nothing of a terminal: keys come in by name and
//! the window's rows go out as text. What each key does was taken from recordings
//! of the real program (the `note-` cases under `testdata/cases/`, described in
//! `about_skplus/outliner_behavior.md`); the outline's tests replay them.

use crate::history::History;
use crate::key::{Base, Key, KeyGroup};
use crate::outline::{cp437_byte, screen_char};
use crate::url::{self, Url};
use crate::wiki;
use std::ops::Range;

/// SKPlus's window for a note: the size the recordings were made at.
pub const SKPLUS_NOTE_ROWS: usize = 8;
pub const SKPLUS_NOTE_COLS: usize = 48;

/// The right margin (SKPlus's "Margin 65"): a character typed beyond it wraps a
/// line that has more characters than this.
pub const MARGIN: usize = 65;

/// The most characters a line has. SKPlus's Notepad breaks a longer one in two
/// when it opens the note ("Line too long - CR inserted").
pub const MAX_LINE_CHARS: usize = 248;

/// The most bytes a note has, CR LF between its lines counted: all that the
/// file can hold, which stores a note's length in two bytes.
pub const MAX_NOTE_BYTES: usize = 65_535;

/// What SKPlus's Notepad holds: of a longer note it keeps the first 8192 bytes
/// once the note's window has been opened there.
pub const SKPLUS_NOTE_BYTES: usize = 8192;

const LINE_END: &[u8] = b"\r\n";

/// What a key led to, for the outline that owns the note.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    ReadOnly,
    Done,
    /// `c-k` or `c-q`: the next key completes the command.
    Prefix,
    /// `esc`: back to the outline.
    Close,
    /// `c-q w` and `c-q z`: to the note of another headline.
    PreviousNote,
    NextNote,
    /// `f1`: show the list of keys.
    Help,
    /// The key would have made a line, or the note, longer than it can be.
    LineFull,
    NoteFull,
    /// The key was taken, and the note is now longer than SKPlus's Notepad holds.
    BeyondSkplus,
    /// `c-c`: copy the note out, to the host's clipboard.
    Copy,
    /// `c-v`: paste what the host's clipboard holds.
    Paste,
    /// `a-u`: open a URL of the note.
    Url,
    /// `a-left` and `a-right`: back to where `a-u` left for a WikiWord's
    /// headline, and forward again. The outline's.
    Back,
    Forward,
    /// `c-d` or `c-q t`: type the time and date at the cursor.
    Date,
    /// `c-q f`, `c-q a` and `c-l`: the outline's *Search Find*, *Search
    /// Replace* and *Search Again*, which start at the note's cursor; and
    /// `c-q o`, its *Search Options*.
    Find,
    Replace,
    Again,
    Options,
    /// `a-bksp` with no change to take back, `as-bksp` with none to put back.
    NothingToUndo,
    NothingToRedo,
    NoSuchChar(char),
    Unknown(Key),
}

/// A note's keys, for the list that `f1` shows while a note's window is open:
/// every key `Note::key` takes as a command. The names are otled's, after the
/// handbook's names for what the same keys do in a headline; its chapter on the
/// Notepad is not in about_skplus/cmds_key_mappings.md.
pub const KEYS: &[KeyGroup] = &[
    KeyGroup {
        title: "Moving in a note",
        commands: &[
            ("up, c-e", "Go to Previous Line"),
            ("down, c-x", "Go to Next Line"),
            ("pgup, c-r", "Go to Previous Screen"),
            ("pgdn, a-c", "Go to Next Screen"),
            ("c-home, c-q e", "Go to Start of Window"),
            ("c-end, c-q x", "Go to End of Window"),
            ("c-pgup, c-q r", "Go to Start of Note"),
            ("c-pgdn, c-q c", "Go to End of Note"),
            ("c-q p", "Go to Previous Position"),
            ("c-w", "Scroll Up"),
            ("c-z", "Scroll Down"),
            ("left, c-s", "Go to Previous Character"),
            ("right, a-d", "Go to Next Character"),
            ("c-a", "Go to Previous Word"),
            ("c-f", "Go to Next Word"),
            ("home, c-q s", "Go to Start of Line"),
            ("end, c-q d", "Go to End of Line"),
        ],
    },
    KeyGroup {
        title: "Inserting",
        commands: &[
            ("c-d, c-q t", "Insert Time & Date at Cursor"),
            ("enter, c-m", "New Line"),
            ("tab, c-i", "Tab, to under the line above"),
        ],
    },
    KeyGroup {
        title: "Deleting",
        commands: &[
            ("bksp, c-h", "Delete Previous Character"),
            ("del, c-g", "Delete Character"),
            ("c-t", "Delete Word"),
            ("c-q y", "Delete Rest of Line"),
            ("c-y", "Delete Line"),
        ],
    },
    KeyGroup {
        title: "Undo",
        commands: &[
            ("a-bksp", "Undo last change to the note"),
            ("as-bksp", "Redo it"),
        ],
    },
    KeyGroup {
        title: "Searching",
        commands: &[
            ("c-q f", "Search Find"),
            ("c-q a", "Search Replace"),
            ("c-l", "Search Again"),
            ("c-q o", "Search Options"),
            ("F3", "Find forward"),
            ("F4", "Find backward"),
        ],
    },
    KeyGroup {
        title: "Notes",
        commands: &[
            ("esc", "Close the note"),
            ("c-c", "Copy note to the clipboard"),
            ("c-v", "Paste from the clipboard"),
            ("kp-center, F10", "Arg: type or select text"),
            ("kp+, as-c", "With Arg: copy selected text"),
            ("ins", "Paste from the internal clipboard"),
            ("a-u", "Open a URL, or follow a WikiWord"),
            ("a-left", "Go back to where a-u came from"),
            ("a-right", "Go forward again"),
            ("c-q w", "Go to Previous Attached Note"),
            ("c-q z", "Go to Next Attached Note"),
            ("F1", "This list of keys"),
        ],
    },
];

/// A command of the Notepad, by the handbook's name for it where it has one.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Command {
    Up,
    Down,
    Left,
    Right,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    PageUp,
    PageDown,
    Start,
    End,
    WindowStart,
    WindowEnd,
    ScrollUp,
    ScrollDown,
    Previous,
    NewLine,
    Tab,
    DeleteBefore,
    Delete,
    DeleteWord,
    DeleteLine,
    DeleteRest,
}

/// The text of one note, cut into its lines, with the cursor and the window on it.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// The lines, as bytes of code page 437, without the CR LF that parts them in
    /// the file. There is always at least one.
    lines: Vec<Vec<u8>>,
    /// The cursor's line and column, from 0. The column can be beyond the line's end.
    row: usize,
    col: usize,
    /// The line on the window's first row and the column at its left edge.
    top: usize,
    left: usize,
    /// The previous position, where *Go to Previous Position* goes: a line and a
    /// column, from 0. It starts at the note's first character each time the
    /// window is opened. SKPlus's Notepad puts the cursor's place there before a
    /// command given by a Ctrl-letter key, and by no other (see `key`).
    previous: (usize, usize),
    /// The window's size in rows and columns.
    rows: usize,
    cols: usize,
    /// The text changed since the window was opened: SKPlus's dot on the window's
    /// frame. Like the outline's, it is set here only by a key that left the text
    /// other than it was.
    changed: bool,
    /// The text changed by the last key.
    edited: bool,
    /// The changes made to the note, for `a-bksp` and `as-bksp`. The note's
    /// headline keeps them while the window is closed.
    history: History<Vec<u8>>,
}

impl Note {
    /// Open a headline's note, or a new one for a headline without: the cursor at
    /// the start of its first line.
    pub(crate) fn open(text: Option<&[u8]>, rows: usize, cols: usize) -> Note {
        let lines: Vec<Vec<u8>> = lines_of(text.unwrap_or(b""))
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect();
        let mut note = Note {
            history: History::default(),
            lines,
            row: 0,
            col: 0,
            top: 0,
            left: 0,
            previous: (0, 0),
            rows: 1,
            cols: 1,
            changed: false,
            edited: false,
        };
        note.set_size(rows, cols);
        note
    }

    /// The cursor's line and its place in it, for a search to start at. A
    /// cursor beyond the line's end is at its end.
    pub(crate) fn place(&self) -> (usize, usize) {
        (self.row, self.col.min(self.lines[self.row].len()))
    }

    /// The cursor goes to a place that a search found, and the window follows.
    pub(crate) fn go_to(&mut self, row: usize, col: usize) {
        self.edited = false;
        self.history.key();
        self.row = row.min(self.lines.len() - 1);
        // Keep virtual columns on short lines and reach real matches beyond
        // the normal editing limit in imported notes.
        self.col = col.min(self.lines[self.row].len().max(MAX_LINE_CHARS));
        self.follow();
    }

    /// *Search Replace* in a note: `with` takes the place of the `len`
    /// characters at `col` of line `row`, and the cursor goes behind it. The
    /// line is not cut at the margin. If the line or the note comes out longer
    /// than it can be, nothing is replaced. The note's undo takes it back.
    pub(crate) fn replace(&mut self, row: usize, col: usize, len: usize, with: &[u8]) -> Step {
        self.edited = false;
        self.history.key();
        if self
            .lines
            .get(row)
            .is_none_or(|line| line.len() < col + len)
        {
            return Step::Done;
        }
        self.change(|note| {
            note.lines[row].splice(col..col + len, with.iter().copied());
            (note.row, note.col) = (row, col + with.len());
        })
    }

    /// The columns of the window's row that show `cols` of line `row`: where
    /// the text is that *Search Replace* asks about.
    pub fn window_cells(&self, row: usize, cols: Range<usize>) -> Option<(usize, Range<usize>)> {
        let at = row.checked_sub(self.top).filter(|&at| at < self.rows)?;
        let shown = |col: usize| col.saturating_sub(self.left).min(self.cols);
        let cells = shown(cols.start)..shown(cols.end);
        (!cells.is_empty()).then_some((at, cells))
    }

    /// The note as the file holds it, the lines parted by CR LF. A note without
    /// any text is no note: SKPlus takes the headline's mark away when its window
    /// closes.
    pub(crate) fn bytes(&self) -> Option<Vec<u8>> {
        let text = self.lines.join(LINE_END);
        (!text.is_empty()).then_some(text)
    }

    /// The changes made to the note so far, for its headline to keep while the
    /// window is closed, and the same given back when it opens again.
    pub(crate) fn take_history(&mut self) -> History<Vec<u8>> {
        self.history.key();
        std::mem::take(&mut self.history)
    }

    pub(crate) fn set_history(&mut self, history: History<Vec<u8>>) {
        self.history = history;
    }

    /// The changes are this note's: the latest left the lines that are there,
    /// and so did taking back the one that can be put back.
    #[cfg(test)]
    pub(crate) fn history_fits(&self) -> bool {
        self.history.fits(&self.lines)
    }

    fn size(&self) -> usize {
        self.lines.iter().map(Vec::len).sum::<usize>() + LINE_END.len() * (self.lines.len() - 1)
    }

    /// The note's lines, as bytes of code page 437.
    pub(crate) fn lines(&self) -> &[Vec<u8>] {
        &self.lines
    }

    pub(crate) fn set_size(&mut self, rows: usize, cols: usize) {
        self.rows = rows.max(2);
        self.cols = cols.max(2);
        self.follow();
    }

    /// The text changed since the window was opened.
    pub fn changed(&self) -> bool {
        self.changed
    }

    /// The text changed by the last key.
    pub(crate) fn edited(&self) -> bool {
        self.edited
    }

    /// The cursor's line and column, from 1: SKPlus's "Line n Col n".
    pub fn line_and_col(&self) -> (usize, usize) {
        (self.row + 1, self.col + 1)
    }

    /// The window row and column the cursor is on.
    pub fn cursor_row(&self) -> usize {
        self.row - self.top
    }

    pub fn cursor_col(&self) -> usize {
        self.col - self.left
    }

    /// The window's rows from the top, without trailing spaces; fewer than its
    /// height where the note ends.
    pub fn window(&self) -> Vec<String> {
        self.lines
            .iter()
            .skip(self.top)
            .take(self.rows)
            .map(|line| {
                let shown: String = line
                    .iter()
                    .skip(self.left)
                    .take(self.cols)
                    .map(|&b| screen_char(b))
                    .collect();
                shown.trim_end().to_string()
            })
            .collect()
    }

    /// The URLs in the note (`crate::url`), in their order.
    pub fn urls(&self) -> Vec<Url> {
        url::urls(&self.lines)
    }

    /// The URL the cursor is on, if it is on one.
    pub fn url_at_cursor(&self) -> Option<String> {
        let on = |url: &Url| {
            let mut parts = url.parts.iter();
            parts.any(|(row, cols)| *row == self.row && cols.contains(&self.col))
        };
        self.urls().into_iter().find(on).map(|url| url.text)
    }

    /// For each row of the window, the columns of it that show a part of a URL.
    pub fn window_links(&self) -> Vec<Vec<Range<usize>>> {
        self.in_window(self.urls().into_iter().flat_map(|url| url.parts))
    }

    /// The WikiWord that the cursor is in or right behind, if it is at one
    /// (`crate::wiki`).
    pub fn wiki_at_cursor(&self) -> Option<Vec<u8>> {
        let at_cursor = |(row, at): &(usize, Range<usize>)| {
            *row == self.row && at.start <= self.col && self.col <= at.end
        };
        let (row, at) = wiki::wiki_words(&self.lines).into_iter().find(at_cursor)?;
        Some(self.lines[row][at].to_vec())
    }

    /// For each row of the window, the columns of it that show a WikiWord
    /// that `is_name` knows: one that some headline begins with.
    pub fn window_wiki(&self, is_name: impl Fn(&[u8]) -> bool) -> Vec<Vec<Range<usize>>> {
        let words = wiki::wiki_words(&self.lines).into_iter();
        self.in_window(words.filter(|(row, at)| is_name(&self.lines[*row][at.clone()])))
    }

    /// Columns of the note's lines as columns of the window's rows, as far as
    /// the window shows them.
    fn in_window(
        &self,
        parts: impl Iterator<Item = (usize, Range<usize>)>,
    ) -> Vec<Vec<Range<usize>>> {
        let rows = self.lines.len().saturating_sub(self.top).min(self.rows);
        let mut links = vec![Vec::new(); rows];
        for (row, cols) in parts {
            let from = cols.start.max(self.left) - self.left;
            let to = cols
                .end
                .min(self.left + self.cols)
                .saturating_sub(self.left);
            if (self.top..self.top + rows).contains(&row) && from < to {
                links[row - self.top].push(from..to);
            }
        }
        links
    }

    // ---- keys ----

    /// Give the note a key; `first` is the `c-k` or `c-q` it completes, if any.
    pub(crate) fn key(&mut self, first: Option<Key>, key: Key, read_only: bool) -> Step {
        use Command::*;
        self.edited = false;
        // Any key but a typed character ends a stretch of typing.
        self.history.key();
        let none = !key.ctrl && !key.alt && !key.shift;
        let ctrl = key.ctrl && !key.alt && !key.shift;
        let alt = !key.ctrl && key.alt && !key.shift;
        let alt_shift = !key.ctrl && key.alt && key.shift;
        let command = match first {
            // The second key counts the same with or without Ctrl.
            Some(first) => {
                let letter = match key.base {
                    Base::Char(c) if !key.alt => c.to_ascii_lowercase(),
                    _ => return Step::Unknown(key),
                };
                match (first.base, letter) {
                    (Base::Char('q'), 's') => LineStart,
                    (Base::Char('q'), 'd') => LineEnd,
                    (Base::Char('q'), 'r') => Start,
                    (Base::Char('q'), 'c') => End,
                    (Base::Char('q'), 'e') => WindowStart,
                    (Base::Char('q'), 'x') => WindowEnd,
                    (Base::Char('q'), 'p') => Previous,
                    (Base::Char('q'), 'y') => DeleteRest,
                    (Base::Char('q'), 't') => return Step::Date,
                    (Base::Char('q'), 'f') => return Step::Find,
                    (Base::Char('q'), 'a') => return Step::Replace,
                    (Base::Char('q'), 'o') => return Step::Options,
                    (Base::Char('q'), 'w') => return Step::PreviousNote,
                    (Base::Char('q'), 'z') => return Step::NextNote,
                    _ => return Step::Unknown(key),
                }
            }
            None => match key.base {
                Base::Up if none => Up,
                Base::Char('e') if ctrl => Up,
                Base::Down if none => Down,
                Base::Char('x') if ctrl => Down,
                Base::Left if none => Left,
                Base::Char('s') if ctrl => Left,
                Base::Right if none => Right,
                // SKPlus has this on `c-d`, which here types the time and date.
                Base::Char('d') if alt => Right,
                Base::Char('d') if ctrl => return Step::Date,
                Base::Char('a') if ctrl => WordLeft,
                Base::Char('f') if ctrl => WordRight,
                Base::Home if none => LineStart,
                Base::End if none => LineEnd,
                Base::PageUp if none => PageUp,
                Base::Char('r') if ctrl => PageUp,
                Base::PageDown if none => PageDown,
                // SKPlus has these two commands on `c-c` and `c-v`, which
                // here are the clipboard's keys.
                Base::Char('c') if alt => PageDown,
                Base::PageUp if ctrl => Start,
                Base::PageDown if ctrl => End,
                Base::Home if ctrl => WindowStart,
                Base::End if ctrl => WindowEnd,
                Base::Char('w') if ctrl => ScrollUp,
                Base::Char('z') if ctrl => ScrollDown,
                Base::Enter if none => NewLine,
                Base::Char('m') if ctrl => NewLine,
                Base::Tab if none => Tab,
                Base::Char('i') if ctrl => Tab,
                Base::Backspace if none => DeleteBefore,
                Base::Char('h') if ctrl => DeleteBefore,
                Base::Delete if none => Delete,
                Base::Char('g') if ctrl => Delete,
                Base::Char('t') if ctrl => DeleteWord,
                Base::Char('y') if ctrl => DeleteLine,
                Base::Esc if none => return Step::Close,
                Base::F(1) if none => return Step::Help,
                // SKPlus has no such keys: it has no clipboard but its own.
                Base::Char('c') if ctrl => return Step::Copy,
                Base::Char('v') if ctrl => return Step::Paste,
                Base::Char('u') if alt => return Step::Url,
                Base::Left if alt => return Step::Back,
                Base::Right if alt => return Step::Forward,
                // SKPlus's Notepad has a search of its own; here the outline's
                // goes through the notes.
                Base::Char('l') if ctrl => return Step::Again,
                // Nor these two. Its *Delete Undo Line* (`c-q l`), which puts
                // the cursor's line back, is not here: this undo does more.
                Base::Backspace if (alt || alt_shift) && read_only => return Step::ReadOnly,
                Base::Backspace if alt => return self.undo(),
                Base::Backspace if alt_shift => return self.redo(),
                Base::Char('k' | 'q') if ctrl => return Step::Prefix,
                // The key that opened the window does nothing in it.
                Base::F(9) if none => return Step::Done,
                // Any other character goes into the note, the keypad's `*` too.
                Base::Char(c) | Base::Keypad(c) if none => {
                    if read_only {
                        return Step::ReadOnly;
                    }
                    let Some(byte) = cp437_byte(c) else {
                        return Step::NoSuchChar(c);
                    };
                    self.history.typed();
                    return self.change(|note| note.put(byte));
                }
                _ => return Step::Unknown(key),
            },
        };
        if read_only
            && matches!(
                command,
                NewLine | Tab | DeleteBefore | Delete | DeleteWord | DeleteLine | DeleteRest
            )
        {
            return Step::ReadOnly;
        }
        // The previous position is the cursor's place before a command that came
        // by a letter key, the second key of `c-q` included. The same command
        // by an arrow or another named key leaves it alone, and so do `c-i`
        // and `c-m`. (In SKPlus the letter keys are all Ctrl keys; here its
        // `c-c` and `c-d` are `a-c` and `a-d`.)
        let by_letter = match (first, key.base) {
            (Some(_), _) => true,
            (None, Base::Char(c)) => (ctrl || alt) && !matches!(c, 'i' | 'm'),
            _ => false,
        };
        self.change(|note| {
            if by_letter && command != Previous {
                note.previous = (note.row, note.col);
            }
            note.run(command)
        })
    }

    /// Do what a key says. If the text comes out other than it was, the note has
    /// changed; if a line or the note comes out longer than it can be, the key
    /// is refused and nothing has happened.
    fn change(&mut self, change: impl FnOnce(&mut Note)) -> Step {
        // The copy to go back to has no need of the changes made so far.
        let history = std::mem::take(&mut self.history);
        let before = self.clone();
        self.history = history;
        change(self);
        let changed = self.lines != before.lines;
        if changed {
            // Lines that were too long when the note was opened stay as they are.
            let longest = |lines: &[Vec<u8>]| lines.iter().map(Vec::len).max().unwrap_or(0);
            let full = if longest(&self.lines) > MAX_LINE_CHARS.max(longest(&before.lines)) {
                Some(Step::LineFull)
            } else if self.size() > MAX_NOTE_BYTES.max(before.size()) {
                Some(Step::NoteFull)
            } else {
                None
            };
            if let Some(full) = full {
                let history = std::mem::take(&mut self.history);
                *self = before;
                self.history = history;
                return full;
            }
            self.changed = true;
            self.edited = true;
        }
        // The cursor's farthest place, also behind a longer line from a file.
        self.col = self.col.min(MAX_LINE_CHARS);
        self.follow();
        let beyond = before.size() <= SKPLUS_NOTE_BYTES && self.size() > SKPLUS_NOTE_BYTES;
        if changed {
            let (from, to) = ((before.row, before.col), (self.row, self.col));
            self.history.record(before.lines, from, &self.lines, to);
        }
        if beyond {
            return Step::BeyondSkplus;
        }
        Step::Done
    }

    /// `a-bksp`: take back the latest change to the note. The cursor goes where
    /// it was before that change.
    fn undo(&mut self) -> Step {
        let size = self.size();
        match self.history.take_back(&mut self.lines) {
            Some(put) => self.after_put_back(put.cursor, size),
            None => Step::NothingToUndo,
        }
    }

    /// `as-bksp`: make again the change that `a-bksp` took back last. The cursor
    /// goes where it was after that change.
    fn redo(&mut self) -> Step {
        let size = self.size();
        match self.history.put_back(&mut self.lines) {
            Some(put) => self.after_put_back(put.cursor, size),
            None => Step::NothingToRedo,
        }
    }

    /// The note is as it was before a change, or after it again, and the
    /// cursor goes to `cursor`: that is a change of the text like any other,
    /// and `size` was the note's size before it. A previous position stays
    /// within the note.
    fn after_put_back(&mut self, cursor: (usize, usize), size: usize) -> Step {
        (self.row, self.col) = cursor;
        self.changed = true;
        self.edited = true;
        self.previous.0 = self.previous.0.min(self.lines.len() - 1);
        self.follow();
        if size <= SKPLUS_NOTE_BYTES && self.size() > SKPLUS_NOTE_BYTES {
            return Step::BeyondSkplus;
        }
        Step::Done
    }

    fn run(&mut self, command: Command) {
        let last = self.lines.len() - 1;
        let len = self.lines[self.row].len();
        // A page is the window less one row.
        let page = self.rows - 1;
        match command {
            Command::Up => self.row = self.row.saturating_sub(1),
            Command::Down => self.row = (self.row + 1).min(last),
            Command::Left => self.col = self.col.saturating_sub(1),
            Command::Right => self.col += 1,
            Command::WordLeft => self.word_left(),
            Command::WordRight => self.word_right(),
            Command::LineStart => self.col = 0,
            Command::LineEnd => self.col = len,
            // The window and the cursor both go a page; the cursor keeps its row.
            Command::PageUp => {
                self.top = self.top.saturating_sub(page);
                self.row = self.row.saturating_sub(page);
            }
            // Going down the window may end up with the note's last line alone
            // on its first row.
            Command::PageDown => {
                self.top = (self.top + page).min(last);
                self.row = (self.row + page).min(last);
            }
            Command::Start => (self.row, self.col) = (0, 0),
            Command::End => (self.row, self.col) = (last, self.lines[last].len()),
            // The window's first row, and the row before its last: the cursor
            // keeps its column.
            Command::WindowStart => self.row = self.top,
            Command::WindowEnd => self.row = (self.top + self.rows - 2).min(last),
            // The window goes a line toward the note's start. The cursor stays
            // on its line, but keeps off the window's last row.
            Command::ScrollUp => {
                if self.top > 0 {
                    self.top -= 1;
                    self.row = self.row.min(self.top + self.rows - 2);
                }
            }
            // The window goes a line toward the note's end, until its last row
            // is empty. The cursor stays on its line, or on the first row.
            Command::ScrollDown => {
                if self.top + self.rows <= self.lines.len() {
                    self.top += 1;
                    self.row = self.row.max(self.top);
                }
            }
            // The two places change: the cursor goes to the previous position,
            // and where it was is the previous position then.
            Command::Previous => {
                let to = self.previous;
                self.previous = (self.row, self.col);
                (self.row, self.col) = (to.0.min(last), to.1);
            }
            Command::NewLine => self.new_line(),
            Command::Tab => self.tab(),
            Command::DeleteBefore => self.delete_before(),
            Command::Delete => self.delete(),
            Command::DeleteWord => self.delete_word(),
            // The line goes, and the cursor to the start of the one that takes
            // its place. The note's last line is only emptied.
            Command::DeleteLine => {
                if self.row < last {
                    self.lines.remove(self.row);
                    self.line_out(self.row, false);
                } else {
                    self.lines[self.row].clear();
                }
                self.col = 0;
            }
            Command::DeleteRest => {
                if self.col < len {
                    self.delete_from(self.col, len);
                }
            } // The line is again as it was when the cursor came to it. The
              // cursor keeps its column.
        }
    }

    /// A line is out of the note at `row`: taken out, or joined to the line above
    /// it. A previous position on a later line moves up with its line; one on a
    /// joined line goes to the line above, in the column it had.
    fn line_out(&mut self, row: usize, joined: bool) {
        if self.previous.0 > row || (joined && self.previous.0 == row) {
            self.previous.0 -= 1;
        }
    }

    /// Move the window, as little as it takes, to where it shows the cursor. Down
    /// the cursor keeps off the window's last row, as in the outline; sideways it
    /// goes to the last column.
    fn follow(&mut self) {
        let last_row = self.rows - 2;
        if self.row < self.top {
            self.top = self.row;
        } else if self.row > self.top + last_row {
            self.top = self.row - last_row;
        }
        let last_col = self.cols - 1;
        if self.col < self.left {
            self.left = self.col;
        } else if self.col > self.left + last_col {
            self.left = self.col - last_col;
        }
    }

    // ---- moving by words ----

    /// The start of the word the cursor is in or after. With no word before the
    /// cursor on its line: the end of the line above.
    fn word_left(&mut self) {
        let line = &self.lines[self.row];
        let mut pos = self.col.min(line.len());
        while pos > 0 && !in_word(line[pos - 1]) {
            pos -= 1;
        }
        if pos == 0 {
            if self.row > 0 {
                self.row -= 1;
                self.col = self.lines[self.row].len();
            } else {
                self.col = 0;
            }
            return;
        }
        while pos > 0 && in_word(line[pos - 1]) {
            pos -= 1;
        }
        self.col = pos;
    }

    /// The start of the next word on the line, or the line's end after its last
    /// word. From the end of a line or beyond it: the first word of the lines
    /// below, or the end of the note if they have none.
    fn word_right(&mut self) {
        let line = &self.lines[self.row];
        if self.col < line.len() {
            let mut pos = self.col;
            while pos < line.len() && in_word(line[pos]) {
                pos += 1;
            }
            while pos < line.len() && !in_word(line[pos]) {
                pos += 1;
            }
            self.col = pos;
            return;
        }
        for row in self.row + 1..self.lines.len() {
            if let Some(pos) = self.lines[row].iter().position(|&b| in_word(b)) {
                (self.row, self.col) = (row, pos);
                return;
            }
        }
        self.row = self.lines.len() - 1;
        self.col = self.lines[self.row].len();
    }

    // ---- typing ----

    /// A typed character. Beyond the end of the line the gap is filled with
    /// spaces; a space typed at the end or beyond it is not kept, and only moves
    /// the cursor. A character typed beyond the margin wraps the line if it is
    /// longer than the margin.
    ///
    /// Not as SKPlus: there the space that is not kept wraps the line too, and
    /// the cursor then comes back to the end of the text, so that the next word
    /// joins the last one. After a word longer than the margin, a web address,
    /// that happens every time.
    fn put(&mut self, byte: u8) {
        let col = self.col;
        let line = &mut self.lines[self.row];
        if byte == b' ' && col >= line.len() {
            self.col += 1;
            return;
        }
        if col > line.len() {
            line.resize(col, b' ');
        }
        line.insert(col, byte);
        self.col += 1;
        if self.col > MARGIN && self.lines[self.row].len() > MARGIN {
            self.wrap();
        }
    }

    /// Fill the paragraph again from the cursor's line on: that line and the
    /// lines after it, up to one that is empty or all spaces, become one text,
    /// each joined to the one before with a space in place of the spaces it
    /// starts with. The text is then cut into lines at the margin: at the last
    /// space that leaves a line no longer than the margin, or, where a word is
    /// longer than that, at the first space after it. The space goes, with any
    /// that follow it; those before it stay at the end of the line. Each new
    /// line starts with as many spaces as the cursor's line does. The cursor
    /// stays with the character it was at, and the window goes back to the left
    /// edge.
    fn wrap(&mut self) {
        let first = self.row;
        let mut end = first + 1;
        while end < self.lines.len() && !is_blank(&self.lines[end]) {
            end += 1;
        }
        let mut text = self.lines[first].clone();
        let indent = text.iter().take_while(|&&b| b == b' ').count();
        // The cursor's place in the text; beyond the end of its line it comes
        // back to the end.
        let mut cursor = Some(self.col.min(text.len()));
        for line in &self.lines[first + 1..end] {
            text.push(b' ');
            text.extend(line.iter().skip_while(|&&b| b == b' '));
        }
        let mut out = Vec::new();
        while text.len() > MARGIN {
            let Some((at, after)) = cut_place(&text, indent) else {
                break;
            };
            let mut rest = vec![b' '; indent];
            rest.extend_from_slice(&text[after..]);
            if let Some(pos) = cursor {
                if pos > at {
                    cursor = Some(indent + pos.saturating_sub(after));
                } else {
                    (self.row, self.col) = (first + out.len(), pos);
                    cursor = None;
                }
            }
            text.truncate(at);
            out.push(text);
            text = rest;
        }
        if let Some(pos) = cursor {
            (self.row, self.col) = (first + out.len(), pos);
        }
        out.push(text);
        // A previous position after the paragraph moves with its line; one in it
        // keeps its line's number as far as the paragraph still has that line.
        let now = first + out.len();
        self.previous.0 = match self.previous.0 {
            row if row >= end => row + now - end,
            row if row >= first => row.min(now - 1),
            row => row,
        };
        self.lines.splice(first..end, out);
        self.left = 0;
    }

    /// `enter`: the line is cut in two at the cursor, and the lower part starts
    /// with as many spaces as the upper one does, the cursor after them. At the
    /// line's end the new line has no spaces yet.
    fn new_line(&mut self) {
        let line = &mut self.lines[self.row];
        let at = self.col.min(line.len());
        let indent = line[..at].iter().take_while(|&&b| b == b' ').count();
        // With nothing to take down, the new line is empty: the cursor stands
        // where the spaces would end, and they come with the first character.
        let mut lower = Vec::new();
        if at < line.len() {
            lower.resize(indent, b' ');
            lower.extend(line.drain(at..));
        }
        self.lines.insert(self.row + 1, lower);
        if self.previous.0 > self.row {
            self.previous.0 += 1;
        }
        (self.row, self.col) = (self.row + 1, indent);
        self.left = 0;
    }

    /// Text from the host's clipboard goes in at the cursor, whatever the typing
    /// mode. `pasted` are its lines: the first goes behind what is before the
    /// cursor on its line, and what was after the cursor follows the last. A
    /// line that pasted text made longer than the margin is cut into lines
    /// there, as `wrap` cuts a paragraph, but lines are never joined: the text
    /// keeps its own. The cursor ends behind the pasted text. If a line or the
    /// note comes out longer than it can be, nothing is pasted.
    pub(crate) fn paste(&mut self, pasted: &[Vec<u8>]) -> Step {
        self.edited = false;
        self.history.key();
        self.change(|note| note.put_lines(pasted))
    }

    /// Paste exact text from the internal clipboard, possibly over a selection.
    pub(crate) fn paste_text(
        &mut self,
        pasted: &[Vec<u8>],
        selected: Option<Range<(usize, usize)>>,
    ) -> Step {
        self.edited = false;
        self.history.key();
        let here = (self.row, self.col);
        let range = selected.unwrap_or(here..here);
        let (first, start) = range.start;
        let (last, end) = range.end;
        let tail = self.lines[last].len().saturating_sub(end);
        if pasted.iter().enumerate().any(|(i, part)| {
            let prefix = if i == 0 { start } else { 0 };
            let suffix = if i + 1 == pasted.len() { tail } else { 0 };
            prefix + part.len() + suffix > MAX_LINE_CHARS
        }) {
            return Step::LineFull;
        }
        self.change(|note| {
            let mut lines = pasted.to_vec();
            let mut head = note.lines[first][..start.min(note.lines[first].len())].to_vec();
            head.resize(start, b' ');
            head.extend_from_slice(&lines[0]);
            lines[0] = head;
            let back = lines.last_mut().expect("clipboard has at least one line");
            let cursor = (first + pasted.len() - 1, back.len());
            back.extend_from_slice(&note.lines[last][end.min(note.lines[last].len())..]);
            note.lines.splice(first..=last, lines);
            note.previous = match note.previous {
                (row, col) if row > last => (cursor.0 + (row - last), col),
                (row, col) if row == last && col >= end => (cursor.0, cursor.1 + (col - end)),
                before if before < range.start => before,
                _ => range.start,
            };
            (note.row, note.col) = cursor;
        })
    }

    /// A pasted URL that is longer than a line can be goes in all the same, cut
    /// into lines (`url::cut`) that are read as one URL again. They are lines of
    /// their own: what is before the cursor on its line stays there, and what is
    /// after it follows on a line of its own.
    pub(crate) fn paste_long_url(&mut self, url: &[u8]) -> Step {
        let line = &self.lines[self.row];
        self.col = self.col.min(line.len());
        let mut lines = Vec::new();
        if self.col > 0 {
            lines.push(Vec::new());
        }
        lines.extend(url::cut(url));
        if self.col < line.len() {
            lines.push(Vec::new());
        }
        self.paste(&lines)
    }

    /// The same at the note's end, on a line of its own: after a last line that
    /// has text the pasted text starts a new one. Also how many lines it came to.
    pub(crate) fn paste_at_end(&mut self, pasted: &[Vec<u8>]) -> (Step, usize) {
        let last = self.lines.len() - 1;
        (self.row, self.col) = (last, self.lines[last].len());
        let own_line = self.lines[last].is_empty();
        let mut lines = Vec::new();
        if !own_line {
            lines.push(Vec::new());
        }
        lines.extend_from_slice(pasted);
        let step = self.paste(&lines);
        (step, self.lines.len() - last - usize::from(!own_line))
    }

    fn put_lines(&mut self, pasted: &[Vec<u8>]) {
        let Some(last) = pasted.len().checked_sub(1) else {
            return;
        };
        let row = self.row;
        let line = &mut self.lines[row];
        if self.col > line.len() && pasted.iter().any(|p| !p.is_empty()) {
            line.resize(self.col, b' ');
        }
        let tail = line.split_off(self.col.min(line.len()));
        let head = std::mem::take(line);
        let mut out: Vec<Vec<u8>> = Vec::new();
        for (i, piece) in pasted.iter().enumerate() {
            let mut text = if i == 0 { head.clone() } else { Vec::new() };
            text.extend_from_slice(piece);
            // The cursor's place: behind the last piece.
            let mark = (i == last).then_some(text.len());
            if i == last {
                text.extend_from_slice(&tail);
            }
            // Only a line that got pasted text is cut at the margin.
            let (lines, place) = if piece.is_empty() {
                (vec![text], mark.map(|col| (0, col)))
            } else {
                cut_at_margin(text, mark)
            };
            if let Some((line, col)) = place {
                (self.row, self.col) = (row + out.len() + line, col);
            }
            out.extend(lines);
        }
        // A previous position on a later line moves down with its line.
        if self.previous.0 > row {
            self.previous.0 += out.len() - 1;
        }
        self.lines.splice(row..=row, out);
        self.left = 0;
    }

    /// `tab` goes by the nearest line above that is not empty: to the column
    /// where that line's next word starts, or to its end after its last word.
    /// With the cursor at that line's end or beyond it, it goes to the first
    /// character that is not a space, in the cursor's own line or, if that has
    /// none, in the lines below; to the first column if there is none. Typing
    /// inserts: where that is to the right, spaces are put in at the cursor up to
    /// there. On the note's first line `tab` does nothing.
    fn tab(&mut self) {
        if self.row == 0 {
            return;
        }
        let mut above = self.row - 1;
        while above > 0 && self.lines[above].is_empty() {
            above -= 1;
        }
        let above = &self.lines[above];
        let stop = if self.col < above.len() {
            let mut stop = self.col;
            while stop < above.len() && above[stop] != b' ' {
                stop += 1;
            }
            while stop < above.len() && above[stop] == b' ' {
                stop += 1;
            }
            stop
        } else {
            self.lines[self.row..]
                .iter()
                .find_map(|line| line.iter().position(|&b| b != b' '))
                .unwrap_or(0)
        };
        let line = &mut self.lines[self.row];
        if self.col < line.len() && stop > self.col {
            let spaces = vec![b' '; stop - self.col];
            line.splice(self.col..self.col, spaces);
        }
        self.col = stop;
    }

    // ---- deleting ----

    /// `bksp`. At the start of a line the line joins the one above; beyond the
    /// end of a line the cursor only steps back.
    fn delete_before(&mut self) {
        let len = self.lines[self.row].len();
        if self.col > len {
            self.col -= 1;
        } else if self.col > 0 {
            self.col -= 1;
            self.delete_from(self.col, self.col + 1);
        } else if self.row > 0 {
            let line = self.lines.remove(self.row);
            self.line_out(self.row, true);
            self.row -= 1;
            self.col = self.lines[self.row].len();
            self.lines[self.row].extend(line);
        }
    }

    /// `del`. At the end of a line or beyond it the next line joins this one at
    /// the cursor, the gap filled with spaces.
    fn delete(&mut self) {
        if self.col < self.lines[self.row].len() {
            self.delete_from(self.col, self.col + 1);
        } else {
            self.join_next();
        }
    }

    /// Take characters out of the cursor's line.
    fn delete_from(&mut self, from: usize, to: usize) {
        let line = &mut self.lines[self.row];
        let gone: Vec<u8> = line.drain(from..to).collect();
        if from == line.len() {
            end_after_delete(line, &gone);
        }
    }

    fn join_next(&mut self) {
        if self.row + 1 == self.lines.len() {
            return;
        }
        let next = self.lines.remove(self.row + 1);
        self.line_out(self.row + 1, true);
        let line = &mut self.lines[self.row];
        if !next.is_empty() {
            line.resize(self.col, b' ');
        }
        line.extend(next);
    }

    /// `c-t`. On a space: the spaces from the cursor on. On anything else: that
    /// character, the letters and digits right after it, and the spaces that
    /// follow (in a headline only one of them goes). At the end of a line or
    /// beyond it the next line joins this one.
    fn delete_word(&mut self) {
        let pos = self.col;
        let line = &self.lines[self.row];
        if pos >= line.len() {
            self.join_next();
            return;
        }
        let mut end = pos + 1;
        if line[pos] != b' ' {
            while end < line.len() && in_word(line[end]) {
                end += 1;
            }
        }
        while end < line.len() && line[end] == b' ' {
            end += 1;
        }
        self.delete_from(pos, end);
    }
}

/// The lines of a note as the file holds it, as `Note::open` takes them.
pub(crate) fn lines_of(text: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    while let Some(at) = find(&text[start..], LINE_END) {
        lines.push(&text[start..start + at]);
        start += at + LINE_END.len();
    }
    lines.push(&text[start..]);
    lines
}

/// Where `what` starts in `text`, if it is there.
fn find(text: &[u8], what: &[u8]) -> Option<usize> {
    text.windows(what.len()).position(|w| w == what)
}

/// Where a text longer than the margin is cut, if anywhere: at the last space
/// that leaves a line no longer than the margin, or, where a word is longer than
/// that, at the first space after it; and where the next line's text starts,
/// behind that space and any that follow it. Only a space after the line's
/// first word parts it: what is cut off is then shorter than the text was,
/// however far the line is indented, and the cutting comes to an end.
fn cut_place(text: &[u8], indent: usize) -> Option<(usize, usize)> {
    let parts = |i: &usize| *i > indent && text[*i] == b' ';
    let within = (0..=MARGIN).rev().find(parts);
    let at = within.or_else(|| (MARGIN + 1..text.len()).find(parts))?;
    let after = text[at..]
        .iter()
        .position(|&b| b != b' ')
        .map_or(text.len(), |n| at + n);
    Some((at, after))
}

/// A line cut into lines at the margin, each starting with as many spaces as the
/// line does. Spaces that would be all of a last line are left out. `mark`, a
/// place in the line, comes back as the line and the column it is in then.
fn cut_at_margin(mut text: Vec<u8>, mark: Option<usize>) -> (Vec<Vec<u8>>, Option<(usize, usize)>) {
    let indent = text.iter().take_while(|&&b| b == b' ').count();
    let mut out = Vec::new();
    let mut mark = mark;
    let mut place = None;
    while text.len() > MARGIN {
        let Some((at, after)) = cut_place(&text, indent) else {
            break;
        };
        if after == text.len() {
            text.truncate(at);
            while text.last() == Some(&b' ') {
                text.pop();
            }
            break;
        }
        let mut rest = vec![b' '; indent];
        rest.extend_from_slice(&text[after..]);
        if let Some(pos) = mark {
            if pos > at {
                mark = Some(indent + pos.saturating_sub(after));
            } else {
                place = Some((out.len(), pos));
                mark = None;
            }
        }
        text.truncate(at);
        out.push(text);
        text = rest;
    }
    if let Some(pos) = mark {
        place = Some((out.len(), pos.min(text.len())));
    }
    out.push(text);
    (out, place)
}

/// A letter or a digit: what the commands that go by words take for part of one.
fn in_word(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// A line without text ends a paragraph.
fn is_blank(line: &[u8]) -> bool {
    line.iter().all(|&b| b == b' ')
}

/// A line has lost its last characters, `gone`. If there was anything but spaces
/// among them, the spaces the line now ends in go as well; if only spaces were
/// deleted, those before them stay.
fn end_after_delete(line: &mut Vec<u8>, gone: &[u8]) {
    if gone.iter().any(|&b| b != b' ') {
        while line.last() == Some(&b' ') {
            line.pop();
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::single_range_in_vec_init,
    reason = "each expected element is a column range"
)]
mod tests {
    use super::*;

    fn note(text: &[u8]) -> Note {
        let text = Some(text).filter(|t| !t.is_empty());
        Note::open(text, SKPLUS_NOTE_ROWS, SKPLUS_NOTE_COLS)
    }

    /// Give the note keys by name, and `text:...` to type; what each led to.
    fn keys(note: &mut Note, keys: &str) -> Vec<Step> {
        let mut steps = Vec::new();
        let mut first = None;
        for token in keys.split_whitespace() {
            let typed: Vec<Key> = match token.strip_prefix("text:") {
                Some(text) => text
                    .chars()
                    .map(|c| Key::new(Base::Char(c), false, false, false))
                    .collect(),
                None => vec![Key::parse(token).unwrap_or_else(|| panic!("{token}: not a key"))],
            };
            for key in typed {
                let step = note.key(first.take(), key, false);
                if step == Step::Prefix {
                    first = Some(key);
                }
                steps.push(step);
            }
        }
        steps
    }

    fn text(note: &Note) -> String {
        String::from_utf8(note.bytes().unwrap_or_default()).unwrap()
    }

    /// Lines part at CR LF and nowhere else, and come back as they were.
    #[test]
    fn a_note_is_its_lines() {
        for given in [
            "one",
            "a\r\n\r\nb\r\n",
            "\r\n",
            "lone \r and \n stay\r\nend",
            "  \r\n  ",
        ] {
            let note = note(given.as_bytes());
            assert_eq!(text(&note), given);
            assert!(!note.changed());
        }
        assert_eq!(note(b"a\r\n\r\nb\r\n").lines.len(), 4);
        assert_eq!(note(b"lone \r and \n stay").lines.len(), 1);
        // Without text it is no note.
        assert_eq!(note(b"").bytes(), None);
        let mut gone = note(b"word");
        keys(&mut gone, "c-y");
        assert_eq!(gone.bytes(), None);
        assert!(gone.changed());
    }

    /// A line indented beyond the margin has no place to be cut before its first
    /// word, and is cut after its words only. (Cutting it inside the indentation
    /// never came to an end: each piece cut off was as long as the line had
    /// been, and the note grew until the machine had no memory left.)
    #[test]
    fn a_line_indented_beyond_the_margin_wraps_and_stops() {
        // What ran away: a character typed far right on an empty line.
        let mut far = note(b"");
        for _ in 0..70 {
            keys(&mut far, "right");
        }
        keys(&mut far, "text:a");
        assert_eq!(far.lines, [[&[b' '; 70][..], b"a"].concat()]);
        // The next word is cut off, and is indented as far.
        keys(&mut far, "space text:b");
        let indented = |word: &[u8]| [&[b' '; 70][..], word].concat();
        assert_eq!(far.lines, [indented(b"a"), indented(b"b")]);
        assert_eq!(far.line_and_col(), (2, 72));

        // With words to cut after, each goes on a line of its own, indented alike.
        let mut words = note(&[&[b' '; 70][..], b"one two three"].concat());
        keys(&mut words, "end text:x");
        let lines: Vec<String> = text(&words).split("\r\n").map(String::from).collect();
        let indented = |word: &str| format!("{}{word}", " ".repeat(70));
        assert_eq!(
            lines,
            [indented("one"), indented("two"), indented("threex")]
        );
        assert_eq!(words.line_and_col(), (3, 77));

        // The same at the margin itself, and for a line of nothing but spaces.
        let mut at_margin = note(&[&[b' '; MARGIN][..], b"ab cd"].concat());
        keys(&mut at_margin, "end text:x");
        assert_eq!(at_margin.lines.len(), 2);
        assert_eq!(at_margin.lines[1], [&[b' '; MARGIN][..], b"cdx"].concat());
        let mut spaces = note(&[b' '; 100]);
        keys(&mut spaces, "end text:a space text:b home text:c");
        let far = |word: &[u8]| [&[b' '; 100][..], word].concat();
        assert_eq!(spaces.lines, [far(b"a"), [&b"c"[..], &far(b"b")].concat()]);
    }

    /// A space at the end of a line changes nothing, and so wraps nothing: the
    /// word after a word longer than the margin starts a line of its own.
    /// (SKPlus loses the space, and makes one word of the two.)
    #[test]
    fn a_space_after_a_long_word_parts_it_from_the_next() {
        let address = "x".repeat(70);
        let mut typed = note(b"");
        keys(&mut typed, &format!("text:{address} space"));
        assert_eq!(text(&typed), address);
        assert_eq!(typed.line_and_col(), (1, 72));
        keys(&mut typed, "text:after");
        assert_eq!(text(&typed), format!("{address}\r\nafter"));
        assert_eq!(typed.line_and_col(), (2, 6));

        // A line from a file that is longer than the margin is cut by the word
        // typed after it, not by the space before that word.
        let words = ["word"; 14].join(" ");
        let mut long = note(words.as_bytes());
        keys(&mut long, "end space");
        assert_eq!(text(&long), words);
        assert!(!long.changed());
        assert_eq!(long.line_and_col(), (1, 71));
        keys(&mut long, "text:X");
        assert_eq!(text(&long), format!("{}\r\nword X", ["word"; 13].join(" ")));
        assert_eq!(long.line_and_col(), (2, 7));

        // In the middle of a paragraph the word goes before the next line's.
        let mut para = note(format!("{address}\r\nnext line").as_bytes());
        keys(&mut para, "end space text:mid");
        assert_eq!(text(&para), format!("{address}\r\nmid next line"));
    }

    /// A line takes 248 characters, as in SKPlus's Notepad, and a note 65535
    /// bytes, as the file does; a key that would go beyond is refused and changes
    /// nothing.
    #[test]
    fn what_a_note_holds() {
        let mut line = note(b"");
        let typed = keys(
            &mut line,
            &format!("text:{}", "x".repeat(MAX_LINE_CHARS + 1)),
        );
        assert!(typed[..MAX_LINE_CHARS].iter().all(|s| *s == Step::Done));
        assert_eq!(typed[MAX_LINE_CHARS], Step::LineFull);
        assert_eq!(text(&line).len(), MAX_LINE_CHARS);
        assert_eq!(line.line_and_col(), (1, MAX_LINE_CHARS + 1));
        // A space typed at the cursor's farthest place leaves it there.
        let mut wide = note(b"");
        keys(&mut wide, &"right ".repeat(MAX_LINE_CHARS + 2));
        assert_eq!(wide.line_and_col(), (1, MAX_LINE_CHARS + 1));
        assert_eq!(keys(&mut wide, "space"), [Step::Done]);
        assert_eq!(wide.line_and_col(), (1, MAX_LINE_CHARS + 1));
        assert_eq!(keys(&mut wide, "text:x"), [Step::LineFull]);
        assert_eq!(wide.bytes(), None);
        // Two lines too long together do not join.
        let mut two = note(&[&[b'x'; 200][..], b"\r\n", &[b'y'; 49]].concat());
        assert_eq!(keys(&mut two, "end del"), [Step::Done, Step::LineFull]);
        assert_eq!(two.lines.len(), 2);
        assert_eq!(
            keys(&mut two, "c-y end del"),
            [Step::Done, Step::Done, Step::Done]
        );
        assert_eq!(two.lines.len(), 1);

        // A line of 61 characters and 1023 of 62 are 65533 bytes with the CR LF
        // between them.
        let mut full = vec![b'z'; 61];
        for _ in 0..1023 {
            full.extend_from_slice(b"\r\n");
            full.extend_from_slice(&[b'z'; 62]);
        }
        let mut big = note(&full);
        assert_eq!(keys(&mut big, "text:ab"), [Step::Done, Step::Done]);
        assert_eq!(
            keys(&mut big, "text:c enter"),
            [Step::NoteFull, Step::NoteFull]
        );
        assert_eq!(text(&big).len(), MAX_NOTE_BYTES);
        assert_eq!(big.line_and_col(), (1, 3));
        // Two characters fewer, and the two bytes of a new line fit.
        assert_eq!(
            keys(&mut big, "bksp bksp enter"),
            [Step::Done, Step::Done, Step::Done]
        );
        assert_eq!(text(&big).len(), MAX_NOTE_BYTES);
    }

    fn pasted(text: &str) -> Vec<Vec<u8>> {
        text.split('\n')
            .map(|line| line.as_bytes().to_vec())
            .collect()
    }

    /// A paste goes in at the cursor: its first line behind what is before the
    /// cursor, what was after the cursor behind its last.
    #[test]
    fn a_paste_goes_in_at_the_cursor() {
        let mut lines = note(b"alpha omega\r\nlast");
        keys(&mut lines, &"right ".repeat(6));
        assert_eq!(lines.paste(&pasted("beta ")), Step::Done);
        assert_eq!(text(&lines), "alpha beta omega\r\nlast");
        assert_eq!(lines.line_and_col(), (1, 12));
        assert!(lines.changed() && lines.edited());
        assert_eq!(lines.paste(&pasted("one\ntwo\n  three ")), Step::Done);
        assert_eq!(
            text(&lines),
            "alpha beta one\r\ntwo\r\n  three omega\r\nlast"
        );
        assert_eq!(lines.line_and_col(), (3, 9));
        // A text that ends in a line break leaves what follows on its own line.
        keys(&mut lines, "c-pgup");
        assert_eq!(lines.paste(&pasted("top\n")), Step::Done);
        assert!(text(&lines).starts_with("top\r\nalpha beta one\r\n"));
        assert_eq!(lines.line_and_col(), (2, 1));
        assert_eq!(lines.paste(&pasted("X")), Step::Done);
        assert!(text(&lines).starts_with("top\r\nXalpha beta one\r\n"));
        // Beyond a line's end the gap is filled with spaces.
        let mut gap = note(b"a");
        keys(&mut gap, "right right right");
        assert_eq!(gap.paste(&pasted("z")), Step::Done);
        assert_eq!(text(&gap), "a  z");
        // Short lines stay as they are: a paste is not filled like a paragraph.
        let mut short = note(b"");
        assert_eq!(short.paste(&pasted("one\ntwo\n\nthree")), Step::Done);
        assert_eq!(text(&short), "one\r\ntwo\r\n\r\nthree");
        // Nothing pasted, nothing changed.
        assert_eq!(short.paste(&pasted("")), Step::Done);
        assert!(!short.edited());
        // A previous position on a later line moves down with its line.
        let mut three = note(b"a\r\nb\r\nc");
        keys(&mut three, "c-pgdn c-q p");
        assert_eq!(three.paste(&pasted("x\ny\n")), Step::Done);
        keys(&mut three, "c-q p");
        assert_eq!(three.line_and_col(), (5, 2));
    }

    /// A line that pasted text made longer than the margin is cut at its spaces;
    /// a word is never cut.
    #[test]
    fn a_pasted_line_is_cut_at_the_margin() {
        let long =
            "aaaaaaaaa bbbbbbbbb ccccccccc ddddddddd eeeeeeeee fffffffff ggggggggg hhhhhhhhh";
        let mut cut = note(b"");
        assert_eq!(cut.paste(&pasted(long)), Step::Done);
        assert_eq!(
            text(&cut),
            "aaaaaaaaa bbbbbbbbb ccccccccc ddddddddd eeeeeeeee fffffffff\r\nggggggggg hhhhhhhhh"
        );
        assert_eq!(cut.line_and_col(), (2, 20));
        // The lines it is cut into start with the spaces the line starts with.
        let mut indented = note(b"");
        indented.paste(&pasted(&format!("    {long}")));
        assert_eq!(
            text(&indented),
            "    aaaaaaaaa bbbbbbbbb ccccccccc ddddddddd eeeeeeeee fffffffff\r\n    ggggggggg hhhhhhhhh"
        );
        // A word longer than the margin stays whole, a web address for one.
        let url = format!("https://example.com/{}", "x".repeat(80));
        let mut web = note(b"");
        assert_eq!(
            web.paste(&pasted(&format!("see {url} for more"))),
            Step::Done
        );
        assert_eq!(text(&web), format!("see\r\n{url}\r\nfor more"));
        // Spaces at the end of a long line make no line of their own.
        let mut spaces = note(b"");
        spaces.paste(&pasted(&format!(
            "{}{}",
            "word ".repeat(13),
            " ".repeat(10)
        )));
        assert_eq!(text(&spaces), "word ".repeat(13).trim_end());
        // Text before the cursor counts: the line is cut as a whole.
        let mut after = note(&[b'y'; 60]);
        keys(&mut after, "end");
        assert_eq!(after.paste(&pasted(" one two")), Step::Done);
        assert_eq!(text(&after), format!("{} one\r\ntwo", "y".repeat(60)));
        assert_eq!(after.line_and_col(), (2, 4));
        // A line that got no pasted text is left as it is, however long.
        let wide = "xx ".repeat(30);
        let mut kept = note(wide.trim_end().as_bytes());
        keys(&mut kept, "end");
        assert_eq!(kept.paste(&pasted("\nnext")), Step::Done);
        assert_eq!(text(&kept), format!("{}\r\nnext", wide.trim_end()));
    }

    /// The URLs of a note, the one under the cursor, and where the window shows
    /// them.
    #[test]
    fn a_note_s_urls() {
        let mut lines =
            note(b"see https://a.example/x.\r\nplain\r\nhttp://b.example and https://c.example");
        let found: Vec<String> = lines.urls().into_iter().map(|url| url.text).collect();
        assert_eq!(
            found,
            [
                "https://a.example/x",
                "http://b.example",
                "https://c.example"
            ]
        );
        // The cursor is on one from its first character to its last.
        assert_eq!(lines.url_at_cursor(), None);
        keys(&mut lines, "right right right right");
        assert_eq!(
            lines.url_at_cursor().as_deref(),
            Some("https://a.example/x")
        );
        keys(&mut lines, "end left");
        assert_eq!(lines.url_at_cursor(), None); // on the period behind it
        keys(&mut lines, "left");
        assert_eq!(
            lines.url_at_cursor().as_deref(),
            Some("https://a.example/x")
        );
        keys(&mut lines, "down down");
        assert_eq!(lines.url_at_cursor().as_deref(), Some("https://c.example"));
        // The window is 48 columns wide: of the last URL it shows the start.
        assert_eq!(
            lines.window_links(),
            [vec![4..23], vec![], vec![0..16, 21..38]]
        );
        // Moved sideways and down, the columns are the window's.
        let mut wide =
            note(b"x\r\n0123456789 https://a.example/0123456789012345678901234567890123456789 end");
        keys(&mut wide, "down end");
        let left = wide.cursor_col();
        assert!(left < 48 && wide.line_and_col().1 - 1 > left);
        let shift = wide.line_and_col().1 - 1 - left;
        assert_eq!(
            wide.window_links(),
            [vec![], vec![11usize.saturating_sub(shift)..69 - shift]]
        );
    }

    /// A pasted URL longer than a line goes on lines of its own, cut so that it
    /// is read as one, and one `a-bksp` takes it back.
    #[test]
    fn a_long_url_is_cut_into_lines() {
        let long = format!("https://a.example/{}", "x".repeat(500));
        let mut lines = note(b"");
        assert_eq!(lines.paste_long_url(long.as_bytes()), Step::Done);
        let sizes = |note: &Note| note.lines().iter().map(Vec::len).collect::<Vec<_>>();
        assert_eq!(sizes(&lines), [248, 248, long.len() - 496]);
        assert_eq!(lines.urls().len(), 1);
        assert_eq!(lines.urls()[0].text, long);
        assert_eq!(lines.line_and_col(), (3, long.len() - 496 + 1));
        assert_eq!(keys(&mut lines, "a-bksp"), [Step::Done]);
        assert_eq!(text(&lines), "");

        // In the middle of a line: what is before the cursor stays, what is
        // after it follows on a line of its own.
        let mut lines = note(b"before after");
        keys(&mut lines, "c-f");
        assert_eq!(lines.paste_long_url(long.as_bytes()), Step::Done);
        assert_eq!(sizes(&lines), [7, 248, 248, long.len() - 496, 5]);
        assert_eq!(lines.lines()[0], b"before ");
        assert_eq!(lines.lines()[4], b"after");
        assert_eq!(lines.urls()[0].text, long);
        // At a line's start it goes before the line, at its end after it.
        let mut lines = note(b"text");
        assert_eq!(lines.paste_long_url(long.as_bytes()), Step::Done);
        assert_eq!(sizes(&lines), [248, 248, long.len() - 496, 4]);
        let mut lines = note(b"text");
        keys(&mut lines, "end");
        assert_eq!(lines.paste_long_url(long.as_bytes()), Step::Done);
        assert_eq!(sizes(&lines), [4, 248, 248, long.len() - 496]);
    }

    /// A paste from the outline goes to the note's end, on a line of its own.
    #[test]
    fn a_paste_at_the_note_s_end() {
        let mut lines = note(b"");
        assert_eq!(lines.paste_at_end(&pasted("one\ntwo")), (Step::Done, 2));
        assert_eq!(text(&lines), "one\r\ntwo");
        assert_eq!(lines.paste_at_end(&pasted("three")), (Step::Done, 1));
        assert_eq!(text(&lines), "one\r\ntwo\r\nthree");
        // After a last line that is empty it starts there.
        let mut open = note(b"one\r\n");
        assert_eq!(open.paste_at_end(&pasted("two\nthree")), (Step::Done, 2));
        assert_eq!(text(&open), "one\r\ntwo\r\nthree");
        // The lines are counted as they are after the cutting.
        let words = "word ".repeat(30);
        let mut cut = note(b"start");
        assert_eq!(cut.paste_at_end(&pasted(words.trim_end())), (Step::Done, 3));
        assert_eq!(text(&cut).lines().count(), 4);
        // A word too long for a line, or more than the note holds: nothing.
        let mut full = vec![b'z'; 61];
        for _ in 0..1023 {
            full.extend_from_slice(b"\r\n");
            full.extend_from_slice(&[b'z'; 62]);
        }
        let mut big = note(&full);
        assert_eq!(big.paste_at_end(&pasted("ab")).0, Step::NoteFull);
        assert_eq!(
            big.paste_at_end(&pasted(&"w".repeat(249))).0,
            Step::LineFull
        );
        assert_eq!(text(&big).len(), full.len());
        assert!(!big.changed());
        // Beyond what SKPlus's Notepad holds, it says so.
        let mut near = note(&[&[b'z'; 62][..]; 128].join(&b"\r\n"[..]));
        assert_eq!(near.paste_at_end(&pasted("abc")), (Step::BeyondSkplus, 1));
    }

    /// A note takes more than SKPlus's Notepad holds, and the key that takes it
    /// beyond that says so, each time.
    #[test]
    fn a_note_longer_than_skplus_holds() {
        // 128 lines of 62 characters are 8190 bytes with the CR LF between them.
        let mut big = note(&[&[b'z'; 62][..]; 128].join(&b"\r\n"[..]));
        assert_eq!(
            keys(&mut big, "text:abcd"),
            [Step::Done, Step::Done, Step::BeyondSkplus, Step::Done]
        );
        assert_eq!(text(&big).len(), SKPLUS_NOTE_BYTES + 2);
        // Back to less than SKPlus holds, and beyond it again.
        assert_eq!(
            keys(&mut big, "bksp bksp bksp"),
            [Step::Done, Step::Done, Step::Done]
        );
        assert_eq!(text(&big).len(), SKPLUS_NOTE_BYTES - 1);
        assert_eq!(keys(&mut big, "enter"), [Step::BeyondSkplus]);
        // A key that only moves the cursor in a longer note says nothing.
        assert_eq!(
            keys(&mut big, "down up end"),
            [Step::Done, Step::Done, Step::Done]
        );
        // Taking the line break back and putting it back counts the same.
        assert_eq!(
            keys(&mut big, "a-bksp as-bksp"),
            [Step::Done, Step::BeyondSkplus]
        );
        // Nor does a key in a note that was longer when its window opened.
        let mut longer = note(&[&b"line\r\n"[..]; 2000].concat());
        assert_eq!(keys(&mut longer, "text:x del"), [Step::Done, Step::Done]);
        assert!(text(&longer).starts_with("xine\r\nline"));
    }

    /// otled's own undo: `a-bksp` takes back the latest change to the note and
    /// then the one before it, `as-bksp` puts them back. A stretch of typing is
    /// one change, and so is a paste.
    #[test]
    fn a_change_is_taken_back_and_put_back() {
        let mut n = note(b"one\r\ntwo\r\nthree");
        assert_eq!(
            keys(&mut n, "a-bksp as-bksp"),
            [Step::NothingToUndo, Step::NothingToRedo]
        );
        assert!(!n.changed());
        // Typing with a space in it, a deleted line, and two lines joined.
        keys(&mut n, "end text:abc space text:def down c-y up end del");
        assert_eq!(text(&n), "oneabc defthree");
        assert_eq!(keys(&mut n, "a-bksp"), [Step::Done]);
        assert_eq!(text(&n), "oneabc def\r\nthree");
        assert_eq!(n.line_and_col(), (1, 11));
        assert!(n.edited());
        keys(&mut n, "a-bksp");
        assert_eq!(text(&n), "oneabc def\r\ntwo\r\nthree");
        assert_eq!(n.line_and_col(), (2, 11));
        // All that was typed goes at once, and the cursor is where the typing began.
        keys(&mut n, "a-bksp");
        assert_eq!(text(&n), "one\r\ntwo\r\nthree");
        assert_eq!(n.line_and_col(), (1, 4));
        assert_eq!(keys(&mut n, "a-bksp"), [Step::NothingToUndo]);
        assert!(!n.edited());
        // Put back one by one, the cursor where each change left it.
        keys(&mut n, "as-bksp");
        assert_eq!(text(&n), "oneabc def\r\ntwo\r\nthree");
        assert_eq!(n.line_and_col(), (1, 11));
        keys(&mut n, "as-bksp as-bksp");
        assert_eq!(text(&n), "oneabc defthree");
        assert_eq!(keys(&mut n, "as-bksp"), [Step::NothingToRedo]);

        // A new change, and there is nothing to put back any more.
        keys(&mut n, "a-bksp a-bksp home text:x");
        assert_eq!(text(&n), "oneabc def\r\nxtwo\r\nthree");
        assert_eq!(keys(&mut n, "as-bksp"), [Step::NothingToRedo]);

        // Another key between two characters parts the typing in two.
        let mut n = note(b"one");
        keys(&mut n, "text:ab left text:c");
        assert_eq!(text(&n), "acbone");
        keys(&mut n, "a-bksp");
        assert_eq!(text(&n), "abone");
        keys(&mut n, "a-bksp");
        assert_eq!(text(&n), "one");
        // So does a key that does nothing, and a space that only moves the
        // cursor does not.
        let mut n = note(b"");
        keys(&mut n, "text:ab f9 text:c space space text:d");
        assert_eq!(text(&n), "abc  d");
        keys(&mut n, "a-bksp");
        assert_eq!(text(&n), "ab");

        // A paste is one change, however many lines it has; typing right after
        // it is another.
        let mut n = note(b"one\r\ntwo");
        keys(&mut n, "right");
        n.paste(&pasted("a\nb\nc"));
        keys(&mut n, "text:xy");
        assert_eq!(text(&n), "oa\r\nb\r\ncxyne\r\ntwo");
        keys(&mut n, "a-bksp");
        assert_eq!(text(&n), "oa\r\nb\r\ncne\r\ntwo");
        keys(&mut n, "a-bksp");
        assert_eq!(text(&n), "one\r\ntwo");
        assert_eq!(n.line_and_col(), (1, 2));
        keys(&mut n, "as-bksp");
        assert_eq!(text(&n), "oa\r\nb\r\ncne\r\ntwo");
        assert_eq!(n.line_and_col(), (3, 2));

        // Typing that wrapped its line is still one change. The cursor goes
        // where the first character went in: behind the space before it, which
        // only moved the cursor.
        let mut n = note(&[b'w'; 60]);
        keys(&mut n, "end space text:abcdefgh space text:ij");
        assert_eq!(n.lines().len(), 2);
        keys(&mut n, "a-bksp");
        assert_eq!(n.lines(), [vec![b'w'; 60]]);
        assert_eq!(n.line_and_col(), (1, 62));

        // A note that was emptied comes back, and its changes can be handed on.
        let mut n = note(b"one");
        keys(&mut n, "c-y");
        assert_eq!(n.bytes(), None);
        let history = n.take_history();
        let mut again = note(b"");
        again.set_history(history);
        keys(&mut again, "a-bksp");
        assert_eq!(text(&again), "one");
        // Changes made to another text are not taken back: nothing happens.
        let history = again.take_history();
        let mut other = note(b"two\r\nlines");
        other.set_history(history);
        assert_eq!(
            keys(&mut other, "as-bksp a-bksp"),
            [Step::NothingToRedo, Step::NothingToUndo]
        );
        assert_eq!(text(&other), "two\r\nlines");
    }

    /// No run of random keys leaves a note that is not sound, or one that grew
    /// beyond what the keys can have typed. All of it can be taken back, to the
    /// note as it was given, and put back again.
    #[test]
    fn no_keys_break_a_note() {
        const KEYS: [&str; 48] = [
            "a-bksp",
            "a-bksp",
            "as-bksp",
            "c-q",
            "l",
            "c-home",
            "c-end",
            "c-w",
            "c-z",
            "c-z",
            "c-q",
            "p",
            "p",
            "e",
            "c-x",
            "up",
            "down",
            "left",
            "right",
            "right",
            "home",
            "end",
            "pgup",
            "pgdn",
            "c-pgup",
            "c-pgdn",
            "enter",
            "tab",
            "c-y",
            "bksp",
            "bksp",
            "del",
            "c-t",
            "c-q",
            "y",
            "d",
            "s",
            "c-a",
            "c-f",
            "a",
            "b",
            "space",
            "space",
            "x",
            ",",
            "text:word",
            "c",
            "r",
        ];
        let mut seed: u32 = 1988;
        for round in 0..200 {
            let given: &[u8] = match round % 4 {
                0 => b"",
                1 => {
                    b"alpha beta gamma\r\n  indented line here\r\n\r\nfourth line, with more\r\nend"
                }
                2 => &[b' '; 90],
                _ => {
                    b"one two three four five six seven eight nine ten eleven twelve thirteen\r\nx"
                }
            };
            let mut note = note(given);
            if round % 2 == 1 {
                note.set_size(3, 9);
            }
            let mut typed = Vec::new();
            // What the note may have grown to: each key adds a few characters at
            // most (a tab the most), a paste its text and, where its lines are
            // cut at the margin, the spaces each of them starts with.
            let mut room = given.len();
            for _ in 0..300 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let key = KEYS[(seed >> 16) as usize % KEYS.len()];
                typed.push(key);
                keys(&mut note, key);
                // Now and then a paste, of one line or of several.
                if (seed >> 10).is_multiple_of(23) {
                    const PASTES: [&str; 3] = [
                        "pasted",
                        "a line\nand another\n\n  and a third",
                        "one two three four five six seven eight nine ten eleven twelve thirteen",
                    ];
                    typed.push("(a paste)");
                    note.paste(&pasted(PASTES[(seed >> 20) as usize % PASTES.len()]));
                    room += 14 * (MAX_LINE_CHARS + 2);
                }
                room += 100;
                let said = typed.join(" ");
                assert!(
                    note.previous.0 < note.lines.len(),
                    "the previous position is below the note after {said}"
                );
                assert!(
                    note.row < note.lines.len(),
                    "the cursor is below the note after {said}"
                );
                assert!(
                    note.col <= MAX_LINE_CHARS,
                    "the cursor is too far right after {said}"
                );
                assert!(
                    note.cursor_row() < note.rows,
                    "below the window after {said}"
                );
                assert!(
                    note.cursor_col() < note.cols,
                    "beside the window after {said}"
                );
                assert!(note.top <= note.row && note.left <= note.col, "{said}");
                let longest = note.lines.iter().map(Vec::len).max().unwrap();
                assert!(longest <= MAX_LINE_CHARS, "a line too long after {said}");
                assert!(note.size() <= room, "it grew too fast after {said}");
            }
            let said = typed.join(" ");
            while keys(&mut note, "as-bksp") != [Step::NothingToRedo] {}
            let end = note.lines.clone();
            while keys(&mut note, "a-bksp") != [Step::NothingToUndo] {}
            assert_eq!(
                note.lines.join(LINE_END),
                given,
                "not all was taken back after {said}"
            );
            while keys(&mut note, "as-bksp") != [Step::NothingToRedo] {}
            assert_eq!(note.lines, end, "not all was put back after {said}");
        }
    }
}
