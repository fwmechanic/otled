//! The outline as the editor holds it, and SKPlus's commands on it.
//!
//! Nothing here knows about a terminal: keys come in by name ([`Key`]) and what to
//! draw goes out as rows of characters. What each command does was taken from
//! recordings of the real program, kept under `testdata/cases/` and described in
//! `about_skplus/outliner_behavior.md`; the tests at the end replay every one of
//! them and must arrive at the same file and the same screen.

use crate::command::{Command, DatePolicy, Form, Input, Keymap, View};
use crate::format::{
    depths, parse_otl, OtlWriter, Record, CP437_HIGH, MAX_FIELD_BYTES, OPEN_BIT, TEXT_END,
    WORD_OPEN,
};
use crate::history::{Edit, History, Kept, Put};
use crate::key::{Base, Key, KeyGroup};
use crate::lost::Lost;
use crate::note::{self, Note, Step, SKPLUS_NOTE_COLS, SKPLUS_NOTE_ROWS};
use crate::search;
use crate::tag::{self, Clock, Filter};
use crate::url::{self, urls_in_note};
use crate::wiki;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::sync::Arc;

mod argument;
mod links;
mod paste;
use crate::search::{Direction, RegexTerm};
use argument::Argument;

/// Where a headline went that was brought back (`Editor::bring_back`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Back {
    /// After the headline with this text, which was before it under the same
    /// headline.
    After(Vec<u8>),
    /// As the first under the headline with this text, which it was under.
    Under(Vec<u8>),
    /// At the outline's start, where it was.
    AtStart,
    /// After the cursor's headline: the outline no longer has its place.
    AfterCursor,
}

/// One headline. Its characters are bytes of code page 437, as in the file.
#[derive(Debug, Clone)]
pub struct Headline {
    /// Unique in one editor. Copies get a new number, moves and undo keep
    /// it. Neither file comparisons nor the saved bytes include it.
    id: usize,
    pub text: Vec<u8>,
    pub note: Option<Vec<u8>>,
    /// 0 for the top level.
    pub level: usize,
    /// Open: the headlines under it show.
    pub open: bool,
    /// The open word as read. Only bit 0 is this window's; the rest is written back.
    open_word: u16,
    /// The byte that ended the text in the file (FF in all that SKPlus writes).
    term: u8,
    pub no_indent: bool,
    pub marked: bool,
    /// The changes made to the note while otled runs, for its undo: they stay
    /// here while the note's window is closed.
    note_history: History<u8>,
}

impl PartialEq for Headline {
    fn eq(&self, other: &Self) -> bool {
        self.is(other)
            && self.open == other.open
            && self.open_word == other.open_word
            && self.marked == other.marked
    }
}

/// For the outline's undo a headline is its text, its note and its level.
/// Opening, closing and marking it does not make it another.
impl Kept for Headline {
    fn same_item(&self, other: &Self) -> bool {
        self.id == other.id
    }

    fn is(&self, left: &Headline) -> bool {
        self.text == left.text
            && self.note == left.note
            && self.level == left.level
            && self.no_indent == left.no_indent
            && self.term == left.term
    }

    fn restore_span(lines: &mut Vec<Self>, at: usize, there: &[Self], back: &[Self], edit: Edit) {
        let range = at..at + there.len();
        // Undo restores edited headlines as they were, but a note whose
        // bytes stayed the same can have gained its own undo or redo.
        let restore = |live: &mut Self, was: &Self, saved: &Self| {
            // Search can open an ancestor without editing it. Block
            // operations can deliberately move the marks themselves.
            let changed = if edit == Edit::InPlace {
                !was.is(saved)
            } else {
                was != saved
            };
            if changed {
                let history =
                    (live.note == saved.note).then(|| std::mem::take(&mut live.note_history));
                live.clone_from(saved);
                if let Some(history) = history {
                    live.note_history = history;
                }
            }
        };
        if there.len() == back.len() && there.iter().zip(back).all(|(a, b)| a.same_item(b)) {
            // Typing and Replace All need no index, even across many rows.
            for ((live, was), saved) in lines[range].iter_mut().zip(there).zip(back) {
                restore(live, was, saved);
            }
        } else if there.is_empty() || back.is_empty() {
            lines.splice(range, back.iter().cloned());
        } else {
            // Block edits can leave gaps and move equal-looking headlines.
            // Match the surviving rows by identity in either direction.
            let mut live: HashMap<_, _> = lines
                .drain(range)
                .zip(there)
                .map(|(line, was)| (line.id, (line, was)))
                .collect();
            lines.splice(
                at..at,
                back.iter().map(|saved| {
                    if let Some((mut line, was)) = live.remove(&saved.id) {
                        restore(&mut line, was, saved);
                        line
                    } else {
                        saved.clone()
                    }
                }),
            );
        }
    }

    fn restore_position(&mut self, before: &Self, after: &Self) {
        self.level = after.level;
        if before.open != after.open {
            self.open = after.open;
        }
    }
}

impl Headline {
    /// Comparisons treat an absent and a zero-length note alike.
    pub fn note_bytes(&self) -> &[u8] {
        self.note.as_deref().unwrap_or_default()
    }

    /// An imported headline may already exceed the input limit. Keep
    /// its tail reachable without allowing the headline to grow.
    fn limit(&self) -> usize {
        MAX_HEADLINE_CHARS.max(self.text.len())
    }

    fn take_note(&mut self, rows: usize, cols: usize) -> Note {
        let mut note = Note::open(self.note.as_deref(), rows, cols);
        note.set_history(std::mem::take(&mut self.note_history));
        note
    }

    /// A new headline: no text, open.
    fn empty(level: usize, no_indent: bool) -> Headline {
        Headline {
            id: 0,
            text: Vec::new(),
            note: None,
            level,
            open: true,
            open_word: WORD_OPEN,
            term: TEXT_END,
            no_indent,
            marked: false,
            note_history: History::default(),
        }
    }
}

/// A message or question that takes the next key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Notice {
    /// A command that cannot be done where the cursor is. The next key, whichever
    /// it is, takes the box away and does nothing else.
    Cannot(&'static str),
    /// Only a refused copy jumps to the first mark when dismissed.
    DestinationInBlock { copy: bool },
    /// Deleting this headline would also discard an attached note, hidden
    /// descendants, or both. Only Y confirms.
    DeleteHeadline { note: bool, hidden: bool },
    /// *Search Replace* at a place it found, with *Ask Before Replace* on. Y
    /// replaces, N and `enter` do not, and the search goes on if more places
    /// were asked for; `esc` ends it. Two answers that SKPlus does not have: A
    /// replaces at this place and at every one after it, asking no more, and Q
    /// ends it as `esc` does. No other key does anything.
    Replace,
}

/// What SKPlus says when a search finds nothing, or nothing more, and when
/// `c-u` ends a *Search Replace* at its question.
const NOT_FOUND: Notice = Notice::Cannot("Search string not found");
const INTERRUPTED: Notice = Notice::Cannot("*** INTERRUPTED");

impl Notice {
    /// The words compared with the recorded SKPlus box, if any.
    pub fn text(self) -> &'static str {
        match self {
            Notice::Cannot(what) => what,
            Notice::DestinationInBlock { .. } => "Destination is in block",
            Notice::DeleteHeadline {
                note: true,
                hidden: true,
            } => "Delete headline, note and hidden headlines (Y/N)?",
            Notice::DeleteHeadline { note: true, .. } => "Delete headline and attached note (Y/N)?",
            Notice::DeleteHeadline { .. } => "Delete hidden headlines (Y/N)?",
            Notice::Replace => "Replace (Y/N)?",
        }
    }

    /// The status line includes the extra answers for Search Replace.
    pub fn said(self) -> &'static str {
        match self {
            Notice::Replace => "Replace (Y/N/A/Q)?",
            other => other.text(),
        }
    }

    /// Whether it waits for Y or N.
    pub fn is_question(self) -> bool {
        matches!(self, Notice::DeleteHeadline { .. } | Notice::Replace)
    }
}

/// A text that SKPlus asks for in a box: what to search for, what to put in its
/// place. It offers the text given last time, and the first character typed
/// takes that text's place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub text: Vec<u8>,
    offered: bool,
    pub cursor: usize,
}

impl Field {
    fn offer(text: &[u8]) -> Field {
        Field {
            cursor: text.len(),
            text: text.to_vec(),
            offered: true,
        }
    }

    /// A field with a text to go on with: no character typed takes its place.
    fn with(text: Vec<u8>) -> Field {
        Field {
            cursor: text.len(),
            text,
            offered: false,
        }
    }

    /// The text is the one given last time, and no key has changed it yet: a
    /// character typed now takes its place.
    pub fn offered(&self) -> bool {
        self.offered && !self.text.is_empty()
    }

    fn insert(&mut self, bytes: &[u8]) {
        if std::mem::take(&mut self.offered) {
            self.text.clear();
            self.cursor = 0;
        }
        self.text
            .splice(self.cursor..self.cursor, bytes.iter().copied());
        self.cursor += bytes.len();
    }

    /// A key in the field. `enter` and `esc` are not for it.
    fn key(&mut self, key: Key, limit: usize) -> Outcome {
        match key.base {
            // What the clipboard holds goes into the field (`Editor::paste`).
            Base::Char('v') if key.ctrl && !key.alt && !key.shift => return Outcome::Paste,
            Base::Char(c) | Base::Keypad(c) if !key.ctrl && !key.alt => {
                let Some(byte) = cp437_byte(c) else {
                    return Outcome::NoSuchChar(c);
                };
                if self.offered || self.text.len() < limit {
                    self.insert(&[byte]);
                }
            }
            Base::Left | Base::Right | Base::Home | Base::End | Base::Delete => {
                self.offered = false;
                match key.base {
                    Base::Left => self.cursor = self.cursor.saturating_sub(1),
                    Base::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
                    Base::Home => self.cursor = 0,
                    Base::End => self.cursor = self.text.len(),
                    Base::Delete if self.cursor < self.text.len() => {
                        self.text.remove(self.cursor);
                    }
                    _ => {}
                }
            }
            Base::Backspace => {
                self.offered = false;
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.text.remove(self.cursor);
                }
            }
            _ => {}
        }
        Outcome::Done
    }
}

/// What `c-k w` writes to a file of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Portion {
    /// The marked block, as *Block Copy* takes it, with its notes.
    Block,
    /// The hoisted headline and those under it: all that is in sight.
    Hoisted,
    /// The whole outline.
    Whole,
}

/// One of SKPlus's boxes that take more than a Y or an N, while it is open. The
/// keys go to it; `esc` closes it and nothing has happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    /// *Search Replace*: the text to find, and then (`with`) what to put in
    /// its place.
    Replace { text: Field, with: Option<Field> },
    /// *Search Options*, a menu as SKPlus has one: the row the cursor is on
    /// (`search::ROWS`).
    Options { row: usize },
    /// `c-k w`: the name of the new file that a part of the outline (`what`)
    /// is to be written to. SKPlus's *Block Write to File* asks so for the
    /// name of a text file.
    Write { what: Portion, name: Field },
    /// `a-e`: the target of the link at the cursor, in the headline (no
    /// `row`) or in a note's line (`row`).
    Link {
        field: Field,
        head: usize,
        row: Option<usize>,
        range: Range<usize>,
    },
}

/// What the editor remembers of searching.
#[derive(Debug, Clone, Default)]
struct Search {
    options: search::Options,
    /// The two texts offered again by *Search Replace*.
    replace_text: Vec<u8>,
    with: Vec<u8>,
    /// The last find term, independent of Search Replace.
    last_find: Option<FindTerm>,
    /// The open note's window was opened by a search, or a search put its
    /// cursor where it is.
    in_note: bool,
    /// Where the next search goes on, after such a window was closed: behind
    /// the place in the note, not at the cursor in the headline's text, which
    /// comes before the note. It holds through the keys of the next search
    /// only (`Editor::key`).
    resume: Option<Place>,
}

#[derive(Debug, Clone)]
enum FindTerm {
    Literal(Vec<u8>),
    Regex(RegexTerm),
}

/// A match of `find` at or after/before `from` that does not overlap any link
/// target span when `skip` gives the match length.
fn find_outside(
    line: &[u8],
    from: usize,
    direction: Direction,
    targets: &[Range<usize>],
    skip: Option<usize>,
    find: &impl Fn(&[u8], usize) -> Option<usize>,
) -> Option<usize> {
    let Some(len) = skip else {
        return find(line, from);
    };
    let mut at = from;
    loop {
        let found = find(line, at)?;
        let end = found.saturating_add(len);
        if !targets
            .iter()
            .any(|span| found < span.end && span.start < end)
        {
            return Some(found);
        }
        match direction {
            Direction::Forward => at = found + 1,
            Direction::Backward => at = found,
        }
    }
}

/// What a *Search Replace* that has ended says: in how many places it
/// replaced, if in any.
fn replaced(places: usize) -> Outcome {
    match places {
        0 => Outcome::Done,
        places => Outcome::Replaced(places),
    }
}

/// A place that a search looks at: in the text of a headline, or in a line of
/// its note. The note's places come after the text's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    /// The headline.
    head: usize,
    /// The line of its note; `None`: the headline's text.
    note: Option<usize>,
    /// The place in the text, or in the note's line.
    at: usize,
}

impl Place {
    fn text(head: usize, at: usize) -> Place {
        let note = None;
        Place { head, note, at }
    }

    /// One character on.
    fn next(self) -> Place {
        let at = self.at + 1;
        Place { at, ..self }
    }
}

/// A *Search Replace* on its way: between its places while it asks.
#[derive(Debug, Clone)]
struct Replacing {
    /// How many places it has still to work on (`None`: all there are, as
    /// otled has it), whether it found one yet, and in how many it replaced.
    left: Option<usize>,
    found: bool,
    done: usize,
    /// It started at the outline's first headline, as *Global Search* has it.
    whole: bool,
    /// Where the search goes on.
    from: Place,
    /// The place it asks about.
    at: Place,
    /// Behind the last replacement: where the cursor is put at the end, if it
    /// was not asked there.
    behind: Option<Place>,
}

/// What became of a paste or clipboard import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pasted {
    /// The session clipboard changed. The document did not.
    Imported,
    /// There was nothing to paste, nothing to paste it on, or a question open.
    Nothing,
    /// The text went into an argument, search or filename field.
    Field,
    /// It went in at the cursor: into a headline's text, or into the open note.
    /// `beyond_skplus`: the note is now longer than SKPlus's Notepad holds.
    AtCursor { beyond_skplus: bool },
    /// It went to the end of the note of the cursor's headline, as so many
    /// lines. `headline`: its first line became the headline's text instead.
    /// `too_long`: a line went there because the headline has no room for it.
    InNote {
        lines: usize,
        headline: bool,
        too_long: bool,
        beyond_skplus: bool,
    },
}

/// Why nothing of a paste was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotPasted {
    FieldFull(usize),
    ReadOnly,
    /// It has a character that code page 437, and so an .OTL file, does not have.
    NoSuchChar(char),
    /// The note would be longer than a note can be.
    NoteFull,
}

/// What a key led to, for the program that owns the terminal and the file.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    ReadOnly,
    /// Done; draw the window again.
    Done,
    /// The first key of a two-key command (`c-k`, `c-q`); the next key completes it.
    Prefix,
    /// *Save*: write the file and go on.
    Save,
    /// `esc` in the outline: show the exit key.
    ExitHint,
    /// `c-4`: leave, saving first if the outline changed.
    Leave,
    /// `c-k q`: leave without saving (the program asks first if there are changes).
    Abandon,
    /// `f1`: show the list of keys (`Editor::key_list`).
    Help,
    /// Ask which key to describe, without executing it.
    Tell,
    /// Export the supplied text to the desktop.
    Export(String),
    /// Import desktop text into the session clipboard.
    Import,
    /// Start an editable argument from the desktop clipboard.
    ClipText,
    /// Paste into a Search Replace or file name prompt.
    Paste,
    /// Insert needs the same URL choices as a direct terminal paste.
    ReviewPaste(String),
    CopiedText,
    CutText,
    NeedSelection,
    BadArgument,
    MultilineField,
    PastedText,
    EmptyClipboard,
    NoSearchText,
    /// The search that ran, including on a repeat in the opposite direction.
    Find {
        direction: Direction,
        text: String,
        regex: bool,
        found: bool,
    },
    InvalidRegex(String),
    MultilineSearch,
    MultilineReverse,
    MultilineArgument,
    MultilineInHeadline,
    /// F2 follows the reference at the cursor or in the note. An argument
    /// names a specific target and bypasses the contextual search.
    OpenTarget(Option<String>),
    /// Ctrl+O lists other outlines, or names one with an argument.
    OpenOutline(Option<String>),
    /// Pick a top-level destination for the current branch.
    ChooseRoot {
        roots: Vec<(usize, String)>,
        follow: bool,
    },
    MoveInHoist,
    NoMoveRoot,
    NoOutlineName,
    /// `a-h`: list what the saves took away; `Editor::bring_back` puts one of
    /// them back.
    Lost,
    /// `c-d`: type the time and date at the cursor: give
    /// `Editor::date` the text, which the host's clock has.
    Date,
    /// *Go to Previous Position*, and there is none to go to.
    NoPrevious,
    /// `a-bksp` with no change to take back, and `as-bksp` with none to put
    /// back: in the outline, and in a note.
    NothingToUndo,
    NothingToRedo,
    /// `a-[` on a headline that has all of the outline under it already,
    /// and `a-]` with no headline hoisted.
    NothingToHoist,
    NotHoisted,
    /// `c-k [` while no block shows, and while the block's headlines with
    /// those under them are all that is in sight.
    NoBlock,
    BlockIsAll,
    /// While the block's headlines are hoisted, a command was taken back: it
    /// reached from one part into another, or it took a part's first
    /// headline off the top level.
    AcrossParts,
    PartsFirst,
    /// `a-left` with no place to go back to, and `a-right` with none to go
    /// forward to.
    NoPlaceBack,
    NoPlaceAhead,
    /// A character was typed and the headline has no room for it.
    Full,
    /// A key in a note would have made the note longer than it can be.
    NoteFull,
    /// A key in a note made the note longer than SKPlus's Notepad holds.
    NoteBeyondSkplus,
    /// A character was typed that code page 437, and so an .OTL file, does not have.
    NoSuchChar(char),
    /// *Search Replace* stopped in a note: the note has no room for the
    /// replacement.
    ReplaceNoteFull,
    /// *Search Replace* stopped: the headline has no room for the replacement.
    ReplaceFull,
    /// A *Search Replace* has ended, and replaced the text in so many places
    /// (not none).
    Replaced(usize),
    /// `c-k w` requests export of `Editor::portion_otl`. The application
    /// confirms replacement and calls `Editor::ask_write` on refusal or error.
    Write(String),
    /// `c-k w` on an outline without a headline.
    NothingToWrite,
    /// Not a command of this version.
    /// `a-f`: the program is to list the filters, and give the one that is
    /// picked to `Editor::filter`.
    Filters,
    /// A filter found no headline, and no view was made.
    NothingFor(Filter),
    /// `a-r`, and no filter has run yet.
    NoFilter,
    Unknown(Key),
}

/// The marks SKPlus draws before a headline's text.
pub const MARK_CLOSED: char = '►';
pub const MARK_NOTE: char = '≡';
pub const MARK_CURRENT: char = '▌';

/// Clip a raw (unscrolled, row-local) column range to the visible window
/// `[left, left + cols)`. This is the shared clipping rule for the span
/// columns of both notes and headlines; an empty range, or one wholly outside
/// the window, gives `None`.
pub(crate) fn window_span(range: Range<usize>, left: usize, cols: usize) -> Option<Range<usize>> {
    let right = left.saturating_add(cols);
    let from = range.start.max(left).saturating_sub(left);
    let to = range.end.min(right).saturating_sub(left);
    (from < to).then_some(from..to)
}

/// One row of the window, laid out as SKPlus lays it out.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The row's characters, from the window's first column, without trailing spaces.
    pub text: String,
    /// The cursor's headline. SKPlus draws a bar across this row, from the column
    /// before its text, where the marks are, to the window's edge. otled's
    /// bar starts at the text.
    pub current: bool,
    /// The column where the headline's text starts in the window; the first
    /// column, if the window has moved sideways beyond that.
    pub text_from: usize,
    /// The columns of the row's marks for a closed headline and for a note, where
    /// the window shows them.
    pub marks: Vec<usize>,
    /// Dim the closed triangle when the parent is unfinished but every
    /// direct child is done.
    pub dim_triangle: bool,
    /// The column of the cursor's mark (`MARK_CURRENT`), where the window
    /// shows it: SKPlus draws one on the cursor's headline unless that has a
    /// note, whose mark is in the same column. otled draws none: the bar
    /// alone says where the cursor is.
    pub cursor_mark: Option<usize>,
    /// The headline is in the marked block, and the block shows. SKPlus draws
    /// such a row as a bar of another color, but for the cursor's own row.
    pub in_block: bool,
    /// The headline's note holds a URL (`crate::url`). SKPlus knows nothing of
    /// that; otled draws the note's mark as another character then.
    pub link: bool,
    /// The window's columns with the text that *Search Replace* asks about,
    /// while its question is up. SKPlus leaves it to the cursor to show the
    /// place; otled sets the text off.
    pub asked: Option<Range<usize>>,
    /// The columns of the current text argument.
    pub selected: Option<Range<usize>>,
    /// The columns of the WikiWords in the text that some headline begins
    /// with: links to that headline (`crate::wiki`).
    pub links: Vec<Range<usize>>,
    /// The columns of the other WikiWords in the text, which no headline
    /// begins with: `f2` on one offers to make its headline.
    pub unmade: Vec<Range<usize>>,
    /// The columns of the URLs and local paths in the text (`crate::url`),
    /// in their order, as far as the window shows them.
    pub urls: Vec<Range<usize>>,
    /// The columns of the word that this headline begins with, while the
    /// cursor is in that WikiWord somewhere in a headline's text: this is a
    /// headline that `f2` would go to.
    pub target: Option<Range<usize>>,
    /// Dim ordinary text on a completed headline unless it is current
    /// or being viewed in Done this week.
    pub dimmed: bool,
    /// The columns of the time tags in the text (`crate::tag`), and how each
    /// is to show. A WikiWord inside a tag (`@BH`) is the tag's, and is in
    /// neither `links` nor `unmade`.
    pub tags: Vec<(Range<usize>, tag::Show)>,
}

/// Where the typing is (`Editor::typing`): the text of the cursor's
/// headline, the cursor's place in it, which can be beyond its end, and the
/// word behind an `@` that the cursor is at, if it is at one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Typing<'a> {
    pub text: &'a [u8],
    pub pos: usize,
    pub word: Option<&'a [u8]>,
}

/// A word behind an `@` in a headline's text that the cursor is at: the
/// headline, and where its `@` is in the text. The cursor is at a word while
/// it is in it or right behind it, and when it leaves a word that stands for
/// a date, the word becomes that date (`Editor::date_step`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WordAt {
    head: usize,
    at: usize,
}

/// Where the cursor was when it left for a WikiWord's headline, or when it
/// went back from one: a place for `a-left` or `a-right` to go to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stop {
    /// The headline, by its place in the whole outline.
    head: usize,
    /// The cursor's place in the headline's text.
    pos: usize,
    /// The line and column of the note's cursor, if the note's window was
    /// open.
    note: Option<(usize, usize)>,
    /// Outermost hoist first.
    hoisted: Vec<SavedHoist>,
}

/// A part can grow more than one top-level headline. Remember each
/// root's position in the whole outline and the part it belonged to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SavedHoist {
    roots: Vec<(usize, usize)>,
    filter: Option<Filter>,
}

/// The places to go back to and those to go forward to again, the nearest
/// last in each.
#[derive(Debug, Clone, Default)]
struct Jumps {
    back: Vec<Stop>,
    ahead: Vec<Stop>,
}

/// How many places to go back to are kept: the oldest gives way.
const MAX_STOPS: usize = 100;

impl Jumps {
    /// The cursor left a place for a WikiWord's headline: that is where
    /// `a-left` goes back to first, and nothing is ahead any more.
    fn left(&mut self, from: Option<Stop>) {
        self.back.extend(from);
        if self.back.len() > MAX_STOPS {
            self.back.remove(0);
        }
        self.ahead.clear();
    }

    /// The outline changed from `was` to `now`: each place stays with its
    /// headline. One whose headline is gone is no place any more.
    fn follow(&mut self, edit: Edit, was: &[Headline], now: &[Headline]) {
        if edit == Edit::InPlace {
            return;
        }
        if self.back.is_empty() && self.ahead.is_empty() {
            return;
        }
        if was
            .iter()
            .map(|line| line.id)
            .eq(now.iter().map(|line| line.id))
        {
            return;
        }
        let positions: HashMap<_, _> = now.iter().enumerate().map(|(i, h)| (h.id, i)).collect();
        let moved = |i: usize| positions.get(&was[i].id).copied();
        for stops in [&mut self.back, &mut self.ahead] {
            stops.retain_mut(|stop| {
                let Some(head) = moved(stop.head) else {
                    return false;
                };
                stop.head = head;
                // A hoist whose headlines are all gone takes the hoists
                // inside it along.
                for hoist in &mut stop.hoisted {
                    hoist.roots.retain_mut(|(root, _)| {
                        let Some(at) = moved(*root) else { return false };
                        *root = at;
                        true
                    });
                }
                if let Some(i) = stop.hoisted.iter().position(|view| view.roots.is_empty()) {
                    stop.hoisted.truncate(i);
                }
                true
            });
        }
    }
}

/// What is hoisted, for the status line: the one headline that `a-[`
/// hoisted, or how many parts of the block `c-k [` has in sight, counting
/// those that have a headline. A filter's view is counted by its parts too,
/// if it has but one (`Editor::hoisted_by` has the filter).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hoisted<'a> {
    Headline(&'a Headline),
    Parts(usize),
}

/// The WikiWord at the cursor, for `f2`, and the headlines that begin with
/// it: for each its place in the whole outline, for `Editor::go_to_headline`,
/// and
/// its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wiki {
    pub word: String,
    pub headlines: Vec<(usize, String)>,
}

impl Command {
    /// Whether the command leaves the cursor's headline as the previous position
    /// (`Editor::previous`). These do, whether they then go anywhere or not, and
    /// also when SKPlus refuses them: the ones that go to another headline, that
    /// make one, and that change the outline's shape or what shows of it. Two
    /// more do it only at one place in the text, see `delete_previous_char` and
    /// `delete_word`. *Go to Previous Position* does it too, but takes the old
    /// one first.
    fn sets_previous(self) -> bool {
        use Command::*;
        matches!(
            self,
            PreviousHeadline
                | NextHeadline
                | PreviousScreen
                | NextScreen
                | StartOfFile
                | EndOfFile
                | StartOfWindow
                | EndOfWindow
                | OpenOneLevel
                | CloseOneLevel
                | OpenAllLevels
                | CloseAllLevels
                | InsertHeadline
                | InsertHeadlineDeeper
                | Promote
                | Demote
                | MoveUp
                | MoveDown
        )
    }
}

/// The outline around what is hoisted: the headlines that are out of the
/// commands' sight until the hoist is left. `a-[` hoists one headline with
/// those under it, and what waits is what is before them and after them.
/// `c-k [` hoists the headlines of the marked block, each with those under
/// it: they are several parts, and what lies between each two waits too.
#[derive(Debug, Clone)]
struct Outside {
    /// The headlines that wait: those before the first part, those between
    /// each two, and those after the last. One more than there are parts.
    gaps: Vec<Vec<Headline>>,
    /// The parts in sight, in the outline's order.
    parts: Vec<Part>,
    /// Prior first headlines of parts, by identity. When undo restores
    /// one at a shared boundary, it belongs to that part, even if the
    /// part is now empty or has had several different first headlines.
    former: HashMap<usize, usize>,
    /// The headline that was on the window's first row when a key made the
    /// hoist, counted from the first of all that this holds, which is where
    /// the window is again when `a-]` leaves the hoist; the first part's
    /// first headline for a hoist that no key made.
    top: usize,
    /// The filter that found the parts, if this is a filter's view (`a-f`).
    /// Its headlines can be such as do not show in the outline around them,
    /// inside a closed headline.
    filter: Option<Filter>,
}

/// One part of what is in sight while headlines are hoisted: a hoisted
/// headline with those under it, and whatever the commands have made of
/// them since. It keeps its place in the outline.
#[derive(Debug, Clone)]
struct Part {
    /// How many of the headlines in sight are its own.
    len: usize,
    /// How many it had when it was hoisted: the window that `a-]` gives
    /// back is as much lower as the parts above it have grown.
    was: usize,
    /// The level of its first headline in the outline around it. In sight
    /// that headline is on the top level.
    level: usize,
    /// The part that it lies in, of those that were in sight before these:
    /// a hoist inside a hoist. 0 where nothing was hoisted before.
    of: usize,
}

/// A run of the headlines in sight that is to be a part of a hoist: where it
/// starts and how many it has, and the rest of a `Part`.
#[derive(Debug, Clone, Copy)]
struct Span {
    start: usize,
    len: usize,
    was: usize,
    level: usize,
    of: usize,
}

impl Outside {
    /// Where each part begins among the headlines in sight.
    fn starts(&self) -> impl Iterator<Item = usize> + '_ {
        self.parts.iter().scan(0, |at, part| {
            let start = *at;
            *at += part.len;
            Some(start)
        })
    }

    /// The part that has the headline at `i` of those in sight. For a place
    /// behind them all it is the last part that has any, and the first if
    /// none has.
    fn part_at(&self, i: usize) -> usize {
        let mut parts = self.starts().zip(&self.parts);
        let has = parts.position(|(start, part)| (start..start + part.len).contains(&i));
        let last = || self.parts.iter().rposition(|part| part.len > 0);
        has.or_else(last).unwrap_or(0)
    }

    /// How many headlines wait before those of the part `k`.
    fn before(&self, k: usize) -> usize {
        self.gaps[..=k].iter().map(Vec::len).sum()
    }

    /// How many of the headlines in sight are before the place `at`, which
    /// counts from the first of all that this holds.
    fn seen_before(&self, at: usize) -> usize {
        let (mut all, mut seen) = (0, 0);
        for (gap, part) in self.gaps.iter().zip(&self.parts) {
            all += gap.len();
            if at <= all {
                return seen;
            }
            if at < all + part.len {
                return seen + at - all;
            }
            all += part.len;
            seen += part.len;
        }
        seen
    }

    /// Where the headline at `at`, of all that this holds, is among those in
    /// sight; `None` for one that waits.
    fn inside(&self, at: usize) -> Option<usize> {
        let mut all = 0;
        for (gap, part) in self.gaps.iter().zip(&self.parts) {
            all += gap.len();
            if at < all {
                return None;
            }
            if at < all + part.len {
                return Some(self.seen_before(at));
            }
            all += part.len;
        }
        None
    }

    /// The window's first row as it was when the hoist was made: as much
    /// lower as the parts that were above it have grown since.
    fn top_now(&self) -> usize {
        let (mut all, mut top) = (0, self.top);
        for (gap, part) in self.gaps.iter().zip(&self.parts) {
            all += gap.len() + part.was;
            if all <= self.top {
                top = (top + part.len).saturating_sub(part.was);
            }
        }
        top
    }
}

/// The headlines in sight with those that wait around and between them: all
/// that a hoist holds, in the outline's order. The last part takes whatever
/// is left, so that no headline can go missing.
fn put_around<G>(parts: &[Part], gaps: G, seen: Vec<Headline>) -> Vec<Headline>
where
    G: IntoIterator<Item = Vec<Headline>>,
{
    interleave(parts, gaps, seen, |mut h, level| {
        h.level += level;
        h
    })
}

fn interleave<T, G>(
    parts: &[Part],
    gaps: impl IntoIterator<Item = G>,
    seen: Vec<T>,
    mut restore: impl FnMut(T, usize) -> T,
) -> Vec<T>
where
    G: IntoIterator<Item = T>,
{
    let mut gaps = gaps.into_iter();
    let mut lines: Vec<T> = gaps.next().into_iter().flatten().collect();
    let mut seen = seen.into_iter();
    let last = parts.len().saturating_sub(1);
    for (k, (part, gap)) in parts.iter().zip(gaps).enumerate() {
        let own = match k == last {
            true => usize::MAX,
            false => part.len,
        };
        lines.extend(seen.by_ref().take(own).map(|h| restore(h, part.level)));
        lines.extend(gap);
    }
    lines
}

/// Why a command was taken back while several parts are hoisted (`c-k [`):
/// what it did reached from one part into another, or it took a part's first
/// headline off the top level, where the outline around the part has no
/// place for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    Across,
    Top,
}

/// The headlines in sight before a command, while several parts are hoisted,
/// and where the cursor and the window were: what tells which part the
/// command changed, and what is put back if it must not stand.
struct Before {
    lines: Vec<Headline>,
    cur: usize,
    top: usize,
    col: usize,
    left: usize,
    previous: Option<usize>,
    search: Search,
    note: Option<Note>,
    note_visit: usize,
    changed: bool,
}

pub struct Editor {
    keymap: Arc<Keymap>,
    read_only: bool,
    next_id: usize,
    /// The headlines in the file's order. An outline can have none.
    lines: Vec<Headline>,
    /// The headline the cursor is on. It is always one that shows.
    cur: usize,
    /// The headline on the window's first row.
    top: usize,
    /// The previous position, where *Go to Previous Position* goes: the headline
    /// the cursor was on before the last command that sets it
    /// (`Command::sets_previous`). After a load it is the headline that has the
    /// cursor's bit in the file, which may be one that does not show. `None` in a
    /// new outline, in a file without that bit, and once that headline is deleted.
    previous: Option<usize>,
    /// The cursor's column, counted from the outline's left edge whatever part of
    /// it the window shows; never left of its headline's text.
    col: usize,
    /// The column at the window's left edge: more than 0 once the cursor has gone
    /// beyond the window's width.
    left: usize,
    /// The changes made to the outline while otled runs, for `a-bksp` and
    /// `as-bksp`. A change is what one key did to the headlines: their texts,
    /// their notes, their levels, which there are and in what order.
    history: History<Headline>,
    /// The headlines as `history` last saw them and the cursor's place in
    /// the whole outline. Store a text offset since hoisting changes indent.
    kept: Vec<Headline>,
    kept_cursor: (usize, usize),
    /// What is out of sight while headlines are hoisted (`a-[`, `c-k [`),
    /// for each hoist that was entered, the outermost first. `lines` then
    /// has the hoisted headlines and those under them alone, so that every
    /// command takes them for the whole outline. SKPlus has no hoist.
    hoists: Vec<Outside>,
    /// How often a hoist was entered or left: a command that did either has
    /// left the parts as long as they are (`follow_parts`).
    made: usize,
    /// Why the last command was taken back, if it was (`follow_parts`).
    refused: Option<Refused>,
    /// The places that `f2` left for a WikiWord's headline, which
    /// `a-left` goes back to, and those that `a-left` left in turn, which
    /// `a-right` goes forward to: as a browser keeps its pages.
    jumps: Jumps,
    /// Contents at the last save. Typing can revise a history entry in place,
    /// so an undo stack length alone cannot identify the saved outline.
    saved: Option<Vec<Headline>>,
    /// F7 and F8 make marks count toward a save. Toggling a subtree
    /// with Ctrl+K L alone does not, as in SKPlus.
    marks_changed: bool,
    /// The window's size in rows and columns of text (SKPlus's own is 45 by 78).
    rows: usize,
    cols: usize,
    /// Columns each level is indented by (*Headline Indentation*; SKPlus starts at 2).
    indent: usize,
    /// The outline's text or shape changed since the load or the last save. Moving
    /// the cursor and opening or closing headlines do not count: SKPlus leaves on
    /// `esc` without writing those, and only *Save* puts them in the file.
    changed: bool,
    /// First key of a pending two-key command.
    prefix: Option<Key>,
    argument: Option<Argument>,
    last_text: Vec<u8>,
    text_clipboard: Vec<Vec<u8>>,
    /// SKPlus's box, waiting for a key.
    notice: Option<Notice>,
    /// The note of the cursor's headline while its window is open: the keys go
    /// to it. What it changes is in the headline at once.
    note: Option<Note>,
    note_visit: usize,
    /// The size of a note's window (SKPlus's own is 8 by 48, over the outline's
    /// corner).
    note_rows: usize,
    note_cols: usize,
    /// The marked block shows (*Block Mark Hide/Display* turns it off and on).
    /// After a load it does not: the headlines that are marked in the file are
    /// marked, but not drawn so until a command shows the block.
    block_shown: bool,
    /// Search options, saved find and replace terms, and note continuation.
    search: Search,
    /// The *Search Replace*, *Search Options*, or export prompt.
    prompt: Option<Prompt>,
    /// A *Search Replace* that asks before it replaces (`Notice::Replace`).
    replacing: Option<Replacing>,
    /// The time, which the program gives before a key (`set_clock`): what the
    /// time tags are read against. An editor that was never given one makes
    /// no word a date and marks nothing done.
    clock: Option<Clock>,
    /// A word did not become its date, for want of room in the headline
    /// (`date_unfit`).
    unfit: bool,
    /// The filter that ran last, which `a-r` runs again.
    last_filter: Option<Filter>,
    /// Show every link in full, or hide the URL after `[label]`.
    reveal: bool,
}

/// SKPlus's window on DOSBox's 80x50 screen: the size the recordings were made at.
pub const SKPLUS_ROWS: usize = 45;
pub const SKPLUS_COLS: usize = 78;

/// The column of a top-level headline's text.
const TEXT_COL: usize = 3;

/// The distance between tab stops when pasting text.
const TAB: usize = 8;

/// The most characters a headline may grow to: the file format's field
/// limit. An imported headline that is longer stays reachable and may shrink,
/// but cannot grow.
pub const MAX_HEADLINE_CHARS: usize = MAX_FIELD_BYTES;

/// The most characters a prompt or box field may hold, as in SKPlus's own
/// fields. Argument fields are not capped.
const MAX_PROMPT_CHARS: usize = 254;

/// The most characters two headlines may have together to be joined.
const MAX_JOINED: usize = MAX_HEADLINE_CHARS;

/// Load a snapshot for comparison without initializing an editor. Both the new
/// `.otl` format and legacy SideKick Plus `.OTL` files are readable here.
pub fn headlines_from_otl(buf: &[u8]) -> io::Result<Vec<Headline>> {
    decode(buf, true).map(|(lines, _)| lines)
}

fn decode(buf: &[u8], allow_legacy: bool) -> io::Result<(Vec<Headline>, Option<usize>)> {
    let parsed = parse_otl(buf, "cp437")?;
    if parsed.legacy && !allow_legacy {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "legacy SideKick Plus .OTL file; convert it with otl-convert to the new .otl format",
        ));
    }
    let mut lines = Vec::with_capacity(parsed.recs.len());
    for (r, level) in parsed.recs.iter().zip(depths(&parsed.recs)) {
        lines.push(Headline {
            id: 0,
            text: r.chars.clone(),
            note: r.off_note.map(|at| buf[at..at + r.note_len].to_vec()),
            level,
            open: r.open_word & OPEN_BIT != 0,
            open_word: r.open_word,
            term: r.term,
            no_indent: r.flags.no_indent,
            marked: r.flags.marked,
            note_history: History::default(),
        });
    }
    Ok((lines, parsed.recs.iter().rposition(|r| r.flags.cursor)))
}

impl Default for Editor {
    fn default() -> Editor {
        Editor::new()
    }
}

impl Editor {
    /// Read an outline from the bytes of a new `.otl` file. Legacy SideKick Plus
    /// `.OTL` files are refused; `otl-convert` converts them first.
    pub fn from_otl(buf: &[u8]) -> io::Result<Editor> {
        let (lines, previous) = decode(buf, false)?;
        let mut ed = Editor::with(lines);
        // If more than one headline has the bit, the last of them.
        ed.previous = previous;
        Ok(ed)
    }

    /// Open a file, or start an empty outline if it does not exist. A viewer
    /// may move the cursor, search, fold and filter for the whole session.
    pub fn open(bytes: Option<&[u8]>, read_only: bool) -> io::Result<Editor> {
        let mut editor = match bytes {
            Some(bytes) => Self::from_otl(bytes)?,
            None => Self::new(),
        };
        editor.read_only = read_only;
        Ok(editor)
    }

    /// A save that preserved tighter permissions released the writer's
    /// lock. Keep this view, but allow no more edits to this file.
    pub fn make_read_only(&mut self) {
        self.read_only = true;
    }

    /// Leaving the outline also leaves the date word at the cursor.
    /// Wait until a destination has been selected and parsed.
    pub fn prepare_switch(&mut self) {
        if let Some(word) = self.word_here() {
            self.date_step(word, None);
        }
    }

    /// Install a freshly parsed outline. Keep session settings and text,
    /// but leave positions, notes, hoists and both undo stacks with their file.
    pub fn switch_to(&mut self, mut next: Editor) {
        next.set_indent(self.indent);
        next.set_size(self.rows, self.cols);
        next.clock = self.clock;
        next.keymap = Arc::clone(&self.keymap);
        next.text_clipboard = std::mem::take(&mut self.text_clipboard);
        next.last_text = std::mem::take(&mut self.last_text);
        next.search = Search {
            in_note: false,
            resume: None,
            ..std::mem::take(&mut self.search)
        };
        *self = next;
    }

    /// A new outline, as SKPlus starts one when there is no file: one headline,
    /// without text. (A file can hold an outline with no headline at all; see
    /// `run`.)
    pub fn new() -> Editor {
        Editor::with(vec![Headline::empty(0, false)])
    }

    fn with(mut lines: Vec<Headline>) -> Editor {
        for (id, line) in lines.iter_mut().enumerate() {
            line.id = id;
        }
        let mut ed = Editor {
            next_id: lines.len(),
            keymap: Keymap::defaults(),
            read_only: false,
            history: History::default(),
            kept: lines.clone(),
            kept_cursor: (0, 0),
            hoists: Vec::new(),
            made: 0,
            refused: None,
            jumps: Jumps::default(),
            saved: Some(lines.clone()),
            marks_changed: false,
            lines,
            cur: 0,
            top: 0,
            previous: None,
            col: 0,
            left: 0,
            rows: SKPLUS_ROWS,
            cols: SKPLUS_COLS,
            indent: 2,
            changed: false,
            prefix: None,
            argument: None,
            last_text: Vec::new(),
            text_clipboard: Vec::new(),
            notice: None,
            note: None,
            note_visit: 0,
            note_rows: SKPLUS_NOTE_ROWS,
            note_cols: SKPLUS_NOTE_COLS,
            block_shown: false,
            search: Search::default(),
            prompt: None,
            replacing: None,
            clock: None,
            unfit: false,
            last_filter: None,
            reveal: false,
        };
        // SKPlus starts on the first headline, whichever one has the cursor's bit.
        // In an outline without headlines its cursor is in the window's corner.
        if !ed.lines.is_empty() {
            ed.col = ed.text_col(0);
        }
        ed
    }

    /// Only new headlines come through here. Reordering and restoring
    /// existing headlines leaves their identity intact.
    fn insert_new(&mut self, at: usize, added: impl IntoIterator<Item = Headline>) {
        let numbered = added.into_iter().map(|mut line| {
            line.id = self.next_id;
            self.next_id += 1;
            line
        });
        self.lines.splice(at..at, numbered);
    }

    /// The outline as an .OTL file, as SKPlus would save it: the cursor's bit on the
    /// cursor's headline, the note and sibling bits from what the outline holds.
    pub fn to_otl(&self) -> io::Result<Vec<u8>> {
        // The whole outline, also while a headline is hoisted.
        otl_of(&self.headlines(), self.whole(self.cur))
    }

    /// Which part of the outline `c-k w` writes to a file of its own: the
    /// marked block, if any of it shows, or else all that is in sight, which
    /// is the whole outline unless a headline is hoisted.
    pub fn portion(&self) -> Portion {
        match (self.block().is_empty(), self.hoists.is_empty()) {
            (false, _) => Portion::Block,
            (true, false) => Portion::Hoisted,
            (true, true) => Portion::Whole,
        }
    }

    /// That part as an .OTL file of its own, and how many headlines it has.
    /// The block is what *Block Copy* takes, with its notes: the headlines of
    /// it that are under no other one of it are the new outline's top level,
    /// and the cursor is on the first. What is in sight is written as it is,
    /// with the cursor where it is. No headline is marked in the new file.
    /// SKPlus has no such command: its *Block Write to File* writes a text
    /// file.
    pub fn portion_otl(&self) -> io::Result<(Vec<u8>, usize)> {
        let block = self.block();
        let (mut lines, cursor) = match block.is_empty() {
            true => (self.lines.clone(), self.cur),
            false => (self.block_for(&block, 0, true), 0),
        };
        for h in &mut lines {
            h.marked = false;
        }
        Ok((otl_of(&lines, cursor)?, lines.len()))
    }

    /// `c-k w`: ask for the name of the new file.
    fn write_asks(&mut self) -> Outcome {
        // A failed expansion belongs to this key. Do not carry an export
        // prompt past the warning and then write the unexpanded word.
        if self.unfit {
            return Outcome::Done;
        }
        if self.lines.is_empty() {
            return Outcome::NothingToWrite;
        }
        let (what, name) = (self.portion(), Field::with(Vec::new()));
        self.prompt = Some(Prompt::Write { what, name });
        Outcome::Done
    }

    /// Ask for the file's name again, with `name` there to change: the
    /// program could not write a file of that name (`Outcome::Write`).
    pub fn ask_write(&mut self, name: &str) {
        if self.note.is_some() || self.notice.is_some() || self.lines.is_empty() {
            return;
        }
        let mut text: Vec<u8> = name.chars().filter_map(cp437_byte).collect();
        text.truncate(MAX_PROMPT_CHARS);
        let (what, name) = (self.portion(), Field::with(text));
        self.prompt = Some(Prompt::Write { what, name });
    }

    /// All of the outline's headlines, also those out of sight while
    /// headlines are hoisted.
    pub fn headlines(&self) -> Cow<'_, [Headline]> {
        if self.hoists.is_empty() {
            return Cow::Borrowed(&self.lines);
        }
        let mut lines = self.lines.clone();
        for out in self.hoists.iter().rev() {
            lines = put_around(&out.parts, out.gaps.iter().cloned(), lines);
        }
        Cow::Owned(lines)
    }

    /// What is hoisted, while something is: the hoisted headline, which is
    /// the first of those that show, or the parts of the block.
    pub fn hoisted(&self) -> Option<Hoisted<'_>> {
        let out = self.hoists.last()?;
        if out.parts.len() > 1 || out.filter.is_some() {
            let parts = out.parts.iter().filter(|part| part.len > 0).count();
            return Some(Hoisted::Parts(parts));
        }
        self.lines.first().map(Hoisted::Headline)
    }

    /// The filter whose view the innermost hoist is, if it is one.
    pub fn hoisted_by(&self) -> Option<Filter> {
        self.hoists.last()?.filter
    }

    /// The filter that ran last, if any has.
    pub fn last_filter(&self) -> Option<Filter> {
        self.last_filter
    }

    /// The headline that the cursor's part of a hoist is under in the whole
    /// outline, which the hoist leaves out of sight: for the status line to
    /// name. None for a part from the outline's top level.
    pub fn part_under(&self) -> Option<&Headline> {
        let mut depth = self.hoists.len().checked_sub(1)?;
        let mut k = self.hoists[depth].part_at(self.cur);
        loop {
            let out = &self.hoists[depth];
            let part = out.parts.get(k)?;
            if part.level > 0 {
                // A part is a headline with all that is under it, so what it
                // is under waits right before it.
                let above = |h: &&Headline| h.level < part.level;
                return out.gaps[..=k]
                    .iter()
                    .rev()
                    .flat_map(|gap| gap.iter().rev())
                    .find(above);
            }
            // On the top level of what was in sight then: beside the first
            // headline of the part that it lies in, of the hoist around.
            k = part.of;
            depth = depth.checked_sub(1)?;
        }
    }

    /// The window's size in rows and columns, at least 3 by 10. A note's window
    /// is then as large: it takes the outline's place, where SKPlus's is a small
    /// one over the outline's corner.
    pub fn set_size(&mut self, rows: usize, cols: usize) {
        self.rows = rows.max(3);
        self.cols = cols.max(10);
        (self.note_rows, self.note_cols) = (self.rows, self.cols);
        if let Some(note) = &mut self.note {
            note.set_size(self.rows, self.cols);
        }
        if !self.lines.is_empty() {
            self.keep_last_row_clear();
            self.keep_last_column_clear();
        }
    }

    pub fn set_indent(&mut self, indent: usize) {
        self.indent = indent.min(8);
        if !self.lines.is_empty() {
            self.col = self.col_on(self.cur);
        }
    }

    /// Whether there is a change that `c-4` would save (see the field).
    pub fn changed(&self) -> bool {
        self.changed
    }

    /// A background save must never commit a half-entered command or
    /// expand (or freeze) a relative date under the cursor.
    pub fn ready_to_autosave(&self) -> bool {
        self.changed()
            && !self.read_only
            && self.prefix.is_none()
            && !self.argument_active()
            && self.prompt.is_none()
            && self.notice.is_none()
            && !self.unfit
            && self
                .word_here()
                .and_then(|word| self.date_of(&word))
                .is_none()
    }

    /// The time by the program's clock. The program gives it before a key, so
    /// that a word behind `@` (`@wed`, `@12/9`, `@tomorrow`) becomes the date
    /// it stands for on that day, and `a-x` marks done with it.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = Some(clock);
    }

    /// Whether a word did not become its date since this was last asked,
    /// because the headline has no room for the date.
    pub fn date_unfit(&mut self) -> bool {
        std::mem::take(&mut self.unfit)
    }

    /// For the program that owns the file: after a save there is no change.
    /// The outline is then what the file holds, and is so again whenever
    /// `a-bksp` and `as-bksp` bring it back to this.
    pub fn set_changed(&mut self, changed: bool) {
        if let Some(note) = self.note.as_mut().filter(|_| !changed) {
            note.end_typing();
            // An open note normally enters the outline's history on close.
            // A save in the middle of a visit needs a history position now.
            self.keep(Edit::Splice);
        }
        self.changed = changed;
        self.marks_changed = false;
        self.saved = (!changed).then(|| {
            let mut saved = self.headlines().into_owned();
            for h in &mut saved {
                h.note_history = History::default();
            }
            saved
        });
        // What is typed from here on is a change of its own.
        self.history.key();
    }

    fn differs_from_save(&self) -> bool {
        let Some(saved) = &self.saved else {
            return true;
        };
        let now = self.headlines();
        // Transfers and moves can exchange equal headlines with different
        // marks. A temporary mark alone still leaves the file clean.
        let compare_marks =
            self.marks_changed || now.iter().zip(saved).any(|(a, b)| !a.same_item(b));
        now.len() != saved.len()
            || now
                .iter()
                .zip(saved)
                .any(|(a, b)| !a.is(b) || (compare_marks && a.marked != b.marked))
    }

    /// The note whose window is open, if one is.
    pub fn note(&self) -> Option<&Note> {
        self.note.as_ref()
    }

    /// The cursor's headline; an outline without headlines has none.
    pub fn current(&self) -> Option<&Headline> {
        self.lines.get(self.cur)
    }

    /// A two-key command is half typed.
    pub fn prefix(&self) -> Option<Key> {
        self.prefix
    }

    /// SKPlus's box is up, and the next key goes to it.
    pub fn notice(&self) -> Option<Notice> {
        self.notice
    }

    /// A box that asks for a text, or the Search Options menu, is open.
    pub fn prompt(&self) -> Option<&Prompt> {
        self.prompt.as_ref()
    }

    /// The cells of the open note's window that show the text a *Search
    /// Replace* asks about: the window's row, and its columns.
    pub fn note_asked(&self) -> Option<(usize, Range<usize>)> {
        let (run, note) = (self.replacing.as_ref()?, self.note.as_ref()?);
        let line = run
            .at
            .note
            .filter(|_| self.notice == Some(Notice::Replace))?;
        note.window_cells(line, run.at.at..run.at.at + self.search.replace_text.len())
    }

    /// The Search Options as they stand.
    pub fn search_options(&self) -> &search::Options {
        &self.search.options
    }

    pub fn view(&self) -> View {
        if self.note.is_some() {
            View::Note
        } else {
            View::Outline
        }
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// Reassignment belongs to this editor session, including later files.
    pub fn rebind(
        &mut self,
        view: View,
        command: Command,
        forms: &[Form],
        keys: &str,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.keymap).rebind(view, command, forms, keys)?;
        self.prefix = None;
        Ok(())
    }

    pub fn key_list(&self) -> &[KeyGroup] {
        self.keymap.help(self.view())
    }

    /// *Insert Time & Date at Cursor* (`c-d`): the text, which the
    /// program has from its clock, goes into the headline at the cursor, or
    /// into the open note. A headline that has no room
    /// for all of it gets none of it (SKPlus puts it in and cuts the headline
    /// off behind its 255th character).
    pub fn date(&mut self, text: &str) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        self.step(|ed| ed.do_date(text))
    }

    fn do_date(&mut self, text: &str) -> Outcome {
        if self.notice.is_some() || self.prompt.is_some() {
            return Outcome::Done;
        }
        if self.note.is_none() {
            if self.lines.is_empty() {
                return Outcome::Done;
            }
            let extra = url::needs_separator(self.text(), self.reveal, self.pos(), text.as_bytes());
            if self.pos().max(self.text().len()) + text.chars().count() + usize::from(extra)
                > MAX_HEADLINE_CHARS
            {
                return Outcome::Full;
            }
        }
        match self.do_paste(text) {
            Err(NotPasted::ReadOnly) => Outcome::ReadOnly,
            Err(NotPasted::NoSuchChar(c)) => Outcome::NoSuchChar(c),
            Err(NotPasted::FieldFull(_)) => Outcome::Full,
            Err(NotPasted::NoteFull) => Outcome::NoteFull,
            Ok(Pasted::AtCursor {
                beyond_skplus: true,
            }) => Outcome::NoteBeyondSkplus,
            Ok(_) => Outcome::Done,
        }
    }

    /// Bring back a headline that a save took away, with those below it that
    /// went with it and their notes. It only adds: nothing in the outline is
    /// changed or removed. It goes where it was, as far as the outline still
    /// has that place: after the nearest headline that was before it under
    /// the same headline, or else as the first under that headline. If the
    /// outline has neither, it goes after the cursor's headline and all under
    /// it. The cursor goes to it. Not while a note's window, a box or a
    /// question is open.
    pub fn bring_back(&mut self, lost: &Lost) -> Option<Back> {
        if self.read_only {
            return None;
        }
        self.step(|ed| ed.do_bring_back(lost))
    }

    fn do_bring_back(&mut self, lost: &Lost) -> Option<Back> {
        self.on_whole(false, |ed| (ed.bring_back_in_whole(lost), Edit::Splice))
    }

    fn bring_back_in_whole(&mut self, lost: &Lost) -> Option<Back> {
        let busy = self.notice.is_some() || self.prompt.is_some() || self.note.is_some();
        if busy || lost.lines.is_empty() {
            return None;
        }
        let (at, level, back) = self.place_of(lost);
        let was = lost.lines[0].level;
        let mut lines = lost.lines.clone();
        for h in &mut lines {
            h.level = level + h.level.saturating_sub(was);
            h.marked = false;
            h.note_history = History::default();
        }
        if let Some(previous) = self.previous.as_mut().filter(|p| **p >= at) {
            *previous += lines.len();
        }
        if self.top >= at && !self.lines.is_empty() {
            self.top += lines.len();
        }
        self.insert_new(at, lines);
        self.prefix = None;
        self.changed = true;
        self.jump_to(at);
        Some(back)
    }

    /// Where a headline that is brought back goes: the place in the list of
    /// headlines, its level there, and what the place is.
    fn place_of(&self, lost: &Lost) -> (usize, usize, Back) {
        let after = |i: usize| {
            let h = &self.lines[i];
            (self.subtree_end(i), h.level, Back::After(h.text.clone()))
        };
        // Only a sibling under the chosen parent can anchor a deletion.
        // A missing parent must not turn its children into top-level rows.
        let home = lost
            .after
            .parent
            .zip(lost.under.as_deref())
            .and_then(|(at, name)| {
                self.lines
                    .iter()
                    .enumerate()
                    .filter(|(_, h)| h.text == name)
                    .min_by_key(|(i, _)| i.abs_diff(at))
                    .map(|(i, _)| i)
            });
        let mut survivor = None;
        let mut parent_distance = Vec::new();
        let mut siblings: HashMap<_, Vec<_>> = HashMap::new();
        for (i, (parent, _)) in crate::lost::relatives(&self.lines).enumerate() {
            let title = &self.lines[i].text;
            if let Some(saved) = &lost.after.survivor {
                // A shortened note has its own surviving title. Rank only
                // parents that contain an actual candidate. Compare each
                // potential parent's text once, even for many children.
                parent_distance.push(match &saved.under {
                    Some((at, name)) if title.as_slice() == name.as_ref() => i.abs_diff(*at),
                    _ => usize::MAX,
                });
                if title == &saved.title {
                    let distance = match parent {
                        Some(p) => parent_distance[p],
                        None if saved.under.is_none() => 0,
                        None => usize::MAX,
                    };
                    let rank = (distance, i.abs_diff(saved.at), i);
                    survivor = Some(survivor.map_or(rank, |best| rank.min(best)));
                }
            }
            if parent == home && (home.is_some() || lost.under.is_none()) {
                siblings.entry(title).or_default().push(i);
            }
        }
        if let Some((_, _, i)) = survivor {
            return after(i);
        }
        for (at, text) in lost.after.indexed() {
            if let Some(indices) = siblings.get(text) {
                if let Some(&i) = indices.iter().min_by_key(|i| i.abs_diff(at)) {
                    return after(i);
                }
            }
        }
        match (&lost.under, home) {
            (Some(text), Some(i)) => (i + 1, self.lines[i].level + 1, Back::Under(text.to_vec())),
            (None, _) if lost.after.is_empty() => (0, 0, Back::AtStart),
            _ if self.lines.is_empty() => (0, 0, Back::AfterCursor),
            _ => {
                let level = self.lines[self.cur].level;
                (self.subtree_end(self.cur), level, Back::AfterCursor)
            }
        }
    }

    // ---- reading the outline's shape ----

    /// The first headline after `i` that is not under it.
    fn subtree_end(&self, i: usize) -> usize {
        let level = self.lines[i].level;
        (i + 1..self.lines.len())
            .find(|&j| self.lines[j].level <= level)
            .unwrap_or(self.lines.len())
    }

    fn has_children(&self, i: usize) -> bool {
        self.lines
            .get(i + 1)
            .is_some_and(|next| next.level > self.lines[i].level)
    }

    fn parent(&self, i: usize) -> Option<usize> {
        let level = self.lines[i].level;
        (0..i).rev().find(|&j| self.lines[j].level < level)
    }

    /// The next headline that shows, if any.
    fn next_showing(&self, i: usize) -> Option<usize> {
        let next = if self.lines[i].open {
            i + 1
        } else {
            self.subtree_end(i)
        };
        (next < self.lines.len()).then_some(next)
    }

    /// The headline that shows before `i`, if any.
    fn prev_showing(&self, i: usize) -> Option<usize> {
        Some(self.visible_at(i.checked_sub(1)?))
    }

    /// A row, or the outermost closed ancestor hiding it.
    fn visible_at(&self, mut shown: usize) -> usize {
        let mut up = self.parent(shown);
        while let Some(p) = up {
            if !self.lines[p].open {
                shown = p;
            }
            up = self.parent(p);
        }
        shown
    }

    fn last_showing(&self) -> usize {
        let mut i = 0;
        while let Some(next) = self.next_showing(i) {
            i = next;
        }
        i
    }

    /// How many showing headlines lie between two that show, `from` before `to`.
    fn rows_between(&self, from: usize, to: usize) -> usize {
        let (mut i, mut n) = (from, 0);
        while i < to {
            match self.next_showing(i) {
                Some(next) => i = next,
                None => break,
            }
            n += 1;
        }
        n
    }

    fn forward(&self, from: usize, n: usize) -> usize {
        let mut i = from;
        for _ in 0..n {
            match self.next_showing(i) {
                Some(next) => i = next,
                None => break,
            }
        }
        i
    }

    fn backward(&self, from: usize, n: usize) -> usize {
        let mut i = from;
        for _ in 0..n {
            match self.prev_showing(i) {
                Some(prev) => i = prev,
                None => break,
            }
        }
        i
    }

    /// The cursor's headline and those under it that show, each with how many
    /// levels below the cursor's headline it is.
    fn showing_under_cursor(&self) -> Vec<(usize, usize)> {
        let (base, end) = (self.lines[self.cur].level, self.subtree_end(self.cur));
        let mut out = vec![(self.cur, 0)];
        let mut at = self.cur;
        while let Some(next) = self.next_showing(at).filter(|&next| next < end) {
            out.push((next, self.lines[next].level - base));
            at = next;
        }
        out
    }

    // ---- where things are in the window ----

    /// The column a headline's text starts at.
    fn text_col(&self, i: usize) -> usize {
        let h = &self.lines[i];
        TEXT_COL
            + if h.no_indent {
                0
            } else {
                h.level * self.indent
            }
    }

    /// The window row the cursor is on.
    pub fn cursor_row(&self) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        self.rows_between(self.top, self.cur)
    }

    /// The cursor's column in the window.
    pub fn cursor_col(&self) -> usize {
        if self.lines.is_empty() {
            return self.col.saturating_sub(self.left);
        }
        let conceal = url::Conceal::of(self.text(), self.reveal);
        let display = self.text_col(self.cur) + conceal.to_display(self.pos());
        display.saturating_sub(self.left)
    }

    /// The cursor's line among those that show, from 1, and its level, from 1: what
    /// SKPlus shows as "Line n Level n". An outline without headlines has neither.
    pub fn line_and_level(&self) -> Option<(usize, usize)> {
        let h = self.lines.get(self.cur)?;
        Some((self.rows_between(0, self.cur) + 1, h.level + 1))
    }

    /// The window's rows from the top; fewer than its height where the outline ends.
    pub fn window(&self) -> Vec<Row> {
        let mut out = Vec::with_capacity(self.rows);
        let names = self.names();
        // The WikiWord at the cursor points at the headlines that begin with
        // it. Not from a note's window, which is in the outline's place.
        let aim = match self.note {
            None => self.wiki_in_text(),
            Some(_) => None,
        };
        let mut at = (!self.lines.is_empty()).then_some(self.top);
        while let Some(i) = at {
            if out.len() == self.rows {
                break;
            }
            out.push(self.row(i, &names, aim.as_deref()));
            at = self.next_showing(i);
        }
        out
    }

    fn row(&self, i: usize, names: &HashSet<&[u8]>, aim: Option<&[u8]>) -> Row {
        let h = &self.lines[i];
        let start = self.text_col(i);
        let mut cells = vec![' '; start];
        // Two columns before the text: the mark of a closed headline with something
        // under it. One column before: the mark of a note, or else of the cursor.
        let mut marks = Vec::new();
        let mut cursor_mark = None;
        let hidden: &[Headline] = if h.open {
            &[]
        } else {
            &self.lines[i + 1..self.subtree_end(i)]
        };
        if !hidden.is_empty() {
            cells[start - 2] = MARK_CLOSED;
            marks.push(start - 2);
        }
        if h.note.is_some() {
            cells[start - 1] = MARK_NOTE;
            marks.push(start - 1);
        } else if i == self.cur {
            cells[start - 1] = MARK_CURRENT;
            cursor_mark = Some(start - 1);
        }
        let conceal = url::Conceal::of(&h.text, self.reveal);
        cells.extend(conceal.display().iter().map(|&b| screen_char(b)));
        let text: String = cells.into_iter().skip(self.left).take(self.cols).collect();
        let shown = |col: usize| col.checked_sub(self.left).filter(|&col| col < self.cols);
        // A WikiWord is a link if a headline begins with it, but not where
        // it is the word that this headline begins with.
        let own = wiki::name_at(&h.text);
        let found = url::urls(&[&h.text]);
        let (mut links, mut unmade) = (Vec::new(), Vec::new());
        for (_, word) in wiki::outside_links(&[&h.text], &found) {
            if Some(&word) == own.as_ref() {
                continue;
            }
            let Some(at) = conceal.map_range(word.clone()) else {
                continue;
            };
            let Some(cols) = window_span(start + at.start..start + at.end, self.left, self.cols)
            else {
                continue;
            };
            match names.contains(&h.text[word]) {
                true => links.push(cols),
                false => unmade.push(cols),
            }
        }
        let target = own
            .filter(|name| aim == Some(&h.text[name.clone()]))
            .and_then(|name| conceal.map_range(name))
            .and_then(|name| {
                window_span(start + name.start..start + name.end, self.left, self.cols)
            });
        let urls: Vec<Range<usize>> = found
            .iter()
            .flat_map(|url| url.spans())
            .filter_map(|(_, at)| conceal.map_range(at))
            .filter_map(|at| window_span(start + at.start..start + at.end, self.left, self.cols))
            .collect();
        // In a filter's view a tag shows what the filter makes of it now,
        // and one that it does not ask about shows as any text.
        let filter = self.judging();
        let judge = filter.zip(self.clock);
        let mut tags = Vec::new();
        let all = tag::tags(&h.text);
        // The mark can be outside the visible columns.
        let done = all.iter().any(tag::Tag::is_done);
        let dimmed = done && i != self.cur && filter != Some(Filter::DoneThisWeek);
        let dim_triangle = !done
            && !hidden.is_empty()
            && hidden
                .iter()
                .filter(|child| child.level == h.level + 1)
                .all(|child| tag::tags(&child.text).iter().any(tag::Tag::is_done));
        for tag in all {
            let Some(at) = conceal.map_range(tag.at.clone()) else {
                continue;
            };
            let Some(cols) = window_span(start + at.start..start + at.end, self.left, self.cols)
            else {
                continue;
            };
            // A word inside a tag is the tag's.
            let apart = |word: &Range<usize>| word.end <= cols.start || cols.end <= word.start;
            links.retain(apart);
            unmade.retain(apart);
            let show = match judge.map(|(filter, clock)| filter.judges(tag.kind, clock)) {
                None => Some(tag::Show::Known),
                Some(tag::Verdict::Holds) => Some(tag::Show::Holds),
                Some(tag::Verdict::Fails) => Some(tag::Show::Fails),
                Some(tag::Verdict::NotAsked) if dimmed => Some(tag::Show::Plain),
                Some(tag::Verdict::NotAsked) => None,
            };
            tags.extend(show.map(|show| (cols, show)));
        }
        let asked = match (&self.replacing, self.notice) {
            (Some(run), Some(Notice::Replace)) if run.at.head == i && run.at.note.is_none() => {
                conceal
                    .map_range(run.at.at..run.at.at + self.search.replace_text.len())
                    .and_then(|at| {
                        window_span(start + at.start..start + at.end, self.left, self.cols)
                    })
            }
            _ => None,
        };
        let selected = (i == self.cur && self.note.is_none())
            .then(|| self.argument_selection())
            .flatten()
            .and_then(|range| conceal.map_range(range.start.at..range.end.at))
            .and_then(|at| window_span(start + at.start..start + at.end, self.left, self.cols));
        Row {
            text: text.trim_end().to_string(),
            current: i == self.cur,
            text_from: start.saturating_sub(self.left),
            marks: marks.into_iter().filter_map(shown).collect(),
            dim_triangle,
            cursor_mark: cursor_mark.and_then(shown),
            in_block: h.marked && self.block_shown,
            link: h
                .note
                .as_deref()
                .is_some_and(|note| !urls_in_note(note).is_empty()),
            asked,
            selected,
            links,
            unmade,
            urls,
            target,
            dimmed,
            tags,
        }
    }

    // ---- keys ----

    // Establish the identity of every part involved before changing
    // anything, including expanding dates. An empty or duplicate root
    // can make a cross-part operation look local after the fact.
    fn crosses_parts(&self, input: Input) -> bool {
        let Some(out) = self.hoists.last().filter(|out| out.parts.len() > 1) else {
            return false;
        };
        if self.read_only || self.note.is_some() || self.lines.is_empty() {
            return false;
        }
        let Input::Run(cmd) = input else {
            return false;
        };
        let part = out.part_at(self.cur);
        let outside = |i| i < self.lines.len() && out.part_at(i) != part;
        match cmd {
            Command::DeletePreviousChar if self.pos() == 0 => self.cur > 0 && outside(self.cur - 1),
            Command::DeleteWord if self.pos() >= self.text().len() => outside(self.cur + 1),
            Command::BlockTransfer => self.block().into_iter().any(outside),
            Command::BlockDelete if self.block_shown => {
                let mut parts = self
                    .lines
                    .iter()
                    .enumerate()
                    .filter(|(_, h)| h.marked)
                    .map(|(i, _)| out.part_at(i));
                parts.next().is_some_and(|first| parts.any(|p| p != first))
            }
            _ => false,
        }
    }

    /// Give the editor a key.
    pub fn key(&mut self, key: Key) -> Outcome {
        // Resolve exactly once, before any automatic edit can move the
        // cursor or change what was selected.
        let form = self.argument_form();
        let input = if self.notice.is_some() || self.prompt.is_some() {
            Input::Modal
        } else {
            self.keymap.resolve(self.view(), form, self.prefix, key)
        };
        // Asking about a key or the exit shortcut must not break a run of
        // typing, expand a date or reset find.
        if let Input::Run(cmd @ (Command::ExitHint | Command::Tell)) = input {
            self.prefix = None;
            return self.execute(cmd, form);
        }
        let movement = match input {
            Input::Run(cmd @ (Command::MoveUp | Command::MoveDown))
                if !self.read_only && self.note.is_none() && !self.lines.is_empty() =>
            {
                self.sibling_move(cmd)
            }
            _ => None,
        };
        if self.crosses_parts(input)
            || movement.is_some_and(|(to, count)| {
                self.hoists.last().is_some_and(|out| {
                    out.part_at(self.cur.min(to)) != out.part_at(self.cur.max(to) + count - 1)
                })
            })
        {
            self.prefix = None;
            return Outcome::AcrossParts;
        }
        let policy = input.date_policy(form);
        let here = (policy != DatePolicy::Keep)
            .then(|| self.word_here())
            .flatten();
        let was = (!self.lines.is_empty()).then(|| self.pos());
        if let Some(word) = here.filter(|_| policy == DatePolicy::Before) {
            self.date_step(word, None);
        }
        // A prefix alone has no undo boundary. Its completion may be Tell.
        let done = if matches!(input, Input::Prefix(_)) {
            self.prefix = Some(key);
            Outcome::Prefix
        } else {
            // Replace answers can edit text in several parts, but never
            // move, insert or remove a headline.
            let edit = if let Some((to, count)) = movement {
                Edit::Move {
                    from: self.whole(self.cur),
                    to: self.whole(to),
                    count,
                }
            } else if self.notice == Some(Notice::Replace) {
                Edit::InPlace
            } else {
                Edit::Splice
            };
            self.edit_step(edit, |ed| ed.do_key(key, input, form))
        };
        if let Some(word) = here.filter(|_| policy == DatePolicy::OnLeaving) {
            if self.word_here() != Some(word) {
                self.date_step(word, was);
            }
        }
        // A command that reached from one hoisted part into another was
        // taken back.
        match self.refused.take() {
            Some(Refused::Across) => Outcome::AcrossParts,
            Some(Refused::Top) => Outcome::PartsFirst,
            None => done,
        }
    }

    /// Whatever else changes the outline is done through here: a paste, the
    /// time and date, a headline brought back. What it did to the headlines
    /// is one change for `a-bksp` to take back (`keep`), as a key's is.
    ///
    /// While a note's window has the keys, what they change is the note's own
    /// to take back, key by key. For the outline all of that is one change,
    /// made when the window closes or when something else is done.
    fn step<T>(&mut self, act: impl FnOnce(&mut Editor) -> T) -> T {
        self.expand_before_edit();
        self.one_step(act)
    }

    fn expand_before_edit(&mut self) {
        if let Some(word) = self.word_here().filter(|_| self.argument.is_none()) {
            self.date_step(word, None);
        }
    }

    /// For a log of the keys (`OTLED_KEYLOG`): where the typing is. None
    /// in a note's window, and in an outline without headlines.
    pub fn typing(&self) -> Option<Typing<'_>> {
        if self.lines.is_empty() || self.note.is_some() {
            return None;
        }
        let text = self.text();
        let word = self.word_here();
        Some(Typing {
            text,
            pos: self.pos(),
            word: word.and_then(|word| text.get(word.at..Self::word_end(text, word.at))),
        })
    }

    /// Whether a tag's word can begin at a place in a text: an `@` there, at
    /// the text's start or behind what a word can begin behind.
    fn begins(text: &[u8], at: usize) -> bool {
        text.get(at) == Some(&b'@') && (at == 0 || tag::opens(text[at - 1]))
    }

    /// Where the word ends that begins with the `@` at `at`: behind its
    /// sign, if it has one (`@<`), and behind what follows from there up to
    /// the first character that ends a word.
    fn word_end(text: &[u8], at: usize) -> usize {
        let sign = text.get(at + 1).is_some_and(|&b| tag::qualifies(b as char));
        let from = (at + 1 + usize::from(sign)).min(text.len());
        from + text[from..]
            .iter()
            .take_while(|&&b| !tag::closes(b))
            .count()
    }

    /// The word behind an `@` that the cursor is at, in its headline's text:
    /// it is in the word, or right behind it. Not while a box or a note's
    /// window has the keys.
    fn word_here(&self) -> Option<WordAt> {
        let quiet = self.notice.is_none() && self.prompt.is_none() && self.note.is_none();
        if !quiet || self.lines.is_empty() {
            return None;
        }
        self.word_at(self.pos())
    }

    fn word_at(&self, pos: usize) -> Option<WordAt> {
        let text = self.text();
        // The nearest `@` before the cursor that can begin a word; the
        // cursor is at its word if nothing between them ends a word.
        let at = (0..pos.min(text.len()))
            .rev()
            .find(|&at| Self::begins(text, at))?;
        (pos <= Self::word_end(text, at)).then_some(WordAt { head: self.cur, at })
    }

    /// The cursor has left a word behind an `@`, or something else is done
    /// with the cursor at it: the word becomes the date that it stands for,
    /// `@wed` the dated tag of the next Wednesday, as a change of its own
    /// for `a-bksp` to take back. The cursor stays behind what it was
    /// behind. A word that stands for no date stays, and so does one in a
    /// headline without room for the date (`date_unfit`).
    ///
    /// `from` is where the cursor was at the word, if a key has taken it
    /// out since: `a-bksp` puts it back there with the word, so that the
    /// word is not left as it was typed, but becomes its date again when
    /// the cursor leaves it.
    fn date_step(&mut self, word: WordAt, from: Option<usize>) {
        if self.read_only {
            return;
        }
        let Some(date) = self.date_of(&word) else {
            return;
        };
        let (start, end) = (word.at, Self::word_end(self.text(), word.at));
        if self.text().len() - (end - start) + date.len() > self.lines[self.cur].limit() {
            self.unfit = true;
            return;
        }
        let pos = self.pos();
        if let Some(from) = from {
            self.set_pos(from);
        }
        self.one_step(|ed| {
            let is = date.len();
            ed.change(|text| {
                text.splice(start..end, date);
            });
            // A cursor that was in the word is in the date, or behind it.
            ed.set_pos(match pos {
                _ if pos >= end => pos - end + start + is,
                _ => pos.min(start + is),
            });
        });
    }

    /// The dated tag that a word behind an `@` is to become
    /// (`tag::typed_tag`), if it is in the cursor's headline and stands for
    /// a date.
    fn date_of(&self, word: &WordAt) -> Option<Vec<u8>> {
        let clock = self.clock?;
        if self.lines.is_empty() || self.note.is_some() || self.cur != word.head {
            return None;
        }
        let text = self.text();
        if !Self::begins(text, word.at) {
            return None;
        }
        let typed = text.get(word.at + 1..Self::word_end(text, word.at))?;
        Some(tag::typed_tag(typed, clock.today())?.into_bytes())
    }

    /// What there is to say, at this moment, of the time tag that the cursor
    /// is on in its headline's text (`tag::describe`): for the status line.
    /// Nothing while a note's window is open, and nothing without a clock.
    pub fn tag_at_cursor(&self) -> Option<String> {
        let clock = self.clock?;
        if self.note.is_some() || self.lines.is_empty() {
            return None;
        }
        let tags = tag::tags(self.text());
        let done = tags.iter().any(tag::Tag::is_done);
        let on = tags.iter().find(|tag| tag.at.contains(&self.pos()))?;
        Some(tag::describe(on.kind, done, clock))
    }

    /// `a-x`: mark the cursor's headline done, with the tag `@!` and today's
    /// date at the end of its text (`@!261209`), or, if it has a done tag,
    /// take that away. A headline without room for the tag gets none.
    fn mark_done(&mut self) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        let Some(clock) = self.clock else {
            return Outcome::Done;
        };
        if self.lines.is_empty() {
            return Outcome::Done;
        }
        let text = self.text();
        let done: Vec<Range<usize>> = tag::tags(text)
            .into_iter()
            .filter(tag::Tag::is_done)
            .map(|tag| tag.at)
            .collect();
        if done.is_empty() {
            let mut add = tag::done(clock.today()).into_bytes();
            if !text.is_empty() {
                add.insert(0, b' ');
            }
            if text.len() + add.len() > MAX_HEADLINE_CHARS {
                return Outcome::Full;
            }
            self.change(|text| text.extend(add));
        } else {
            // Each goes with the space before it, or the one behind it at
            // the text's start.
            let mut pos = self.pos();
            for at in done.into_iter().rev() {
                let text = self.text();
                let gone = match at.start {
                    0 if text.get(at.end) == Some(&b' ') => 0..at.end + 1,
                    0 => at,
                    start if text[start - 1] == b' ' => start - 1..at.end,
                    _ => at,
                };
                if pos >= gone.end {
                    pos -= gone.len();
                } else if pos > gone.start {
                    pos = gone.start;
                }
                self.change(|text| {
                    text.drain(gone);
                });
            }
            self.set_pos(pos);
        }
        Outcome::Done
    }

    /// One step: what `act` does to the headlines is one change (`step`).
    fn one_step<T>(&mut self, act: impl FnOnce(&mut Editor) -> T) -> T {
        self.edit_step(Edit::Splice, act)
    }

    fn edit_step<T>(&mut self, edit: Edit, act: impl FnOnce(&mut Editor) -> T) -> T {
        let in_note = self.note.is_some()
            && self.notice.is_none()
            && matches!(self.prompt, None | Some(Prompt::Link { .. }));
        let visit = self.note_visit;
        if !in_note {
            self.keep(Edit::Splice);
        }
        self.history.key();
        self.refused = None;
        let structure = (edit == Edit::Splice).then(|| (self.made, self.before()));
        let done = act(self);
        if let Some((made, before)) = structure {
            self.follow_parts(made, before);
        }
        // All changes to the cursor or the current title pass here,
        // including note switches, selection edits and modal answers.
        self.keep_last_column_clear();
        if !(in_note && self.note.is_some() && self.note_visit == visit) {
            let closing = in_note && self.note.is_none();
            let continuation = self.search.resume;
            self.keep(edit);
            // Esc after an edited visit sets a fresh find continuation.
            if closing {
                self.search.resume = continuation;
            }
        }
        done
    }

    /// What is in sight before a command, if the innermost hoist has several
    /// parts (`follow_parts`).
    fn before(&self) -> Option<Before> {
        let several = self.hoists.last().is_some_and(|out| out.parts.len() > 1);
        several.then(|| Before {
            lines: self.lines.clone(),
            cur: self.cur,
            top: self.top,
            col: self.col,
            left: self.left,
            previous: self.previous,
            search: self.search.clone(),
            note: self.note.clone(),
            note_visit: self.note_visit,
            changed: self.changed,
        })
    }

    /// If the headlines are not what they were when this last looked, that is
    /// a change, and it is kept: from the first headline that differs to the
    /// last, as they were and as they are, with the cursor's place before and
    /// after. Headlines that were only opened, closed or marked have not
    /// changed.
    fn keep(&mut self, edit: Edit) {
        // The whole outline, with the cursor's place in it: a change made
        // while a headline is hoisted is a change to the outline like any.
        let cursor = self.history_cursor();
        let from = std::mem::replace(&mut self.kept_cursor, cursor);
        let now = self.headlines();
        let moving = matches!(edit, Edit::Move { .. });
        if !moving
            && now.len() == self.kept.len()
            && now
                .iter()
                .zip(&self.kept)
                .all(|(a, b)| a.same_item(b) && a == b)
        {
            return;
        }
        let mut now = now.into_owned();
        // The open note owns its undo stack until it closes. Keep it even
        // when opening the branch to reveal a match was the only change.
        if let Some(note) = &self.note {
            now[cursor.0].note_history = note.history_snapshot();
        }
        let was = std::mem::replace(&mut self.kept, now);
        let same = was.len() == self.kept.len()
            && was
                .iter()
                .zip(&self.kept)
                .all(|(was, now)| was.same_item(now) && was.is(now));
        if moving || !same {
            self.search.resume = None;
            self.jumps.follow(edit, &was, &self.kept);
            let again = self
                .history
                .record_edit(edit, was, from, &self.kept, cursor);
            if again {
                // The change that was to be put back next, made by hand (a
                // date made again of its word): as if it had been put back.
                self.changed = self.differs_from_save();
            }
        }
    }

    fn history_cursor(&self) -> (usize, usize) {
        if self.lines.is_empty() {
            (0, 0)
        } else {
            (self.whole(self.cur), self.pos())
        }
    }

    /// `a-bksp`: take back the latest change to the outline. The cursor goes
    /// where it was before that change. SKPlus has *Delete Undo Headline*
    /// (`c-q l`) alone, which puts back the text of the cursor's headline;
    /// that is not here.
    fn undo(&mut self) -> Outcome {
        self.on_whole(true, |ed| match ed.history.take_back(&mut ed.lines) {
            Some(put) => (ed.after_put(put), put.edit),
            None => (Outcome::NothingToUndo, Edit::Splice),
        })
    }

    /// `as-bksp`: make again the change that `a-bksp` took back last. The
    /// cursor goes where it was after that change.
    fn redo(&mut self) -> Outcome {
        self.on_whole(true, |ed| match ed.history.put_back(&mut ed.lines) {
            Some(put) => (ed.after_put(put), put.edit),
            None => (Outcome::NothingToRedo, Edit::Splice),
        })
    }

    // ---- hoisting ----

    /// Where a place among the headlines that the hoist `depth` has in sight
    /// is in the whole outline: `at` counts from the first of them, and is
    /// in their part `k` or at its edge.
    fn place(&self, depth: usize, mut k: usize, mut at: usize) -> usize {
        for out in self.hoists[..=depth].iter().rev() {
            at += out.before(k);
            k = out.parts[k].of;
        }
        at
    }

    /// The place in the whole outline of the headline at `i` of those in
    /// sight.
    fn whole(&self, i: usize) -> usize {
        match self.hoists.last() {
            Some(out) => self.place(self.hoists.len() - 1, out.part_at(i), i),
            None => i,
        }
    }

    /// Where a headline of the whole outline is among those in sight, if it
    /// is one of them.
    fn in_view(&self, at: usize) -> Option<usize> {
        self.hoists.iter().try_fold(at, |at, out| out.inside(at))
    }

    /// How many of the headlines in sight are before a place in the whole
    /// outline.
    fn view_place(&self, at: usize) -> usize {
        self.hoists.iter().fold(at, |at, out| out.seen_before(at))
    }

    /// The `len` headlines in sight from `start` on, which is at least one,
    /// as a part to hoist.
    fn span(&self, start: usize, len: usize) -> Span {
        Span {
            start,
            len,
            was: len,
            level: self.lines[start].level,
            of: self.hoists.last().map_or(0, |out| out.part_at(start)),
        }
    }

    /// `a-[`: hoist the cursor's headline. It and those under it are the
    /// whole outline until `a-]`: the headline is on the top level, at the
    /// window's top, and nothing else shows. Every command works on these
    /// alone, a search too. What is made beside the hoisted headline shows
    /// with it, and is beside it afterwards. A headline can be hoisted inside
    /// a hoist. Nothing of this is in the file, which holds the whole outline
    /// whenever it is saved. SKPlus has no such command.
    fn hoist(&mut self) -> Outcome {
        let end = match self.lines.is_empty() {
            true => 0,
            false => self.subtree_end(self.cur),
        };
        if self.cur == 0 && end == self.lines.len() {
            return Outcome::NothingToHoist;
        }
        let top = self.top;
        self.enter(&[self.span(self.cur, end - self.cur)]);
        self.top = 0;
        if let Some(out) = self.hoists.last_mut() {
            out.top = top;
        }
        Outcome::Done
    }

    /// `c-k [`: hoist the marked block. Each of its headlines that is under
    /// no other one of it is in sight with all that is under it, marked or
    /// not, on the top level, and nothing else shows: the parts of this
    /// hoist, one after the other as the outline has them. They are the
    /// outline's own headlines, so what is changed here is changed there.
    ///
    /// Inside one part every command works as it does anywhere, and what it
    /// makes is at that part's place in the outline afterwards. Replace All
    /// can edit text in several parts. A structural edit that would reach
    /// from one part into another, or take a part's first
    /// headline off the top level, is taken back (`follow_parts`), since the
    /// outline has no one place for what it made. `a-]` leaves, and `a-[`
    /// hoists one headline further. SKPlus has no such command.
    fn hoist_block(&mut self) -> Outcome {
        let mut spans = Vec::new();
        let mut at = (self.block_shown && !self.lines.is_empty()).then_some(0);
        while let Some(i) = at {
            at = self.next_showing(i);
            if self.lines[i].marked {
                // What follows a headline and all under it shows too.
                let end = self.subtree_end(i);
                spans.push(self.span(i, end - i));
                at = (end < self.lines.len()).then_some(end);
            }
        }
        if spans.is_empty() {
            return Outcome::NoBlock;
        }
        if spans.iter().map(|s| s.len).sum::<usize>() == self.lines.len() {
            return Outcome::BlockIsAll;
        }
        let top = self.top;
        self.enter(&spans);
        self.top = 0;
        self.keep_last_row_clear();
        if let Some(out) = self.hoists.last_mut() {
            out.top = top;
        }
        Outcome::Done
    }

    /// `a-]`: leave the hoist. The outline is whole again, or is what was
    /// hoisted before this, with the cursor on the headline it is on. The
    /// window is where it was when the hoist was made, so that hoisting and
    /// leaving moves nothing; if the cursor would not show there, the window
    /// moves as little as it takes.
    fn unhoist(&mut self) -> Outcome {
        let Some(top) = self.hoists.last().map(Outside::top_now) else {
            return Outcome::NotHoisted;
        };
        self.leave();
        self.back_outside(top);
        Outcome::Done
    }

    /// A hoist was left: the cursor's headline shows, and the window is
    /// where it was when the hoist was made, at `top`, as far as the cursor
    /// shows there. A headline of a filter's view can be one that the
    /// outline around it hides, inside a closed headline: what hides the
    /// cursor's is opened.
    fn back_outside(&mut self, top: usize) {
        if !self.lines.is_empty() {
            self.show_cursor();
            // Nothing that waited has changed, so the headline is there; the
            // window starts on one that shows.
            self.top = self.visible_at(top.min(self.cur));
        }
        self.keep_last_row_clear();
    }

    /// What hides the cursor's headline is opened.
    fn show_cursor(&mut self) {
        let mut up = self.parent(self.cur);
        while let Some(p) = up {
            self.lines[p].open = true;
            up = self.parent(p);
        }
    }

    /// Run a filter, as `a-f` asks once one is picked from its list: the
    /// headlines that it finds are hoisted, each with all that is under it,
    /// as `c-k [` hoists the marked block's (`hoist_block`), and nothing is
    /// marked. It looks at every headline in sight, in closed headlines too,
    /// and a headline that it finds under another that it finds is in that
    /// one's part. From inside a filter's view the new view takes that one's
    /// place. If it finds none there is no view (`Outcome::NothingFor`). The
    /// cursor stays on its headline if that is found, or under one that is;
    /// else it goes to the first found, and from a view that this replaces to
    /// the next one found after its place. Not without a clock (`set_clock`).
    pub fn filter(&mut self, filter: Filter) -> Outcome {
        self.step(|ed| ed.do_filter(filter))
    }

    fn do_filter(&mut self, filter: Filter) -> Outcome {
        let Some(clock) = self.clock else {
            return Outcome::Done;
        };
        if self.notice.is_some() || self.prompt.is_some() || self.note.is_some() {
            return Outcome::Done;
        }
        self.last_filter = Some(filter);
        self.prefix = None;
        // The window that `a-]` is to give back: this one, or the one that
        // the view had kept which this replaces.
        let replaced = self.hoists.last().filter(|out| out.filter.is_some());
        let (top, replaces) = match replaced.map(Outside::top_now) {
            Some(top) => (top, true),
            None => (self.top, false),
        };
        if replaces {
            self.leave();
        }
        let mut spans = Vec::new();
        let mut at = 0;
        while at < self.lines.len() {
            if filter.finds(&self.lines[at].text, clock) {
                let end = self.subtree_end(at);
                spans.push(self.span(at, end - at));
                at = end;
            } else {
                at += 1;
            }
        }
        let Some(last) = spans.last() else {
            if replaces {
                self.back_outside(top);
            }
            return Outcome::NothingFor(filter);
        };
        let found = |s: &Span| (s.start..s.start + s.len).contains(&self.cur);
        if replaces && !spans.iter().any(found) {
            let next = spans.iter().find(|s| s.start > self.cur).unwrap_or(last);
            self.cur = next.start;
            self.col = self.text_col(self.cur);
        }
        self.enter(&spans);
        if let Some(out) = self.hoists.last_mut() {
            out.top = top;
            out.filter = Some(filter);
        }
        self.show_cursor();
        self.top = 0;
        self.keep_last_row_clear();
        Outcome::Done
    }

    /// `a-r`: the filter again, whose view this is, or else the one that ran
    /// last. The view has what the filter found when it ran, and what was
    /// changed since stays in it until this.
    fn filter_again(&mut self) -> Outcome {
        match self.hoisted_by().or(self.last_filter) {
            Some(filter) => self.do_filter(filter),
            None => Outcome::NoFilter,
        }
    }

    /// The filter whose view the headlines in sight are in: the innermost
    /// hoist that is one. Its verdict is the color of a tag (`Row::tags`).
    fn judging(&self) -> Option<Filter> {
        self.hoists.iter().rev().find_map(|out| out.filter)
    }

    /// The headlines of `spans`, which are in the outline's order and apart,
    /// are all that the commands have from now on, the first of each on the
    /// top level; the others wait outside. The cursor, the window and the
    /// places that are remembered stay on their headlines, as far as these
    /// are among them.
    fn enter(&mut self, spans: &[Span]) {
        let in_text = match self.lines.is_empty() {
            true => 0,
            false => self.col - self.text_col(self.cur),
        };
        let mut all = std::mem::take(&mut self.lines).into_iter();
        let mut gaps = Vec::with_capacity(spans.len() + 1);
        let mut parts = Vec::with_capacity(spans.len());
        let mut at = 0;
        for span in spans {
            gaps.push(all.by_ref().take(span.start - at).collect::<Vec<_>>());
            let own = all.by_ref().take(span.len).map(|mut h| {
                debug_assert!(h.level >= span.level);
                h.level = h.level.saturating_sub(span.level);
                h
            });
            self.lines.extend(own);
            parts.push(Part {
                len: span.len,
                was: span.was,
                level: span.level,
                of: span.of,
            });
            at = span.start + span.len;
        }
        gaps.push(all.collect());
        let top = spans.first().map_or(0, |span| span.start);
        let filter = None;
        self.hoists.push(Outside {
            gaps,
            parts,
            former: HashMap::new(),
            top,
            filter,
        });
        self.made += 1;
        let inside = |i: usize| -> Option<usize> {
            let mut seen = 0;
            for span in spans {
                if (span.start..span.start + span.len).contains(&i) {
                    return Some(seen + i - span.start);
                }
                seen += span.len;
            }
            None
        };
        self.cur = inside(self.cur).unwrap_or(0);
        self.top = inside(self.top).unwrap_or(0);
        self.previous = self.previous.and_then(inside);
        if self.lines.is_empty() {
            self.col = 0;
            return;
        }
        self.set_pos(in_text);
    }

    /// The headlines that waited outside the innermost hoist are back around
    /// those the commands had, and between them.
    fn leave(&mut self) {
        let Some(out) = self.hoists.pop() else {
            return;
        };
        self.made += 1;
        let in_text = match self.lines.is_empty() {
            true => 0,
            false => self.col - self.text_col(self.cur),
        };
        let at = |i: usize| i + out.before(out.part_at(i));
        self.cur = at(self.cur);
        self.top = at(self.top);
        self.previous = self.previous.map(at);
        let Outside {
            gaps,
            parts,
            filter,
            ..
        } = out;
        self.lines = put_around(&parts, gaps, std::mem::take(&mut self.lines));
        // A filter may have started inside a closed branch. A link can
        // leave it without opening that branch again.
        if filter.is_some() {
            self.top = self.visible_at(self.top);
        }
        self.set_pos(in_text);
    }

    /// After a command that can change the structure, adjust the lengths
    /// of the hoisted parts. Replace answers skip this check because they
    /// preserve the order, number and levels of all headlines.
    /// `before` is what was in sight before the command, if the innermost hoist
    /// has several parts: then what the command changed has to be in one of
    /// them, and that part's first headline on the top level still. If not,
    /// the command is taken back, and `key` says why (`Refused`).
    ///
    /// The headlines that changed are told by comparing, as the undo tells
    /// them. Identity distinguishes equal neighbors. New headlines at
    /// the edge of two parts, are the part's that the cursor was in; those
    /// that came behind all that is in sight are the last part's.
    fn follow_parts(&mut self, made: usize, before: Option<Before>) {
        if made != self.made {
            // The command left a hoist or made one: the parts are as long
            // as they were found.
            return;
        }
        let Some(out) = self.hoists.last() else {
            return;
        };
        let had: usize = out.parts.iter().map(|part| part.len).sum();
        let (mut k, by) = match before {
            None => (0, self.lines.len() as isize - had as isize),
            Some(before) => match self.part_changed(out, &before) {
                Ok(Some(changed)) => changed,
                Ok(None) => return,
                Err(why) => {
                    self.refused = Some(why);
                    self.put_back(before);
                    return;
                }
            },
        };
        if by == 0 {
            return;
        }
        // The part, and each part that it lies in.
        for depth in (0..self.hoists.len()).rev() {
            let out = &self.hoists[depth];
            if by < 0 {
                let start = out.starts().nth(k).expect("the affected part");
                let id = self.kept[self.place(depth, k, start)].id;
                self.hoists[depth].former.insert(id, k);
            }
            let part = &mut self.hoists[depth].parts[k];
            part.len = part.len.saturating_add_signed(by);
            k = part.of;
        }
    }

    /// Which part of the innermost hoist a command changed, and by how many
    /// headlines it is longer now; `None` if no headline changed.
    fn part_changed(
        &self,
        out: &Outside,
        before: &Before,
    ) -> Result<Option<(usize, isize)>, Refused> {
        let (was, now) = (&before.lines, &self.lines);
        let (first, gone, came) = Edit::Splice.bounds(was, now, Headline::is);
        if first == gone && first == came {
            return Ok(None);
        }
        let parts = out.starts().zip(&out.parts);
        let parts: Vec<(usize, usize)> = parts
            .map(|(start, part)| (start, start + part.len))
            .collect();
        let part = if first < gone {
            parts
                .iter()
                .position(|&(start, end)| start <= first && gone <= end)
        } else if was.is_empty() {
            Some(0)
        } else {
            let cursor = out.part_at(before.cur);
            let (start, end) = parts[cursor];
            let has_any = |&(start, end): &(usize, usize)| start < end;
            match start <= first && first <= end {
                true => Some(cursor),
                // Behind all that is in sight, or before it: the last
                // part's that has a headline, or the first's.
                false if first == was.len() => parts.iter().rposition(has_any),
                false if first == 0 => parts.iter().position(has_any),
                false => parts
                    .iter()
                    .position(|&(start, end)| start < first && first < end),
            }
        };
        let Some(k) = part else {
            return Err(Refused::Across);
        };
        let (start, end) = parts[k];
        let left = end + came - gone;
        if left > start && now[start].level != 0 {
            return Err(Refused::Top);
        }
        Ok(Some((k, came as isize - gone as isize)))
    }

    /// A command that must not stand is taken back: the headlines in sight,
    /// the cursor and the window are what they were before it.
    fn put_back(&mut self, before: Before) {
        self.lines = before.lines;
        self.cur = before.cur;
        self.top = before.top;
        self.col = before.col;
        self.left = before.left;
        self.previous = before.previous;
        self.search = before.search;
        self.note = before.note;
        self.note_visit = before.note_visit;
        self.changed = before.changed;
        // A refused change ends its question at the original cursor.
        self.replacing = None;
        self.notice = None;
        self.prompt = None;
    }

    /// What needs the whole outline is done with it: taking a change back,
    /// putting one back, bringing back a headline that a save took away. The
    /// hoists are left for it, and entered again as far as it left them
    /// standing. Each must contain the cursor and every changed headline.
    /// A structural change must fit in a single part. Text replacements
    /// can belong to several parts.
    ///
    /// Headlines that came right after a part's last, with nothing going,
    /// are in the part if they are under its first headline. On its level
    /// they are beside it: in the part only with `beside`, which is for a
    /// change put back, since a headline can be made there while hoisted.
    /// Undo and redo can also restore an empty part or a former first
    /// headline. Recovery outside a live part leaves the hoist.
    fn on_whole<T>(&mut self, beside: bool, act: impl FnOnce(&mut Editor) -> (T, Edit)) -> T {
        if self.hoists.is_empty() {
            return act(self).0;
        }
        // Where each hoist's parts are in the whole outline.
        let mut hoists = Vec::new();
        for depth in 0..self.hoists.len() {
            let out = &self.hoists[depth];
            let parts = out.starts().zip(&out.parts).enumerate();
            let parts = parts.map(|(k, (start, part))| {
                let start = self.place(depth, k, start);
                (start, start + part.len, part.clone())
            });
            let parts = parts.collect::<Vec<_>>();
            let out = &mut self.hoists[depth];
            hoists.push((parts, out.top, out.filter, std::mem::take(&mut out.former)));
        }
        while !self.hoists.is_empty() {
            self.leave();
        }
        let was = self.lines.clone();
        let (done, edit) = act(self);

        // What changed: from the first headline that differs to the last.
        let now = &self.lines;
        let (first, gone, came) = edit.bounds(&was, now, Headline::is);
        let nothing = first == gone && first == came;
        // The whole outline is `self.lines` until the first hoist is entered
        // again; the cursor's place in it then.
        let whole = self.lines.clone();
        let cursor = self.cur;
        let level = |i: usize| whole[i].level;
        for (parts, top, filter, mut former) in hoists {
            let (several, count) = (parts.len() > 1, parts.len());
            // A replacement may touch several disjoint parts. Keep this
            // hoist only if every changed headline belongs to it. A later
            // hoist can exclude a match even when both endpoints are in it.
            if edit == Edit::InPlace {
                let mut ranges = parts.iter().peekable();
                let inside = (first..gone).filter(|&i| !was[i].is(&whole[i])).all(|i| {
                    while ranges.peek().is_some_and(|(_, end, _)| *end <= i) {
                        ranges.next();
                    }
                    ranges.peek().is_some_and(|(start, _, _)| *start <= i)
                });
                if !inside {
                    break;
                }
            }
            // With the structure intact, all the parts keep their bounds.
            let fixed = nothing || edit == Edit::InPlace;
            let mut held = fixed;
            let mut spans = Vec::with_capacity(count);
            let restoring = if first == gone && came > first {
                former
                    .remove(&whole[first].id)
                    .filter(|&k| parts[k].0 == first)
            } else {
                None
            };
            for (k, (start, end, part)) in parts.into_iter().enumerate() {
                if !fixed && first < gone && start == first && start < end {
                    former.insert(was[first].id, k);
                }
                // The part with what came in it, and the part behind what
                // came and went.
                let grown = || (start, end + came - gone);
                let after = || (start + came - gone, end + came - gone);
                let now = if fixed {
                    Some((start, end))
                } else if first < gone {
                    // Headlines went, or changed.
                    if gone <= start {
                        Some(after())
                    } else if end <= first {
                        Some((start, end))
                    } else if start <= first && gone <= end {
                        held = true;
                        Some(grown())
                    } else {
                        None
                    }
                } else if end == first && restoring.is_some_and(|owner| k < owner) {
                    // The insertion belongs to a later part at this boundary.
                    Some((start, end))
                } else if first < start || first == start && held {
                    // Headlines came, and none went: before this part.
                    Some(after())
                } else if first > end {
                    Some((start, end))
                } else if start < first && first < end {
                    held = true;
                    Some(grown())
                } else if start < first {
                    // Right after the part's last.
                    let under = whole[first..came].iter().all(|h| h.level > level(start));
                    held = beside || under;
                    Some(if held { grown() } else { (start, end) })
                } else if beside
                    && (restoring == Some(k)
                        || several && (start == end || level(first) == level(came)))
                {
                    // Where a part was that has no headline left, or right
                    // before a part's first, as its new first.
                    held = true;
                    Some(grown())
                } else {
                    None
                };
                let Some((start, end)) = now else {
                    break;
                };
                spans.push((start, end, part));
            }
            // Each part is still a headline with what is under or beside it.
            let stands = |&(start, end, _): &(usize, usize, Part)| {
                start == end && several
                    || start < end
                        && end <= whole.len()
                        && whole[start..end].iter().all(|h| h.level >= level(start))
                        && whole.get(end).is_none_or(|h| h.level <= level(start))
            };
            let has_cursor =
                |&(start, end, _): &(usize, usize, Part)| (start..end).contains(&cursor);
            let all = spans.len() == count && spans.iter().all(stands);
            if !held || !all || !spans.iter().any(has_cursor) {
                break;
            }
            let spans: Vec<Span> = spans
                .into_iter()
                .map(|(start, end, part)| {
                    let at = self.view_place(start);
                    Span {
                        start: at,
                        len: end - start,
                        was: part.was,
                        // A part without a headline keeps the level it had.
                        level: match start < end {
                            true => self.lines.get(at).map_or(part.level, |h| h.level),
                            false => part.level,
                        },
                        of: part.of,
                    }
                })
                .collect();
            self.enter(&spans);
            // Nothing that waits has changed, so the window that `a-]` is
            // to give back is the one it was.
            if let Some(out) = self.hoists.last_mut() {
                out.top = top;
                out.filter = filter;
                out.former = former;
            }
        }
        if !self.hoists.is_empty() {
            // The window starts on a headline that shows, and has the cursor.
            self.top = self.visible_at(self.top.min(self.cur));
            self.keep_last_row_clear();
        }
        done
    }

    /// Headlines have given way to those that were there before a change, or
    /// after it. A move preserves subsequent folds and marks. The cursor
    /// goes to its place, on a headline that shows: what
    /// hides it is opened. The dot is on unless the outline is now what the
    /// file holds.
    fn after_put(&mut self, put: Put) -> Outcome {
        let Put { edit, at, cursor } = put;
        self.changed = self.differs_from_save();
        // A block can move or remove several disjoint ranges at once.
        // Keep the previous position and top row on surviving headlines.
        let moved = |i: usize| {
            let was = self.kept.get(i)?;
            self.lines.iter().position(|h| h.same_item(was))
        };
        self.previous = self.previous.and_then(moved);
        if self.lines.is_empty() {
            (self.cur, self.top, self.col, self.left) = (0, 0, 0, 0);
        } else {
            let last = self.lines.len() - 1;
            let cur = cursor.0.min(last);
            let top = moved(self.top).unwrap_or(at).min(last);
            let mut up = self.parent(cur);
            while let Some(p) = up {
                self.lines[p].open = true;
                up = self.parent(p);
            }
            self.cur = cur;
            self.set_pos(cursor.1);
            // The window starts on a headline that shows, and has the cursor.
            self.top = self.visible_at(top);
            self.keep_last_row_clear();
        }
        self.jumps.follow(edit, &self.kept, &self.lines);
        self.kept.clone_from(&self.lines);
        self.kept_cursor = self.history_cursor();
        Outcome::Done
    }

    fn do_key(&mut self, key: Key, input: Input, form: Form) -> Outcome {
        // Keep the note's continuation while entering a search or changing
        // Search Options.
        let held = self.note.is_some() || self.prompt.is_some();
        let outcome = self.take_key(key, input, form);
        if !held
            && !matches!(
                input,
                Input::Run(Command::Import | Command::Insert | Command::MoveUnderRoot)
            )
            && !matches!(
                outcome,
                Outcome::Find { found: false, .. } | Outcome::ClipText
            )
            && self.prompt.is_none()
            && self.argument.is_none()
        {
            self.search.resume = None;
        }
        outcome
    }

    fn take_key(&mut self, key: Key, input: Input, form: Form) -> Outcome {
        if let Some(notice) = self.notice.take() {
            return self.answer(notice, key);
        }
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        self.prefix = None;
        // A failed or canceled exit also leaves note undo grouping intact.
        if let Some(note) = self
            .note
            .as_mut()
            .filter(|_| input != Input::Run(Command::Exit))
        {
            note.end_typing();
        }
        match input {
            Input::Modal | Input::Prefix(_) => unreachable!("handled before dispatch"),
            Input::Run(command) => self.execute(command, form),
            Input::Ignore => Outcome::Done,
            Input::Cancel => {
                self.finish_argument();
                Outcome::Done
            }
            Input::Field => self.edit_argument(key),
            Input::Invalid(cmd) => Self::invalid_argument(cmd, form),
            Input::Unknown if form != Form::NoArg => Outcome::BadArgument,
            Input::Unknown => Outcome::Unknown(key),
            Input::Type(_) if self.note.is_some() => self.note_edit(input),
            Input::Type(c) => self.type_char(c),
        }
    }

    /// Both immediate and argument-taking commands arrive here. Only the
    /// keymap knows which keystrokes (or sequences) select them.
    fn execute(&mut self, command: Command, form: Form) -> Outcome {
        use Command::*;
        match command {
            ExitHint => Outcome::ExitHint,
            Exit => Outcome::Leave,
            Save => {
                self.finish_argument();
                Outcome::Save
            }
            Abandon => Outcome::Abandon,
            Help => Outcome::Help,
            Tell => Outcome::Tell,
            Lost => Outcome::Lost,
            WriteBlock => self.write_asks(),
            Date => Outcome::Date,
            MarkDone => self.mark_done(),
            Filters => Outcome::Filters,
            FilterAgain => self.filter_again(),
            Hoist => self.hoist(),
            HoistBlock => self.hoist_block(),
            Unhoist => self.unhoist(),
            Back => self.go_back(),
            Forward => self.go_forward(),
            Arg | LastText => self.begin_argument(command == LastText),
            ClipText if self.argument_count() < 2 => Outcome::ClipText,
            ClipText => Outcome::BadArgument,
            FindForward => self.find_direction(Direction::Forward),
            FindBackward => self.find_direction(Direction::Backward),
            MoveUnderRoot => self.choose_root(form == Form::NullArg),
            OpenOutline if form == Form::NoArg => Outcome::OpenOutline(None),
            OpenTarget if form == Form::NoArg => Outcome::OpenTarget(None),
            OpenTarget | OpenOutline => self.follow_argument(command == OpenOutline),
            Reverse => self.reverse(),
            Insert if matches!(form, Form::NullArg | Form::TextArg) => self.insert_in_argument(),
            Insert => self.insert_clipboard(),
            Cut | DeleteChar if form != Form::NoArg => self.delete_selection(command == Cut),
            Export if form == Form::NoArg => self.export_clipboard(),
            Export | Copy => self.copy_selection(command == Export),
            Import => Outcome::Import,
            PreviousChar | NextChar | PreviousWord | NextWord | StartOfLine | EndOfLine
            | PreviousLine | NextLine | StartOfNote | EndOfNote | PreviousScreen | NextScreen
            | StartOfWindow | EndOfWindow
                if form != Form::NoArg =>
            {
                self.move_argument(command)
            }
            CloseNote => {
                self.close_note();
                Outcome::Done
            }
            PreviousNote | NextNote if self.note.is_some() => {
                self.close_note();
                self.other_note(command == NextNote);
                Outcome::Done
            }
            Undo | Redo if self.read_only => Outcome::ReadOnly,
            SearchReplace | SearchOptions | Unlink | EditLink | RevealLinks => self.run(command),
            _ if self.note.is_some() => self.note_edit(Input::Run(command)),
            Undo => self.undo(),
            Redo => self.redo(),
            PreviousPosition if self.previous.is_none() => Outcome::NoPrevious,
            _ => self.run(command),
        }
    }

    fn run(&mut self, command: Command) -> Outcome {
        use Command::*;
        if self.read_only
            && matches!(
                command,
                DeletePreviousChar
                    | DeleteChar
                    | DeletePreviousWord
                    | DeleteWord
                    | InsertHeadline
                    | InsertHeadlineDeeper
                    | DeleteHeadline
                    | Promote
                    | Demote
                    | MoveUp
                    | MoveDown
                    | BlockCopy
                    | BlockTransfer
                    | BlockDelete
                    | SearchReplace
                    | Unlink
                    | EditLink
            )
        {
            return Outcome::ReadOnly;
        }
        // Without headlines there is nothing to move over, open, close or
        // change. The boxes of the search commands open all the same.
        let asks = matches!(command, Command::SearchReplace | Command::SearchOptions);
        if self.lines.is_empty() && !asks {
            return Outcome::Done;
        }
        if command.sets_previous() {
            self.previous = Some(self.cur);
        }
        match command {
            Command::PreviousChar => self.previous_char(),
            Command::NextChar => self.next_char(),
            Command::PreviousWord => self.previous_word(),
            Command::NextWord => self.next_word(),
            Command::StartOfLine => self.set_pos(0),
            Command::EndOfLine => self.set_pos(self.text().len()),
            Command::DeletePreviousChar => self.delete_previous_char(),
            Command::DeleteChar => self.delete_char(),
            Command::DeletePreviousWord => {
                let pos = self.pos().min(self.text().len());
                if let Some(range) = url::previous_word_deletion(self.text(), pos, self.reveal) {
                    let cursor = pos - range.len();
                    self.change(|text| {
                        text.drain(range);
                    });
                    self.set_pos(cursor);
                }
            }
            Command::DeleteWord => self.delete_word(),
            Command::PreviousHeadline => self.previous_headline(),
            Command::NextHeadline => self.next_headline(),
            Command::PreviousScreen => self.previous_screen(),
            Command::NextScreen => self.next_screen(),
            Command::StartOfFile => self.start_of_file(),
            Command::EndOfFile => self.end_of_file(),
            Command::StartOfWindow => self.go_to(self.top),
            Command::EndOfWindow => self.go_to(self.forward(self.top, self.rows - 2)),
            Command::ScrollUp => self.scroll_up(),
            Command::ScrollDown => self.scroll_down(),
            Command::PreviousPosition => self.previous_position(),
            Command::OpenOneLevel => self.open_one_level(),
            Command::CloseOneLevel => self.close_one_level(),
            Command::OpenAllLevels => self.open_all_levels(),
            Command::CloseAllLevels => self.lines[self.cur].open = false,
            Command::InsertHeadline => self.insert_headline(),
            Command::InsertHeadlineDeeper => self.insert_headline_deeper(),
            Command::DeleteHeadline => self.delete_headline(),
            Command::Promote => self.promote(),
            Command::Demote => self.demote(),
            Command::MoveUp | Command::MoveDown => self.move_sibling(command),
            Command::RevealLinks => {
                self.reveal = !self.reveal;
                if let Some(note) = &mut self.note {
                    note.set_reveal(self.reveal);
                } else if !self.lines.is_empty() {
                    self.set_pos(self.pos());
                }
            }
            Command::Unlink | Command::EditLink => {
                let Some(link) = self.link_at_cursor().filter(|u| u.parts.len() == 1) else {
                    return Outcome::Done;
                };
                let at = self.cursor_place();
                let range = link.parts[0].1.clone();
                let line = self.argument_line(at);
                if command == Command::EditLink {
                    self.prompt = Some(Prompt::Link {
                        field: Field::offer(&line[range.clone()]),
                        head: at.head,
                        row: at.note,
                        range,
                    });
                } else if let Some(label) = link.label {
                    let cols = label.at.1;
                    let text = line[cols.start + 1..cols.end - 1].to_vec();
                    return self.replace_link(cols.start..range.end, text, cols.start);
                }
            }
            Command::Note => self.open_note(),
            Command::PreviousNote => self.other_note(false),
            Command::NextNote => self.other_note(true),
            Command::MarkLine => self.mark_line(),
            Command::MarkStart => self.mark_from_here(),
            Command::MarkEnd => self.mark_to_here(),
            Command::MarkHide => self.block_shown = !self.block_shown,
            Command::StartOfBlock => {
                if let Some(first) = self.lines.iter().position(|h| h.marked) {
                    self.jump_to(first);
                }
            }
            Command::EndOfBlock => {
                if let Some(last) = self.lines.iter().rposition(|h| h.marked) {
                    self.jump_to(last);
                }
            }
            Command::BlockCopy => self.block_copy(),
            Command::BlockTransfer => self.block_transfer(),
            Command::BlockDelete => self.block_delete(),
            Command::SearchReplace => {
                let text = Field::offer(&self.search.replace_text);
                self.prompt = Some(Prompt::Replace { text, with: None });
            }
            Command::SearchOptions => self.prompt = Some(Prompt::Options { row: 0 }),
            _ => unreachable!("not an outline edit: {command:?}"),
        }
        Outcome::Done
    }

    fn replace_link(&mut self, range: Range<usize>, with: Vec<u8>, cursor: usize) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        if let Some(note) = &mut self.note {
            let step = note.replace_link(range, &with, cursor);
            return self.finish_note_edit(step, false);
        }
        if self.text().len() - range.len() + with.len() > self.lines[self.cur].limit() {
            return Outcome::Full;
        }
        self.change(|text| {
            text.splice(range, with);
        });
        self.set_pos(cursor);
        Outcome::Done
    }

    // ---- searching ----

    /// A key while a box that asks for a text, or the Search Options menu, is
    /// open.
    fn prompt_key(&mut self, key: Key) -> Outcome {
        let Some(mut prompt) = self.prompt.take() else {
            return Outcome::Done;
        };
        let enter = key.base == Base::Enter;
        if key.base == Base::Esc {
            return Outcome::Done; // closed, and nothing has happened
        }
        let outcome = match &mut prompt {
            Prompt::Link {
                field,
                head,
                row,
                range,
            } if enter => {
                let target: String = field.text.iter().map(|&b| screen_char(b)).collect();
                if !url::is_url(&target) || target.bytes().any(|b| b.is_ascii_whitespace()) {
                    self.prompt = Some(prompt);
                    return Outcome::Done;
                }
                let at = self.cursor_place();
                if at.head != *head
                    || at.note != *row
                    || self.argument_line(at)[range.clone()] == field.text
                {
                    return Outcome::Done;
                }
                return self.replace_link(range.clone(), std::mem::take(&mut field.text), at.at);
            }
            Prompt::Replace { text, with: None } if enter => {
                if text.text.is_empty() {
                    return Outcome::Done;
                }
                let with = Some(Field::offer(&self.search.with));
                let text = text.clone();
                self.prompt = Some(Prompt::Replace { text, with });
                return Outcome::Done;
            }
            Prompt::Replace {
                text,
                with: Some(with),
            } if enter => {
                self.search.replace_text = std::mem::take(&mut text.text);
                self.search.with = std::mem::take(&mut with.text);
                return self.replace();
            }
            Prompt::Write { name, .. } if enter => {
                // Without a name there is no file to write.
                let name: String = name.text.iter().map(|&b| screen_char(b)).collect();
                return if name.trim().is_empty() {
                    Outcome::Done
                } else {
                    Outcome::Write(name)
                };
            }
            Prompt::Replace {
                text: field,
                with: None,
            }
            | Prompt::Write { name: field, .. }
            | Prompt::Link { field, .. } => field.key(key, MAX_PROMPT_CHARS),
            Prompt::Replace {
                with: Some(field), ..
            } => field.key(key, MAX_PROMPT_CHARS),
            Prompt::Options { row } => {
                let rows = search::ROWS.len();
                match key.base {
                    Base::Down => *row = (*row + 1) % rows,
                    Base::Up => *row = (*row + rows - 1) % rows,
                    Base::Enter => self.search.options.toggle(*row),
                    _ => {}
                }
                Outcome::Done
            }
        };
        self.prompt = Some(prompt);
        outcome
    }

    /// Which headlines show: those not under a closed one.
    fn showing(&self) -> Vec<bool> {
        let mut closed: Option<usize> = None; // the level of the closed headline above
        let shows = |h: &Headline| {
            if closed.is_some_and(|level| h.level > level) {
                return false;
            }
            closed = (!h.open).then_some(h.level);
            true
        };
        self.lines.iter().map(shows).collect()
    }

    fn find_replacement_from(&self, from: Place) -> Option<Place> {
        self.find_in(
            from,
            Direction::Forward,
            Some(self.search.replace_text.len()),
            |line, at| search::find(line, &self.search.replace_text, at, &self.search.options),
        )
    }

    /// The current hoist defines the scope of Find and Replace. Search each
    /// headline and each enabled note line separately, regardless of marks
    /// or closed ancestors. Landing on a match reveals its ancestors.
    fn find_in(
        &self,
        from: Place,
        direction: Direction,
        skip: Option<usize>,
        find: impl Fn(&[u8], usize) -> Option<usize>,
    ) -> Option<Place> {
        let options = &self.search.options;
        let forward = direction == Direction::Forward;
        let heads = if forward {
            from.head..self.lines.len()
        } else {
            0..(from.head + 1).min(self.lines.len())
        };
        let edge = if forward { 0 } else { usize::MAX };
        direction.first(heads.filter_map(|i| {
            let h = &self.lines[i];
            let start = Some(from).filter(|from| from.head == i);
            let headline = || {
                let at = match start {
                    Some(from) if from.note.is_none() => from.at,
                    Some(_) if forward => return None,
                    _ => edge,
                };
                let at = match skip {
                    None => find(&h.text, at)?,
                    Some(_) => {
                        let targets = url::target_spans(std::slice::from_ref(&h.text));
                        find_outside(&h.text, at, direction, &targets[0], skip, &find)?
                    }
                };
                Some(Place::text(i, at))
            };
            let note = || {
                let note = h.note.as_deref().filter(|_| options.notes)?;
                let lines = note::lines_of(note);
                let targets = skip.map(|_| url::target_spans(&lines));
                let at = match start {
                    Some(from) => match from.note {
                        Some(row) => Some((row, from.at)),
                        None if !forward => return None,
                        None => None,
                    },
                    None => None,
                };
                let rows = match at {
                    Some((row, _)) if forward => row..lines.len(),
                    Some((row, _)) => 0..(row + 1).min(lines.len()),
                    None => 0..lines.len(),
                };
                direction.first(rows.filter_map(|line| {
                    let col = at
                        .filter(|&(row, _)| row == line)
                        .map_or(edge, |(_, col)| col);
                    let at = match &targets {
                        None => find(lines[line], col)?,
                        Some(targets) => {
                            find_outside(lines[line], col, direction, &targets[line], skip, &find)?
                        }
                    };
                    Some(Place {
                        head: i,
                        note: Some(line),
                        at,
                    })
                }))
            };
            if forward {
                headline().or_else(note)
            } else {
                note().or_else(headline)
            }
        }))
    }

    /// The cursor's place, for a search: in the open note, or in the text of
    /// the cursor's headline.
    fn cursor_place(&self) -> Place {
        match &self.note {
            Some(note) => {
                let (line, at) = note.place();
                Place {
                    head: self.cur,
                    note: Some(line),
                    at,
                }
            }
            None => Place::text(self.cur, self.pos()),
        }
    }

    /// The cursor goes to a place. A headline that does not show is opened up
    /// to, and the window follows as it does for *Go to Previous Position*.
    /// For a place in a note, the note's window opens with the cursor on the
    /// place; for one in a headline's text, an open note's window closes.
    fn land(&mut self, at: Place) {
        if self.note.is_some() && (at.note.is_none() || at.head != self.cur) {
            self.close_note();
        }
        // Esc resumes a search in the note. Landing on a new match during
        // Find or Replace supersedes any continuation from the old note.
        self.search.resume = None;
        if at.head != self.cur {
            self.jump_to(at.head);
        }
        let Some(line) = at.note else {
            return self.set_pos(at.at);
        };
        if self.note.is_none() {
            self.open_note();
        }
        if let Some(note) = &mut self.note {
            note.go_to(line, at.at);
        }
        self.search.in_note = true;
    }

    /// *Search Replace*. With *Global Search* the
    /// cursor goes to the outline's first headline, and the search starts
    /// there; but not from inside a note's window, where it starts at the
    /// cursor.
    fn replace(&mut self) -> Outcome {
        if self.lines.is_empty() {
            return Outcome::Done;
        }
        let whole = self.search.options.global && self.note.is_none();
        if whole {
            self.land(Place::text(0, 0));
        }
        let from = self
            .search
            .resume
            .take()
            .filter(|_| self.note.is_none())
            .unwrap_or_else(|| self.cursor_place());
        self.replacing = Some(Replacing {
            left: self.search.options.times,
            found: false,
            done: 0,
            whole,
            from,
            at: from,
            behind: None,
        });
        self.replace_on()
    }

    /// Go on with a *Search Replace*: to the next place, until it has to ask
    /// or finds no more. (SKPlus's, as the recordings set it, also stops when
    /// it has worked on as many places as *Number of Times* says.)
    fn replace_on(&mut self) -> Outcome {
        let options = self.search.options;
        let mut done = 0;
        while let Some(mut run) = self.replacing.take() {
            done = run.done;
            if run.left == Some(0) {
                // Done. Not asked, the cursor has not moved yet: it goes
                // behind the last replacement.
                if let Some(behind) = run.behind {
                    self.land(behind);
                }
                break;
            }
            let Some(at) = self.find_replacement_from(run.from) else {
                // No more: the cursor stays where it is. Here that is the
                // command's end, and only a search that found no place at
                // all says so. SKPlus, short of its *Number of Times*, says
                // so unless it went through the whole outline and found some.
                let said = match options.times {
                    Some(_) => !(run.whole && run.found),
                    None => !run.found,
                };
                if said {
                    self.notice = Some(NOT_FOUND);
                }
                break;
            };
            if let Some(left) = run.left.as_mut() {
                *left -= 1;
            }
            run.found = true;
            run.at = at;
            if options.ask {
                self.land(at);
                self.notice = Some(Notice::Replace);
                self.replacing = Some(run);
                return Outcome::Done;
            }
            let behind = match self.replace_at(at) {
                Ok(behind) => behind,
                Err(full) => {
                    // What was replaced so far stays, and the cursor shows
                    // where it stopped.
                    self.land(at);
                    return full;
                }
            };
            run.done += 1;
            (run.from, run.behind) = (behind, Some(behind));
            self.replacing = Some(run);
        }
        replaced(done)
    }

    /// A at the question of a *Search Replace*: replace at the place it asks
    /// about and at every place after it, to the outline's end, asking no
    /// more. The cursor goes behind the last replacement, or to the place
    /// that had no room for one.
    fn replace_rest(&mut self) -> Outcome {
        let Some(run) = self.replacing.take() else {
            return Outcome::Done;
        };
        let (mut next, mut places) = (Some(run.at), run.done);
        while let Some(at) = next {
            let (behind, count) = match self.replace_matches(at, true) {
                Ok(result) => result,
                Err(full) => return full,
            };
            places += count;
            self.land(behind);
            next = self.find_replacement_from(behind);
        }
        replaced(places)
    }

    /// Put the replacement in the place of the text found at `at`; where the
    /// replacement ends. A headline that would get longer than a headline can
    /// be is left as it is, and so is a note whose line, or which itself,
    /// would get longer than it can be: what says so is the error. As after
    /// any change, the headline does not end in a space. A replacement in a
    /// note is a change that the note's undo takes back.
    fn replace_at(&mut self, at: Place) -> Result<Place, Outcome> {
        self.replace_matches(at, false).map(|(behind, _)| behind)
    }

    fn replace_matches(&mut self, at: Place, all: bool) -> Result<(Place, usize), Outcome> {
        let (found, with) = (self.search.replace_text.len(), &self.search.with);
        let behind = Place {
            at: at.at + with.len(),
            ..at
        };
        let Some(line) = at.note else {
            let h = &mut self.lines[at.head];
            if h.text.len() - found + with.len() > h.limit() {
                if all {
                    self.land(at);
                }
                return Err(Outcome::ReplaceFull);
            }
            let text = &mut h.text;
            let before = text.clone();
            text.splice(at.at..at.at + found, with.iter().copied());
            while text.last() == Some(&b' ') {
                text.pop();
            }
            // A text put in the place of the same text is no change.
            self.changed |= *text != before;
            return Ok((behind, 1));
        };
        // The note's window, if it is open on this headline; or else the note
        // as its window would hold it, with the changes it has kept.
        let open = match at.head == self.cur {
            true => self.note.take(),
            false => None,
        };
        let was_open = open.is_some();
        let h = &mut self.lines[at.head];
        let mut note = open.unwrap_or_else(|| h.take_note(self.note_rows, self.note_cols));
        let matcher = search::Matcher {
            what: &self.search.replace_text,
            options: &self.search.options,
        };
        let (step, count) = note.replace((line, at.at), matcher, with, all);
        let (row, col) = note.place();
        let end = Place {
            head: at.head,
            note: Some(row),
            at: col,
        };
        self.changed |= Self::sync_note(h, &note);
        match was_open {
            true => {
                note.set_reveal(self.reveal);
                self.note = Some(note);
            }
            false => h.note_history = note.take_history(),
        }
        let error = match step {
            Step::NoteFull => Outcome::ReplaceNoteFull,
            _ if count == 0 => Outcome::Done,
            _ => return Ok((end, count)),
        };
        if all {
            self.land(end);
        }
        Err(error)
    }

    // ---- the marked block ----

    /// *Block Mark Line*: the cursor's headline is marked if it was not, and
    /// not marked if it was, and all that is under it, open or closed, with it.
    /// A block that does not show is forgotten first, and the block shows.
    /// SKPlus does not count this as a change of the outline.
    fn mark_line(&mut self) {
        if !self.block_shown {
            self.lines.iter_mut().for_each(|h| h.marked = false);
            self.block_shown = true;
        }
        let on = !self.lines[self.cur].marked;
        let end = self.subtree_end(self.cur);
        for h in &mut self.lines[self.cur..end] {
            h.marked = on;
        }
    }

    /// *Block Mark Start*: the block is the headlines from the cursor's to the
    /// last one that is marked, or the cursor's alone if none after it is.
    fn mark_from_here(&mut self) {
        let last = self.lines.iter().rposition(|h| h.marked);
        let last = last.map_or(self.cur, |last| last.max(self.cur));
        self.mark(self.cur, last);
    }

    /// *Block Mark End*: the block is the headlines from the first one that is
    /// marked to the cursor's, or the cursor's alone if none before it is.
    fn mark_to_here(&mut self) {
        let first = self.lines.iter().position(|h| h.marked);
        let first = first.map_or(self.cur, |first| first.min(self.cur));
        self.mark(first, self.cur);
    }

    /// The headlines `first..=last` are the marked block, and no other; what is
    /// hidden under the last one belongs to it, what shows under it does not.
    /// The block shows, and the outline counts as changed.
    fn mark(&mut self, first: usize, last: usize) {
        let end = if self.lines[last].open {
            last + 1
        } else {
            self.subtree_end(last)
        };
        for (i, h) in self.lines.iter_mut().enumerate() {
            let marked = (first..end).contains(&i);
            if !self.read_only && h.marked != marked {
                self.changed = true;
                self.marks_changed = true;
            }
            h.marked = marked;
        }
        self.block_shown = true;
    }

    /// The headlines that *Block Copy* and *Block Transfer* take, in the file's
    /// order: each marked headline that shows, and with a closed one all that
    /// is hidden under it, marked or not. A marked headline that is hidden
    /// under one that is not marked is no part of it. While the block does not
    /// show there is none.
    fn block(&self) -> Vec<usize> {
        let mut block = Vec::new();
        let mut at = (self.block_shown && !self.lines.is_empty()).then_some(0);
        while let Some(i) = at {
            at = self.next_showing(i);
            if self.lines[i].marked {
                block.extend(i..at.unwrap_or(self.lines.len()));
            }
        }
        block
    }

    /// Where a block goes: after the cursor's headline and what is hidden under
    /// it, on that headline's level, or one deeper if headlines show under it.
    /// Not into the block itself, which is where the cursor is on one of its
    /// headlines with another one following: SKPlus says so and does nothing.
    fn block_destination(&mut self, block: &[usize], copy: bool) -> Option<(usize, usize)> {
        let cur = self.cur;
        let at = self.next_showing(cur).unwrap_or(self.lines.len());
        if block.contains(&cur) && block.contains(&at) {
            self.notice = Some(Notice::DestinationInBlock { copy });
            return None;
        }
        let h = &self.lines[cur];
        let under = h.open && self.has_children(cur);
        (!block.is_empty()).then_some((at, h.level + usize::from(under)))
    }

    /// The block's headlines as they go to another place, marked: one that is
    /// under another one of the block is a level below that one, and the others
    /// are on `level`. With `notes` each takes its note along.
    fn block_for(&self, block: &[usize], level: usize, notes: bool) -> Vec<Headline> {
        let mut out = Vec::with_capacity(block.len());
        // For each ancestor, the destination level of its next
        // selected descendant. An unselected ancestor adds no level.
        let mut below = Vec::new();
        let mut selected = block.iter().copied().peekable();
        for (i, h) in self.lines.iter().enumerate() {
            below.truncate(h.level);
            let to = below.last().copied().unwrap_or(level);
            let included = selected.next_if_eq(&i).is_some();
            below.push(to + usize::from(included));
            if included {
                let mut copy = h.clone();
                copy.level = to;
                copy.marked = true;
                if !notes {
                    copy.note = None;
                    copy.note_history = History::default();
                }
                out.push(copy);
            }
        }
        out
    }

    /// Take headlines out of the outline, wherever they are. One that stays
    /// goes up a level for each headline it was under that is gone. Gives for
    /// each headline its new place, if it has one.
    fn take_out(&mut self, gone: &[bool]) -> Vec<Option<usize>> {
        let mut to = Vec::with_capacity(gone.len());
        let mut kept = Vec::new();
        let mut removed = Vec::new();
        for (i, mut h) in std::mem::take(&mut self.lines).into_iter().enumerate() {
            removed.truncate(h.level);
            let up = removed.last().copied().unwrap_or(0);
            removed.push(up + usize::from(gone[i]));
            if gone[i] {
                to.push(None);
                continue;
            }
            h.level -= up;
            to.push(Some(kept.len()));
            kept.push(h);
        }
        self.lines = kept;
        to
    }

    /// *Block Copy*: a copy of the block goes after the cursor's headline, and
    /// is the marked block from then on; the cursor goes to its first headline
    /// and keeps its column. The copies have no notes.
    ///
    /// The cursor's place is in truth the outline's first marked headline, which
    /// the copy's first is unless a marked headline before it is hidden under
    /// one that is not marked: then the cursor stays where it is. A refused
    /// copy sends the cursor there too, to the block's first headline, which
    /// SKPlus shows once its box is gone.
    fn block_copy(&mut self) {
        if !self.block_shown {
            return;
        }
        let block = self.block();
        let Some((at, level)) = self.block_destination(&block, true) else {
            return;
        };
        let copies = self.block_for(&block, level, false);
        for &i in &block {
            self.lines[i].marked = false;
        }
        if let Some(previous) = self.previous.as_mut().filter(|p| **p >= at) {
            *previous += copies.len();
        }
        self.insert_new(at, copies);
        self.changed = true;
        if let Some(first) = self.lines.iter().position(|h| h.marked) {
            self.land_in_block(first);
        }
    }

    /// The cursor goes to a headline of the block, if that shows, and keeps its
    /// column; the window follows.
    fn land_in_block(&mut self, to: usize) {
        let mut up = self.parent(to);
        while let Some(p) = up {
            if !self.lines[p].open {
                return;
            }
            up = self.parent(p);
        }
        self.cur = to;
        self.col = self.col_on(to);
        self.window_to_cursor();
    }

    /// *Block Transfer*: the block goes after the cursor's headline, with its
    /// notes; the cursor goes to its first headline and keeps its column. What
    /// was under an open headline of the block and is not of the block stays,
    /// a level up. A previous position on a headline of the block is none.
    fn block_transfer(&mut self) {
        let block = self.block();
        let Some((at, level)) = self.block_destination(&block, false) else {
            return;
        };
        let before = self.lines.clone();
        let top_row = self.rows_between(0, self.top);
        let moved = self.block_for(&block, level, true);
        let n = moved.len();
        self.lines.splice(at..at, moved);
        // The block's headlines as they were are now taken out from around
        // the ones that came in.
        let now = |i: usize| if i >= at { i + n } else { i };
        let mut gone = vec![false; self.lines.len()];
        for &i in &block {
            gone[now(i)] = true;
        }
        let to = self.take_out(&gone);
        self.previous = self.previous.and_then(|p| to[now(p)]);
        self.changed |= self.lines != before;
        self.cur = to[at].expect("the block is there");
        self.col = self.col_on(self.cur);
        // The window's first row is the same row of the outline as before.
        self.top = self.forward(0, top_row);
        self.window_to_cursor();
    }

    /// *Block Delete*: every marked headline goes, also one that is hidden, and
    /// with a closed one all that is hidden under it. What was under an open
    /// one and is not marked stays, a level up. The cursor goes to the headline
    /// after the first one of the block that showed, or to the outline's last
    /// one, and keeps its column; if none of the block showed it stays. Not
    /// while the block does not show.
    fn block_delete(&mut self) {
        if !self.block_shown || !self.lines.iter().any(|h| h.marked) {
            return;
        }
        let first = self.block().first().copied();
        let top_row = self.rows_between(0, self.top);
        let mut gone = vec![false; self.lines.len()];
        for i in 0..self.lines.len() {
            if !gone[i] && self.lines[i].marked {
                let end = if self.lines[i].open {
                    i + 1
                } else {
                    self.subtree_end(i)
                };
                gone[i..end].fill(true);
            }
        }
        let to = self.take_out(&gone);
        if self.lines.is_empty() {
            self.insert_new(0, [Headline::empty(0, false)]);
        }
        self.previous = self.previous.and_then(|p| to[p]);
        let last = self.last_showing();
        self.cur = match first {
            Some(first) => to[first..].iter().find_map(|&to| to).unwrap_or(last),
            None => to[self.cur].expect("it shows, so it was not hidden"),
        };
        self.col = self.col_on(self.cur);
        self.changed = true;
        // The window's first row is the same row of the outline as before.
        self.top = self.forward(0, top_row);
        self.window_to_cursor();
    }

    // ---- notes ----

    /// *Note*: open the window on the note of the cursor's headline, or on a new
    /// one if it has none.
    fn open_note(&mut self) {
        let h = &mut self.lines[self.cur];
        let mut note = h.take_note(self.note_rows, self.note_cols);
        note.set_reveal(self.reveal);
        self.note = Some(note);
        self.note_visit = self.note_visit.wrapping_add(1);
        self.search.in_note = false;
    }

    /// The note's window closes. What its undo can take back stays with the
    /// headline. If a search had the cursor in this note, the next search
    /// goes on from where the cursor is now.
    fn close_note(&mut self) {
        let by_search = std::mem::take(&mut self.search.in_note);
        let on = (by_search && self.note.is_some()).then(|| self.cursor_place());
        if let Some(mut note) = self.note.take() {
            self.lines[self.cur].note_history = note.take_history();
            // Even a visit that returned the text to its original value can
            // leave a new redo stack. Keep it for the next outline undo.
            // Compare just the note since a hoist changes the local level.
            let at = self.whole(self.cur);
            let line = &self.lines[self.cur];
            if let Some(old) = self.kept.get_mut(at).filter(|old| old.note == line.note) {
                old.note_history = line.note_history.clone();
            }
        }
        self.search.resume = on;
    }

    /// *Go to Previous Attached Note* and *Next*: the cursor goes to the nearest
    /// headline that shows and has a note, keeping its column as it does going
    /// up or down, and that note's window opens. With no such headline nothing
    /// happens. SKPlus has one exception, copied here: on the outline's last
    /// headline, *Next* opens that headline's own note if it has one.
    fn other_note(&mut self, forward: bool) {
        let mut at = self.cur;
        loop {
            let next = if forward {
                self.next_showing(at)
            } else {
                self.prev_showing(at)
            };
            match next {
                Some(i) if self.lines[i].note.is_some() => {
                    at = i;
                    break;
                }
                Some(i) => at = i,
                None if forward && at == self.cur && self.lines[at].note.is_some() => break,
                None => return,
            }
        }
        self.go_to(at);
        self.keep_last_row_clear();
        self.open_note();
    }

    fn sync_note(headline: &mut Headline, note: &Note) -> bool {
        if !note.edited() {
            return false;
        }
        headline.note = note.bytes();
        true
    }

    fn sync_open_note(&mut self, undo: bool) {
        let note = self.note.as_ref().expect("open note");
        if Self::sync_note(&mut self.lines[self.cur], note) {
            self.search.resume = None;
            self.changed = !undo || self.differs_from_save();
        }
    }

    /// Reflect edits in the headline immediately, including undo in an open note.
    fn note_edit(&mut self, input: Input) -> Outcome {
        let note = self.note.as_mut().expect("a note is open");
        let step = note.edit(input, self.read_only);
        self.finish_note_edit(
            step,
            matches!(input, Input::Run(Command::Undo | Command::Redo)),
        )
    }

    fn finish_note_edit(&mut self, step: Step, undo: bool) -> Outcome {
        self.sync_open_note(undo);
        match step {
            Step::ReadOnly => Outcome::ReadOnly,
            Step::Done => Outcome::Done,
            Step::NoteFull => Outcome::NoteFull,
            Step::BeyondSkplus => Outcome::NoteBeyondSkplus,
            Step::NothingToUndo => Outcome::NothingToUndo,
            Step::NothingToRedo => Outcome::NothingToRedo,
            Step::NoSuchChar(c) => Outcome::NoSuchChar(c),
        }
    }

    /// A key while SKPlus's box is up.
    fn answer(&mut self, notice: Notice, key: Key) -> Outcome {
        // A letter with `ctrl` or `alt` is not that letter.
        let plain = !key.ctrl && !key.alt;
        match (notice, key.base) {
            (Notice::Cannot(_) | Notice::DestinationInBlock { copy: false }, _) => {}
            (Notice::DestinationInBlock { copy: true }, _) => {
                if let Some(first) = self.lines.iter().position(|h| h.marked) {
                    self.land_in_block(first);
                }
            }
            (Notice::DeleteHeadline { .. } | Notice::Replace, Base::Char(c)) if !plain => {
                // `c-u` ends a *Search Replace* as `esc` does, and SKPlus says so.
                if notice == Notice::Replace && c == 'u' && key.ctrl && !key.alt {
                    self.replacing = None;
                    self.notice = Some(INTERRUPTED);
                } else {
                    self.notice = Some(notice);
                }
            }
            (Notice::DeleteHeadline { hidden, .. }, Base::Char('y' | 'Y')) => {
                self.remove_headline(hidden);
            }
            // Nothing is deleted. SKPlus shows its dot after a No all the same.
            (Notice::DeleteHeadline { .. }, Base::Char('n' | 'N') | Base::Esc) => {}
            (Notice::Replace, Base::Esc | Base::Char('q' | 'Q')) => {
                return replaced(self.replacing.take().map_or(0, |run| run.done));
            }
            (Notice::Replace, Base::Char('a' | 'A')) => {
                return self.replace_rest();
            }
            (Notice::Replace, Base::Char('y' | 'Y')) => {
                let Some(run) = self.replacing.as_mut() else {
                    return Outcome::Done;
                };
                let at = run.at;
                let behind = match self.replace_at(at) {
                    Ok(behind) => behind,
                    Err(full) => {
                        self.replacing = None;
                        return full;
                    }
                };
                if let Some(run) = self.replacing.as_mut() {
                    run.from = behind;
                    run.done += 1;
                }
                self.land(behind);
                return self.replace_on();
            }
            // `enter` is No: SKPlus's box has an N in it to begin with.
            (Notice::Replace, Base::Char('n' | 'N') | Base::Enter) => {
                if let Some(run) = self.replacing.as_mut() {
                    run.from = run.at.next();
                }
                return self.replace_on();
            }
            (Notice::DeleteHeadline { .. } | Notice::Replace, _) => self.notice = Some(notice),
        }
        Outcome::Done
    }

    // ---- moving ----

    /// Put the cursor on a headline that shows. It keeps its column, but is never
    /// left of the start of the headline's text; it may be right of its end.
    fn go_to(&mut self, i: usize) {
        let display = if self.lines.is_empty() {
            self.col
        } else {
            let conceal = url::Conceal::of(self.text(), self.reveal);
            self.text_col(self.cur) + conceal.to_display(self.pos())
        };
        self.cur = i;
        let start = self.text_col(i);
        let desired = display.saturating_sub(start);
        let conceal = url::Conceal::of(&self.lines[i].text, self.reveal);
        let pos = conceal
            .normalize(conceal.to_source(desired))
            .min(self.lines[i].limit());
        self.col = start + pos;
    }

    /// The cursor's column on headline `i`, kept where it is on the screen as
    /// far as that headline lets it: not left of the start of its text, and
    /// not right of its farthest place (normally after the file field's limit). So
    /// from the farthest place of a deeper headline the cursor comes two
    /// columns left for each level it goes up (`col-farthest-up`,
    /// `col-farthest-up-type`, `col-farthest-up-left`,
    /// `col-farthest-up-left-type`).
    fn col_on(&self, i: usize) -> usize {
        let start = self.text_col(i);
        self.col.clamp(start, start + self.lines[i].limit())
    }

    fn previous_headline(&mut self) {
        let Some(prev) = self.prev_showing(self.cur) else {
            return;
        };
        // On the window's first two rows the window moves instead, by one
        // headline, as long as there is one above it: the cursor keeps its row.
        if self.cursor_row() <= 1 {
            self.top = self.prev_showing(self.top).unwrap_or(self.top);
        }
        self.go_to(prev);
    }

    fn next_headline(&mut self) {
        let Some(next) = self.next_showing(self.cur) else {
            return;
        };
        let row = self.cursor_row();
        self.go_to(next);
        self.one_row_down(row);
    }

    /// The cursor has gone one row down from `row`. SKPlus keeps it off the
    /// window's last row: from the row before it the window moves by one
    /// headline instead, and the cursor stays on that row. A cursor that is on
    /// the last row all the same (*Go to Previous Position* can leave it there)
    /// stays on it in the same way.
    fn one_row_down(&mut self, row: usize) {
        if row + 2 >= self.rows {
            self.top = self.next_showing(self.top).unwrap_or(self.top);
        }
    }

    /// A page is the window less one row. Going up, the window moves by a page,
    /// or as far as there are headlines above it, and the cursor keeps its row.
    /// Only a window that is at the outline's start already stays, and the
    /// cursor goes up by a page in it, at most to the first headline.
    fn previous_screen(&mut self) {
        let page = self.rows - 1;
        if self.top == 0 {
            self.go_to(self.backward(self.cur, page));
        } else {
            let row = self.cursor_row();
            self.top = self.backward(self.top, page);
            self.go_to(self.forward(self.top, row));
        }
    }

    /// Going down, the window and the cursor both move by a page. A window that
    /// cannot move by all of it stays where it is, and the cursor stops at the
    /// outline's end.
    fn next_screen(&mut self) {
        let page = self.rows - 1;
        let top = self.forward(self.top, page);
        // The window does not move onto the outline's last headline alone.
        let moves = self.rows_between(self.top, top) == page && self.next_showing(top).is_some();
        self.go_to(self.forward(self.cur, page));
        if moves {
            self.top = top; // and the cursor keeps its row, whichever it is
        } else {
            self.keep_last_row_clear();
        }
    }

    /// The first headline, at the start of its text.
    fn start_of_file(&mut self) {
        self.go_to(0);
        self.top = 0;
        self.col = self.text_col(0);
    }

    /// The last headline that shows, at the end of its text.
    fn end_of_file(&mut self) {
        self.go_to(self.last_showing());
        self.keep_last_row_clear();
        self.col = self.text_col(self.cur) + self.lines[self.cur].text.len();
    }

    /// *Scroll Up*: the window goes one headline toward the outline's start. The
    /// cursor stays on its headline, unless that would leave it on the window's
    /// last row: then it goes to the headline on the row before.
    fn scroll_up(&mut self) {
        let Some(top) = self.prev_showing(self.top) else {
            return;
        };
        self.top = top;
        let last = self.rows - 2;
        if self.cursor_row() > last {
            self.go_to(self.forward(top, last));
        }
    }

    /// *Scroll Down*: the window goes one headline toward the outline's end, until
    /// the last headline is on its first row. The cursor stays on its headline,
    /// unless that would leave it on the window's first row or above it: then it
    /// goes to the headline on the second row, or to the last one.
    fn scroll_down(&mut self) {
        let Some(top) = self.next_showing(self.top) else {
            return;
        };
        self.top = top;
        if self.cur <= top {
            self.go_to(self.next_showing(top).unwrap_or(top));
        }
    }

    /// *Go to Previous Position*: to the start of the text of the headline that is
    /// the previous position, if there is one; the headline the cursor leaves is
    /// the previous position then. The closed headlines it is under are opened,
    /// which does not count as a change.
    ///
    /// The window stays if the headline is on one of its rows other than the first
    /// and the last. On the first row, or one row above the window, the window
    /// moves up by one headline; on the last row, or one row below, down by one,
    /// which can leave the cursor on the last row. Farther away, the window is
    /// put so that the headline is on its second row.
    fn previous_position(&mut self) {
        let Some(to) = self.previous else {
            return;
        };
        self.previous = Some(self.cur);
        self.jump_to(to);
    }

    /// The cursor goes to the start of the text of a headline that may be out of
    /// the window, or hidden: the closed headlines it is under are opened, and
    /// the window follows as `previous_position` says.
    fn jump_to(&mut self, to: usize) {
        let mut up = self.parent(to);
        while let Some(p) = up {
            self.lines[p].open = true;
            up = self.parent(p);
        }
        self.cur = to;
        self.col = self.text_col(to);
        self.window_to_cursor();
    }

    /// The window follows a cursor that may have gone far, as `previous_position`
    /// says.
    fn window_to_cursor(&mut self) {
        let to = self.cur;
        let last = self.rows - 1;
        if to < self.top {
            self.top = match self.rows_between(to, self.top) {
                1 => to,
                _ => self.prev_showing(to).unwrap_or(to),
            };
            return;
        }
        let row = self.rows_between(self.top, to);
        if row == 0 {
            self.top = self.prev_showing(self.top).unwrap_or(self.top);
        } else if row == last || row == last + 1 {
            self.top = self.next_showing(self.top).unwrap_or(self.top);
        } else if row > last {
            self.top = self.prev_showing(to).unwrap_or(to);
        }
    }

    /// SKPlus keeps the cursor off the window's last row: move the window, as
    /// little as it takes, until the cursor is on the row before at most.
    fn keep_last_row_clear(&mut self) {
        let last = self.rows - 2;
        if self.cur < self.top {
            self.top = self.cur;
        } else if self.rows_between(self.top, self.cur) > last {
            self.top = self.backward(self.cur, last);
        }
    }

    /// Sideways the window is away from the outline's left edge only while the
    /// cursor is too far right to show otherwise. Then it follows the cursor as
    /// little as it must, as SKPlus does: the cursor keeps off the window's last
    /// column, and two columns from its left edge. SKPlus goes by that alone, so
    /// its window never comes all the way back (about_skplus/otled_differences.md).
    fn keep_last_column_clear(&mut self) {
        // Deleting or leaving an imported long headline can also move
        // the farthest valid column to the left.
        if !self.lines.is_empty() {
            self.col = self.col_on(self.cur);
        }
        let col = if self.lines.is_empty() {
            self.col
        } else {
            let conceal = url::Conceal::of(self.text(), self.reveal);
            self.text_col(self.cur) + conceal.to_display(self.pos())
        };
        let last = self.cols - 2;
        if col <= last {
            self.left = 0;
        } else if col > self.left + last {
            self.left = col - last;
        } else if col < self.left + 2 {
            self.left = col - 2;
        }
    }

    // ---- the text of the cursor's headline ----

    fn text(&self) -> &[u8] {
        &self.lines[self.cur].text
    }

    /// The cursor's place in its headline's text, from 0. It can be past the end.
    fn pos(&self) -> usize {
        self.col - self.text_col(self.cur)
    }

    fn set_pos(&mut self, pos: usize) {
        let pos = url::Conceal::of(self.text(), self.reveal).normalize(pos);
        self.col = self.text_col(self.cur) + pos;
    }

    fn conceal(&self) -> url::Conceal {
        url::Conceal::of(self.text(), self.reveal)
    }

    fn display_pos(&self) -> usize {
        self.conceal().to_display(self.pos())
    }

    /// Change the text of the cursor's headline. Spaces at the end of what
    /// comes out are dropped: a headline that was changed never ends in one. If
    /// the text comes out as it was (a space typed at its end), nothing has
    /// changed; SKPlus shows its dot all the same.
    fn change(&mut self, change: impl FnOnce(&mut Vec<u8>)) {
        let text = &mut self.lines[self.cur].text;
        let before = text.clone();
        change(text);
        while text.last() == Some(&b' ') {
            text.pop();
        }
        if *text != before {
            self.changed = true;
        }
    }

    fn previous_char(&mut self) {
        let conceal = self.conceal();
        let display = conceal.to_display(self.pos()).saturating_sub(1);
        self.set_pos(conceal.to_source(display));
    }

    fn next_char(&mut self) {
        if self.pos() < self.lines[self.cur].limit() {
            let conceal = self.conceal();
            let display = conceal.to_display(self.pos()) + 1;
            self.set_pos(conceal.to_source(display));
        }
    }

    /// The start of the word the cursor is in or after.
    fn previous_word(&mut self) {
        let conceal = self.conceal();
        let pos = crate::word::previous(conceal.display(), self.display_pos()).unwrap_or(0);
        self.set_pos(conceal.to_source(pos));
    }

    fn next_word(&mut self) {
        let conceal = self.conceal();
        let pos = crate::word::next(conceal.display(), self.display_pos());
        self.set_pos(conceal.to_source(pos));
    }

    /// A typed character. Past the end of the text, the gap is filled with spaces.
    fn type_char(&mut self, c: char) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        let Some(byte) = cp437_byte(c) else {
            return Outcome::NoSuchChar(c);
        };
        if self.lines.is_empty() {
            return Outcome::Done;
        }
        self.history.typed();
        let pos = self.pos();
        if self.insert_text(pos..pos, &[byte]) {
            Outcome::Done
        } else {
            Outcome::Full
        }
    }

    /// Typing, terminal paste and Insert all need room for any extra separator.
    fn insert_text(&mut self, range: Range<usize>, bytes: &[u8]) -> bool {
        let next = if bytes.is_empty() {
            self.text().get(range.end..).unwrap_or_default()
        } else {
            bytes
        };
        let separate = url::needs_separator(self.text(), self.reveal, range.start, next);
        let added = bytes.len() + usize::from(separate);
        let len = self.text().len().max(range.end) - range.len() + added;
        if len > self.lines[self.cur].limit() {
            return false;
        }
        let behind = if bytes.is_empty() {
            range.start
        } else {
            range.start + added
        };
        self.change(|text| {
            text.resize(text.len().max(range.end), b' ');
            text.splice(
                range,
                separate
                    .then_some(b' ')
                    .into_iter()
                    .chain(bytes.iter().copied()),
            );
        });
        self.set_pos(behind);
        true
    }

    /// *Delete Previous Character*. Beyond the end of the text there is none, and
    /// the cursor only steps back. At the start of the text the headline joins
    /// the one before it.
    fn delete_previous_char(&mut self) {
        let (pos, len) = (self.pos(), self.text().len());
        if pos == 0 {
            // Here it is one of the commands that set the previous position,
            // joined or not.
            self.previous = Some(self.cur);
            self.join_previous();
            return;
        }
        if pos > len {
            self.col -= 1;
            return;
        }
        self.delete_character(true);
    }

    /// *Delete Character*. At the end of the text it deletes nothing, and does not
    /// join the next headline to this one either, though the handbook says so.
    fn delete_char(&mut self) {
        let (pos, len) = (self.pos(), self.text().len());
        if pos >= len {
            return;
        }
        self.delete_character(false);
    }

    fn delete_character(&mut self, back: bool) {
        if let Some((range, cursor)) =
            url::character_deletion(self.text(), self.pos(), back, self.reveal)
        {
            self.change(|text| {
                text.drain(range);
            });
            self.set_pos(cursor);
        }
    }

    /// *Delete Word*. On a space: the spaces from the cursor on. On anything
    /// else: that character, the letters and digits right after it, and one space
    /// if one follows. So a word goes with the space after it, and a mark such as
    /// `(` goes with the word it stands before. At the end of the text or beyond
    /// it, the next headline joins this one.
    fn delete_word(&mut self) {
        let (pos, text) = (self.pos(), self.text().to_vec());
        if pos >= text.len() {
            // As with `bksp` at the start: the previous position, joined or not.
            self.previous = Some(self.cur);
            self.join_next(pos);
            return;
        }
        if let Some(range) = url::word_after_link(&text, pos, self.reveal) {
            if !range.is_empty() {
                self.change(|text| {
                    text.drain(range);
                });
            }
            return;
        }
        let conceal = url::Conceal::of(&text, self.reveal);
        if conceal.is_hidden(pos) {
            return;
        }
        let mut end = pos + 1;
        if text[pos] == b' ' {
            while end < text.len() && text[end] == b' ' {
                end += 1;
            }
        } else {
            while end < text.len() && text[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end < text.len() && text[end] == b' ' {
                end += 1;
            }
        }
        if conceal.is_hidden(end.saturating_sub(1)) {
            return;
        }
        self.change(|text| {
            text.drain(pos..end);
        });
    }

    /// Whether the headline after `first` can join it: it has to show right
    /// below it on the same level, so `first` has nothing under it, hidden or not.
    /// What is under the second headline does not matter. Two notes cannot become
    /// one, so at most one of the two may have a note.
    fn joins_next(&self, first: usize) -> bool {
        let (a, b) = match (self.lines.get(first), self.lines.get(first + 1)) {
            (Some(a), Some(b)) => (a, b),
            _ => return false,
        };
        a.level == b.level && !(a.note.is_some() && b.note.is_some())
    }

    /// The length `join_next` would leave, after resizing the first headline
    /// to `at` and dropping trailing spaces.
    fn joined_len(first: &[u8], second: &[u8], at: usize) -> usize {
        match second.iter().rposition(|&b| b != b' ') {
            Some(last) => at + last + 1,
            None => first
                .iter()
                .take(at)
                .rposition(|&b| b != b' ')
                .map_or(0, |last| last + 1),
        }
    }

    /// Join the next headline to the cursor's, its text starting at `at` (the
    /// cursor's place: beyond the end of the text the gap is filled with spaces).
    /// The joined headline is the first of the two with the second one's text
    /// after its own: it keeps its place and whether it is open, has the note of
    /// whichever had one, and all that was under the second is under it.
    fn join_next(&mut self, at: usize) {
        if !self.joins_next(self.cur) {
            return;
        }
        let next = &self.lines[self.cur + 1].text;
        let at = at + usize::from(url::needs_separator(self.text(), self.reveal, at, next));
        if Self::joined_len(self.text(), next, at) > MAX_JOINED {
            return;
        }
        let second = self.lines.remove(self.cur + 1);
        self.forget(self.cur + 1, self.cur + 2);
        let first = &mut self.lines[self.cur];
        first.text.resize(at, b' ');
        first.text.extend(second.text);
        while first.text.last() == Some(&b' ') {
            first.text.pop();
        }
        if first.note.is_none() && second.note.is_some() {
            first.note = second.note;
            first.note_history = second.note_history;
        }
        self.changed = true;
    }

    /// *Delete Previous Character* at the start of the text: the headline joins
    /// the one that shows before it, if that one is on the same level and has
    /// nothing under it. The cursor goes to the end of that headline's text, and
    /// stays there also when the two then do not join.
    fn join_previous(&mut self) {
        let cur = self.cur;
        let Some(before) = self.prev_showing(cur) else {
            return;
        };
        if self.lines[before].level != self.lines[cur].level || self.has_children(before) {
            return;
        }
        let at = self.lines[before].text.len();
        self.cur = before;
        self.top = self.top.min(before);
        self.set_pos(at);
        self.join_next(at);
    }

    // ---- the outline's shape ----

    /// Put the cursor at the start of a headline's text.
    fn land_on(&mut self, i: usize) {
        self.cur = i;
        self.col = self.text_col(i);
    }

    /// At or beyond the end, insert a sibling after the whole subtree,
    /// whether the headline is open or closed. Inside the text, the part before
    /// the cursor becomes a headline of its own above, with nothing under it,
    /// and the part from the cursor on keeps the note and all that was under
    /// the headline. Either way the cursor goes to the start of the lower one.
    fn insert_headline(&mut self) {
        let (cur, pos, row) = (self.cur, self.pos(), self.cursor_row());
        let h = &self.lines[cur];
        let lower = if pos >= h.text.len() {
            let at = self.subtree_end(cur);
            // A headline made from one in the marked block is in the block,
            // if the block shows.
            let mut new = Headline::empty(h.level, h.no_indent);
            new.marked = h.marked && self.block_shown;
            self.insert_new(at, [new]);
            at
        } else {
            let mut head = h.clone();
            head.note = None;
            head.note_history = History::default();
            head.text.truncate(pos);
            while head.text.last() == Some(&b' ') {
                head.text.pop();
            }
            // The lower part stays open only if it has something to show, and
            // stays in the marked block only if the block shows.
            let shows = h.open && self.has_children(cur);
            let in_block = h.marked && self.block_shown;
            let tail = &mut self.lines[cur];
            tail.text.drain(..pos);
            tail.open = shows;
            tail.marked = in_block;
            self.insert_new(cur, [head]);
            cur + 1
        };
        // The upper of the two is the previous position (`run` has set it): the
        // headline the cursor was on, or the part of it before the cursor.
        self.changed = true;
        self.land_on(lower);
        if lower > cur + 1 && self.lines[cur].open {
            self.keep_last_row_clear();
        } else {
            self.one_row_down(row);
        }
    }

    /// Insert a first child. Existing children remain its siblings.
    fn insert_headline_deeper(&mut self) {
        let (cur, row) = (self.cur, self.cursor_row());
        let h = &mut self.lines[cur];
        h.open = true;
        let mut new = Headline::empty(h.level + 1, h.no_indent);
        new.marked = h.marked && self.block_shown;
        self.insert_new(cur + 1, [new]);
        self.changed = true;
        self.land_on(cur + 1);
        self.one_row_down(row);
    }

    /// Ask once about everything that would be lost besides the headline.
    fn delete_headline(&mut self) {
        let h = &self.lines[self.cur];
        let note = h.note.is_some();
        let hidden = !h.open && self.has_children(self.cur);
        if hidden {
            self.col = self.text_col(self.cur);
        }
        if note || hidden {
            self.notice = Some(Notice::DeleteHeadline { note, hidden });
        } else {
            self.remove_headline(false);
        }
    }

    /// Delete a closed branch as a unit. Otherwise promote the children,
    /// preserving any closed branches among them.
    fn remove_headline(&mut self, hidden: bool) {
        let cur = self.cur;
        let end = self.subtree_end(cur);
        if hidden {
            self.remove(cur, end);
            return;
        }
        for h in &mut self.lines[cur + 1..end] {
            h.level -= 1;
        }
        self.remove(cur, cur + 1);
    }

    /// Land on the following headline, or the last visible one at the end.
    /// Only an empty outline needs a new headline to type on.
    fn remove(&mut self, from: usize, to: usize) {
        let was_previous = self.previous == Some(from);
        self.lines.drain(from..to);
        self.forget(from, to);
        if self.lines.is_empty() {
            self.insert_new(0, [Headline::empty(0, false)]);
            self.previous = was_previous.then_some(0);
        }
        self.changed = true;
        let at = if from == self.lines.len() {
            self.last_showing()
        } else {
            from
        };
        self.top = self.top.min(at);
        self.land_on(at);
    }

    /// The headlines `from..to` are out of the outline: a previous position on
    /// one of them is none, and one after them has moved up.
    fn forget(&mut self, from: usize, to: usize) {
        self.previous = match self.previous {
            Some(i) if i >= to => Some(i - (to - from)),
            Some(i) if i >= from => None,
            other => other,
        };
    }

    /// The cursor's headline and what goes with it when its level changes: the
    /// headlines hidden under a closed one. Those that show under an open one
    /// keep their level.
    fn with_hidden(&self) -> std::ops::Range<usize> {
        let end = if self.lines[self.cur].open {
            self.cur + 1
        } else {
            self.subtree_end(self.cur)
        };
        self.cur..end
    }

    /// *Headline Promote*: one level up. The headlines after it on the level it
    /// leaves are then under it. An open headline with headlines under it cannot
    /// go: they would be two levels below it. (A closed one takes them along.)
    fn promote(&mut self) {
        let cur = self.cur;
        let h = &self.lines[cur];
        if h.level == 0 || (h.open && self.has_children(cur)) {
            self.notice = Some(Notice::Cannot("Cannot promote here"));
            return;
        }
        let (pos, moved) = (self.pos(), self.with_hidden());
        let after = moved.end;
        for h in &mut self.lines[moved] {
            h.level -= 1;
        }
        // What it takes under it shows: a closed headline is opened for it.
        if self.subtree_end(cur) > after {
            self.lines[cur].open = true;
        }
        self.set_pos(pos);
        self.changed = true;
    }

    /// *Headline Demote*: one level down, under the headline before it on its
    /// level. There has to be one, and not a closed one with headlines under it:
    /// the cursor's headline does not go out of sight.
    fn demote(&mut self) {
        let level = self.lines[self.cur].level;
        // The headline that shows before it: deeper, on its level, or the one it
        // is under.
        let before = self.prev_showing(self.cur).filter(|&before| {
            let h = &self.lines[before];
            h.level > level || (h.level == level && !self.has_children(before))
        });
        let Some(before) = before else {
            self.notice = Some(Notice::Cannot("Cannot demote here"));
            return;
        };
        // The one it goes under may be marked closed, with nothing under it yet.
        if self.lines[before].level == level {
            self.lines[before].open = true;
        }
        let (pos, moved) = (self.pos(), self.with_hidden());
        for h in &mut self.lines[moved] {
            h.level += 1;
        }
        self.set_pos(pos);
        self.changed = true;
    }

    fn choose_root(&mut self, follow: bool) -> Outcome {
        self.finish_argument();
        if self.read_only {
            return Outcome::ReadOnly;
        }
        if !self.hoists.is_empty() {
            return Outcome::MoveInHoist;
        }
        let roots: Vec<_> = self
            .lines
            .iter()
            .enumerate()
            .filter(|(i, h)| h.level == 0 && *i != self.cur)
            .map(|(i, h)| (i, h.text.iter().copied().map(screen_char).collect()))
            .collect();
        if roots.is_empty() {
            return Outcome::NoMoveRoot;
        }
        Outcome::ChooseRoot { roots, follow }
    }

    /// Move the cursor's entire branch to the end of a root's children.
    /// Return the number moved, zero if already there, or None for an invalid move.
    pub fn move_under_root(&mut self, root: usize, follow: bool) -> Option<usize> {
        let start = self.cur;
        if self.read_only
            || self.note.is_some()
            || self.notice.is_some()
            || self.prompt.is_some()
            || self.argument_active()
            || self.prefix.is_some()
            || !self.hoists.is_empty()
            || root == start
            || self.lines.get(root)?.level != 0
        {
            return None;
        }
        let end = self.subtree_end(start);
        let level = self.lines[start].level;
        let at = self.subtree_end(root);
        if at == end && level == 1 {
            return Some(0);
        }
        let count = end - start;
        // Select the neighbor before moving anything. Its index changes once
        // when the branch leaves and again when it arrives.
        let neighbor = if end < self.lines.len() {
            end
        } else {
            self.prev_showing(start)?
        };
        let dest = if at >= end { at - count } else { at };
        let edit = Edit::Move {
            from: start,
            to: dest,
            count,
        };
        // The file stores each level change as a signed 16-bit delta.
        // Check the new joins before even expanding a date. Interior deltas
        // stay the same because every line in the branch shifts equally.
        let original = edit.reversed();
        let depth = |i| {
            let old = original.moved(i);
            let d = self.lines[old].level;
            if (start..end).contains(&old) {
                d - level + 1
            } else {
                d
            }
        };
        let gap = if dest < start { end } else { start };
        for i in [gap, dest, dest + count] {
            if i > 0
                && i < self.lines.len()
                && crate::format::level_delta(Some(depth(i - 1)), depth(i)).is_none()
            {
                return None;
            }
        }
        self.expand_before_edit();
        self.edit_step(edit, |ed| {
            let row = ed.cursor_row();
            let pos = ed.pos();
            if follow {
                ed.lines[root].open = true;
            }
            for h in &mut ed.lines[start..end] {
                h.level = h.level - level + 1;
            }
            edit.reorder(&mut ed.lines);
            ed.previous = Some(dest);
            ed.cur = if follow { dest } else { edit.moved(neighbor) };
            ed.set_pos(if follow { pos } else { 0 });
            ed.top = ed.backward(ed.cur, row.min(ed.rows - 2));
            ed.changed = true;
        });
        Some(count)
    }

    /// The destination and size of the branch exchanged with a sibling.
    /// Both the visible move and its whole-outline undo use these indices.
    fn sibling_move(&self, command: Command) -> Option<(usize, usize)> {
        let from = self.cur;
        let end = self.subtree_end(from);
        let level = self.lines[from].level;
        let to = if command == Command::MoveUp {
            (0..from)
                .rev()
                .find(|&i| self.lines[i].level <= level)
                .filter(|&i| self.lines[i].level == level)?
        } else {
            if self.lines.get(end)?.level != level {
                return None;
            }
            from + (self.subtree_end(end) - end)
        };
        Some((to, end - from))
    }

    fn move_sibling(&mut self, command: Command) {
        let Some((to, count)) = self.sibling_move(command) else {
            self.notice = Some(Notice::Cannot("Cannot move headline here"));
            return;
        };
        let top_line = self.rows_between(0, self.top);
        Edit::Move {
            from: self.cur,
            to,
            count,
        }
        .reorder(&mut self.lines);
        self.top = self.forward(0, top_line);
        self.changed = true;
        self.cur = to;
        self.previous = Some(to);
        self.keep_last_row_clear();
    }

    // ---- opening and closing ----

    /// *Headline Open One Level*. Of the closed headlines that show under the
    /// cursor's (or the cursor's own) and have something under them, take the
    /// deepest level. Every headline showing on that level is opened, and every
    /// headline right under one of those is closed, so that exactly one more level
    /// comes into sight there. With no such closed headline, nothing changes.
    fn open_one_level(&mut self) {
        let showing = self.showing_under_cursor();
        let Some(level) = showing
            .iter()
            .filter(|&&(i, _)| !self.lines[i].open && self.has_children(i))
            .map(|&(_, depth)| depth)
            .max()
        else {
            return;
        };
        for (i, _) in showing.into_iter().filter(|&(_, depth)| depth == level) {
            self.lines[i].open = true;
            let (under, end) = (self.lines[i].level + 1, self.subtree_end(i));
            for h in &mut self.lines[i + 1..end] {
                if h.level == under {
                    h.open = false;
                }
            }
        }
    }

    /// *Headline Close One Level*: the deepest level showing under the cursor's
    /// headline goes out of sight, by closing every headline that shows one level
    /// above it. With nothing showing under the cursor's headline, nothing changes.
    fn close_one_level(&mut self) {
        let showing = self.showing_under_cursor();
        let deepest = showing.iter().map(|&(_, depth)| depth).max().unwrap_or(0);
        if deepest == 0 {
            return;
        }
        for (i, _) in showing
            .into_iter()
            .filter(|&(_, depth)| depth == deepest - 1)
        {
            self.lines[i].open = false;
        }
    }

    /// *Headline Open All Levels*: the cursor's headline and every one under it.
    /// (*Headline Close All Levels* closes only the cursor's headline; those under
    /// it keep their state, out of sight.)
    fn open_all_levels(&mut self) {
        let end = self.subtree_end(self.cur);
        for h in &mut self.lines[self.cur..end] {
            h.open = true;
        }
    }
}

/// Headlines as an .OTL file, as SKPlus would save them: the cursor's bit on
/// the headline at `cursor`, the note and sibling bits from what they hold.
fn otl_of(lines: &[Headline], cursor: usize) -> io::Result<Vec<u8>> {
    let mut writer = OtlWriter::new();
    let siblings = crate::format::sibling_flags(lines.iter().map(|h| h.level));
    for (i, h) in lines.iter().enumerate() {
        writer.record(Record {
            text: &h.text,
            note: h.note.as_deref(),
            open_word: h.open_word,
            open: h.open,
            no_indent: h.no_indent,
            marked: h.marked,
            cursor: i == cursor,
            sibling: siblings[i],
            level: h.level,
        })?;
    }
    Ok(writer.finish())
}

/// The byte of code page 437 for a typed character, if it has one. The curly
/// quotes and long dashes that a paste brings become the plain ones.
pub fn cp437_byte(c: char) -> Option<u8> {
    match c {
        '‘' | '’' => Some(b'\''),
        '“' | '”' => Some(b'"'),
        '–' | '—' => Some(b'-'),
        _ => cp437_exact(c),
    }
}

/// Exact encoding for addresses where a substituted glyph changes the target.
pub fn cp437_exact(c: char) -> Option<u8> {
    match c {
        ' '..='~' => Some(c as u8),
        '⌂' => Some(0x7f),
        _ => {
            let low = CP437_LOW.iter().position(|&l| l == c).map(|i| 0x10 + i);
            let high = CP437_HIGH.iter().position(|&h| h == c).map(|i| 0x80 + i);
            low.or(high).map(|b| b as u8)
        }
    }
}

/// The lines of a pasted text: they part at CR LF, at LF and at CR.
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['\r', '\n']) {
        lines.push(&rest[..at]);
        let end = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
        rest = &rest[at + end..];
    }
    lines.push(rest);
    lines
}

/// A field takes just the first nonblank line of a paste.
pub fn field_line(text: &str) -> Option<&str> {
    text.split(['\r', '\n']).find(|s| !s.trim().is_empty())
}

/// The column after a pasted character. Each takes one CP437 byte
/// except for a tab, which reaches the next tab stop.
pub fn pasted_column(col: usize, c: char) -> usize {
    if c == '\t' {
        (col / TAB + 1) * TAB
    } else {
        col + 1
    }
}

/// A pasted line as bytes of code page 437, each character taken as a typed one
/// is. A tab becomes spaces up to the next tab stop; the line starts in column
/// `col`, from 0.
fn line_bytes(line: &str, col: usize) -> Result<Vec<u8>, NotPasted> {
    let mut bytes = Vec::new();
    for c in line.chars() {
        if c == '\t' {
            let stop = pasted_column(col + bytes.len(), c);
            bytes.resize(stop - col, b' ');
        } else {
            bytes.push(cp437_byte(c).ok_or(NotPasted::NoSuchChar(c))?);
        }
    }
    Ok(bytes)
}

/// The character SKPlus's screen shows for a byte of a headline.
pub fn screen_char(b: u8) -> char {
    match b {
        // SKPlus shows nothing for the low control characters in a headline.
        0x00..=0x0f => ' ',
        0x10..=0x1f => CP437_LOW[usize::from(b - 0x10)],
        0x7f => '⌂',
        0x80..=0xff => CP437_HIGH[usize::from(b - 0x80)],
        _ => b as char,
    }
}

const CP437_LOW: [char; 16] = [
    '►', '◄', '↕', '‼', '¶', '§', '▬', '↨', '↑', '↓', '→', '←', '∟', '↔', '▲', '▼',
];

#[cfg(test)]
#[allow(
    clippy::single_range_in_vec_init,
    reason = "each expected element is a column range"
)]
mod tests {
    use super::*;
    use crate::format::legacy_fixture_to_new as legacy_to_new;
    use crate::note::{MAX_NOTE_BYTES, SKPLUS_NOTE_COLS, SKPLUS_NOTE_ROWS};
    use std::fs;
    use std::path::Path;

    /// What a recording of SKPlus shows of its window: the rows inside the frame,
    /// "Line n Level n", the row with the bar, and the cursor's cell if it was seen.
    struct Screen {
        rows: Vec<String>,
        line_and_level: Option<(usize, usize)>,
        bar_row: Option<usize>,
        /// The rows drawn as the marked block: a gray bar. The cursor's row has
        /// its own bar, in the block or not.
        block_rows: Vec<usize>,
        cursor: Option<(usize, usize)>,
        /// On the frame's bottom line: the dot that says the outline has changed
        /// since the last save, and "Insert" unless typing overwrites.
        changed: bool,
        insert: bool,
        /// The words in the box SKPlus has up, if it has one, and how many columns
        /// of the window's first two rows the box covers.
        notice: Option<String>,
        covered: usize,
    }

    fn read_screen(text: &str) -> Screen {
        let lines: Vec<&str> = text.lines().collect();
        // "Line n Level n" on the frame's top line; an empty outline shows neither.
        let title: Vec<&str> = lines[0].split_whitespace().collect();
        let after = |word: &str| -> Option<usize> {
            let at = title.iter().position(|w| *w == word)?;
            title[at + 1].parse().ok()
        };
        let rows = lines[1..=SKPLUS_ROWS]
            .iter()
            .map(|l| {
                let inside: String = l.chars().skip(1).take(SKPLUS_COLS).collect();
                inside.trim_end().to_string()
            })
            .collect();
        // A box sits in the screen's corner, over the frame: ╔═══╗ where the
        // file's name is otherwise. The cells without a letter in it read as █.
        let frame: Vec<char> = lines[0].chars().collect();
        let box_end = frame
            .iter()
            .position(|&c| c == '╗')
            .filter(|_| frame[1] == '═');
        let notice = box_end.map(|end| {
            let words: String = lines[1].chars().skip(1).take(end - 1).collect();
            let words = words.replace('█', " ");
            // A question that *Search Replace* asks has an N behind it, the
            // answer `enter` gives, with the cursor on it: the recording shows
            // the N or the cursor's block.
            let words = words.trim();
            words
                .strip_suffix("? N")
                .map_or(words.to_string(), |q| format!("{q}?"))
        });
        let numbers = |l: &str| -> Vec<usize> {
            l.split_whitespace()
                .filter_map(|w| w.parse().ok())
                .collect()
        };
        Screen {
            rows,
            line_and_level: after("Line").zip(after("Level")),
            // The bar is the row with SKPlus's cyan background; row 0 is the frame.
            bar_row: lines
                .iter()
                .find(|l| l.starts_with("background: row") && l.ends_with("00aaaa"))
                .map(|l| numbers(l)[0] - 1),
            block_rows: lines
                .iter()
                .filter(|l| l.starts_with("background: row") && l.ends_with(" aaaaaa"))
                .map(|l| numbers(l)[0])
                .filter(|row| (1..=SKPLUS_ROWS).contains(row))
                .map(|row| row - 1)
                .collect(),
            cursor: lines
                .iter()
                .find(|l| l.starts_with("cursor: row"))
                .map(|l| (numbers(l)[0] - 1, numbers(l)[1] - 1)),
            changed: lines[SKPLUS_ROWS + 1].contains('•'),
            insert: lines[SKPLUS_ROWS + 1].contains("Insert"),
            notice,
            covered: box_end.unwrap_or(0),
        }
    }

    /// What a recording shows of SKPlus's window for a note, when that is the
    /// window that is open: its rows, "Line n Col n" from its frame, the cursor's
    /// cell, and from the frame's bottom line the dot of a changed note and
    /// "Insert".
    struct NoteScreen {
        rows: Vec<String>,
        line_and_col: (usize, usize),
        cursor: Option<(usize, usize)>,
        changed: bool,
        insert: bool,
    }

    fn read_note_screen(text: &str) -> Option<NoteScreen> {
        // The last line of SKPlus's key legend says which window the keys go to.
        if !text.contains("Esc-Outline") {
            return None;
        }
        let lines: Vec<&str> = text.lines().collect();
        // The window is in the screen's corner, its frame around it.
        let framed = |l: &str| l.chars().take(SKPLUS_NOTE_COLS + 2).collect::<String>();
        let top = framed(lines[0]);
        let title: Vec<&str> = top.split_whitespace().collect();
        // The headline's own text comes first on that line and may hold the words.
        let after = |word: &str| -> usize {
            let at = title.iter().rposition(|w| *w == word).expect(word);
            title[at + 1].parse().expect(word)
        };
        let bottom = framed(lines[SKPLUS_NOTE_ROWS + 1]);
        let numbers = |l: &str| -> Vec<usize> {
            l.split_whitespace()
                .filter_map(|w| w.parse().ok())
                .collect()
        };
        Some(NoteScreen {
            rows: lines[1..=SKPLUS_NOTE_ROWS]
                .iter()
                .map(|l| {
                    let inside: String = l.chars().skip(1).take(SKPLUS_NOTE_COLS).collect();
                    inside.trim_end().to_string()
                })
                .collect(),
            line_and_col: (after("Line"), after("Col")),
            cursor: lines
                .iter()
                .find(|l| l.starts_with("cursor: row"))
                .map(|l| (numbers(l)[0] - 1, numbers(l)[1] - 1)),
            changed: bottom.contains('•'),
            insert: bottom.contains("Insert"),
        })
    }

    /// The differences between SKPlus's window for a note and the editor's, and
    /// then between the file SKPlus saved once `esc` had closed that window and
    /// the editor's after the same.
    fn compare_note(ed: &mut Editor, screen: &NoteScreen, saved: &[u8]) -> Vec<String> {
        let Some(note) = ed.note() else {
            return vec!["window: SKPlus has a note's window open, here it is the outline".into()];
        };
        let mut wrong = Vec::new();
        if note.line_and_col() != screen.line_and_col {
            let (want, got) = (screen.line_and_col, note.line_and_col());
            wrong.push(format!("line and col: SKPlus {want:?}, here {got:?}"));
        }
        let mut rows: Vec<String> = note.window().iter().map(|r| time_masked(r)).collect();
        rows.resize(SKPLUS_NOTE_ROWS, String::new());
        if let Some(n) = (0..rows.len()).find(|&n| rows[n] != screen.rows[n]) {
            let (want, got) = (&screen.rows[n], &rows[n]);
            wrong.push(format!("rows: row {n}: SKPlus {want:?}, here {got:?}"));
        }
        if note.changed() != screen.changed {
            let (want, got) = (screen.changed, note.changed());
            wrong.push(format!("changed: SKPlus {want}, here {got}"));
        }
        // otled has no overwrite mode; no case that is replayed ends in it.
        if !screen.insert {
            wrong.push("insert mode: SKPlus false".to_string());
        }
        if let Some(want) = screen.cursor {
            let got = (note.cursor_row(), note.cursor_col());
            if want != got {
                wrong.push(format!("cursor: SKPlus at {want:?}, here at {got:?}"));
            }
        }
        ed.key(Key::parse("esc").unwrap());
        if ed.note().is_some() || ed.to_otl().unwrap() != saved {
            wrong.insert(0, "file: not as SKPlus saved it".to_string());
        }
        wrong
    }

    /// Replay the action of a retired SKPlus shortcut on its current keys.
    /// Translate only commands, never text entered into a dialog.
    fn otled_key(ed: &mut Editor, key: Key) -> Key {
        if ed.prompt.is_some() || ed.notice.is_some() || key.alt {
            return key;
        }
        if ed.note.is_none() && ed.prefix.is_none() && key.ctrl && !key.shift {
            match key.base {
                Base::Left => return Key::parse("s-tab").unwrap(),
                Base::Right => return Key::parse("tab").unwrap(),
                _ => {}
            }
        }
        let Base::Char(c) = key.base else { return key };
        let name = match (ed.prefix.map(|k| k.base), c.to_ascii_lowercase()) {
            (Some(Base::Char('q')), 'r') => "c-pgup",
            (Some(Base::Char('q')), 'c') => "c-pgdn",
            (Some(Base::Char('q')), 'e') => "c-home",
            (Some(Base::Char('q')), 'x') => "c-end",
            (Some(Base::Char('q')), 's') => "home",
            (Some(Base::Char('q')), 'd') => "end",
            (Some(Base::Char('q')), 't') => "c-d",
            (Some(Base::Char('q')), 'y') => {
                // The replay loop sends the final key and checks its outcome.
                ed.prefix = None;
                assert_eq!(keys(ed, "f10 end"), [Outcome::Done, Outcome::Done]);
                return Key::parse("del").unwrap();
            }
            (Some(Base::Char('k')), 'b') => "f7",
            (Some(Base::Char('k')), 'k') => "f8",
            (None, _) if !key.ctrl => return key,
            (None, 'c') => "pgdn",
            (None, 'd') => "right",
            (None, 'e') => "up",
            (None, 'x') => "down",
            (None, 's') => "left",
            (None, 'r') => "pgup",
            (None, 'h') => "bksp",
            (None, 't') => "c-del",
            (None, 'g') => "del",
            (None, 'm') => "enter",
            _ => return key,
        };
        ed.prefix = None;
        Key::parse(name).unwrap()
    }

    /// The time and date that SKPlus typed in a recording, as the file it saved
    /// has them (`12:54pm Dec 05,2026`). The replay types the same, so that all
    /// else can be compared; what otled's own program types is its own. (No
    /// recording yet has an hour of one digit.)
    fn skplus_date(saved: &[u8]) -> Option<String> {
        let lines = headlines_from_otl(saved).ok()?;
        let texts = lines
            .iter()
            .flat_map(|h| [Some(&h.text), h.note.as_ref()])
            .flatten();
        for text in texts {
            for t in text.windows(19) {
                let digit = |n: usize| t[n].is_ascii_digit();
                let shaped = (t[0] == b' ' || digit(0)) && digit(1) && t[2] == b':';
                let time = shaped && digit(3) && digit(4) && matches!(&t[5..8], b"am " | b"pm ");
                if time && t[11] == b' ' && t[14] == b',' && (15..19).all(digit) {
                    return Some(String::from_utf8_lossy(t).into_owned());
                }
            }
        }
        None
    }

    /// A row with its first time of day as the recorder leaves it in screen.txt,
    /// `--:--xm`: SKPlus's clock differs in every run.
    fn time_masked(row: &str) -> String {
        let chars: Vec<char> = row.chars().collect();
        let at = chars.windows(7).position(|t| {
            matches!(t[0], ' ' | '1')
                && t[1].is_ascii_digit()
                && t[2] == ':'
                && t[3].is_ascii_digit()
                && t[4].is_ascii_digit()
                && matches!(t[5], 'a' | 'p')
                && t[6] == 'm'
        });
        match at {
            Some(at) => {
                let (before, after) = (&chars[..at], &chars[at + 7..]);
                before
                    .iter()
                    .chain("--:--xm".chars().collect::<Vec<_>>().iter())
                    .chain(after)
                    .collect()
            }
            None => row.to_string(),
        }
    }

    /// How many recordings switch SKPlus's typing mode.
    const TYPING_MODE_CASES: usize = 33;

    /// Whether a recording's keys switch SKPlus's typing mode (*Options Insert
    /// Mode*: `ins`, or `c-v` when it is not the second key of `c-k` or `c-q`).
    /// otled has no such mode, typing always inserts, and such a case is not
    /// replayed: it stays as the record of what SKPlus does in overwrite mode
    /// (about_skplus/otled_differences.md, "A headline's text").
    fn switches_typing_mode(keys: &str) -> bool {
        let mut second = false;
        for token in keys.lines() {
            if !second && matches!(token, "ins" | "c-v") {
                return true;
            }
            second = !second && matches!(token, "c-k" | "c-q");
        }
        false
    }

    /// How many recordings press SKPlus's undo. Some of them switch its typing
    /// mode too.
    const SKPLUS_UNDO_CASES: usize = 91;

    /// Whether a recording's keys press SKPlus's undo: *Delete Undo Headline*,
    /// or in a note *Delete Undo Line* (`c-q l`, the second key with Ctrl or
    /// without). It puts back the text of the cursor's headline, or line, and
    /// no more. otled has an undo of its own in its place (`a-bksp`), and such
    /// a case is not replayed: it stays as the record of what SKPlus's does
    /// (about_skplus/otled_differences.md, "Taking changes back").
    fn presses_skplus_undo(keys: &str) -> bool {
        let mut first = None;
        for token in keys.lines() {
            match first.take() {
                Some("c-q") if matches!(token, "l" | "c-l") => return true,
                Some(_) => {}
                None if matches!(token, "c-k" | "c-q") => first = Some(token),
                None => {}
            }
        }
        false
    }

    /// Recordings that use the retired Search Find or Search Again shortcut.
    const RETIRED_SEARCH_CASES: usize = 92;

    fn presses_retired_search(keys: &str) -> bool {
        let mut first = None;
        for token in keys.lines() {
            match first.take() {
                Some("c-q") if matches!(token, "f" | "c-f") => return true,
                Some(_) => {}
                None if token == "c-l" => return true,
                None if matches!(token, "c-k" | "c-q") => first = Some(token),
                None => {}
            }
        }
        false
    }

    /// Replay one recorded case; say what differs from SKPlus, if anything. Each
    /// difference starts with what it is in, then a colon: `key`, `window` (the
    /// outline's or a note's), `box`, `file`, `line and level` (for a note `line
    /// and col`), `rows`, `bar`, `changed`, `insert mode`, `cursor`, in this
    /// order.
    fn replay(dir: &Path) -> Vec<String> {
        let read = |name: &str| fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        // The recordings hold SKPlus's legacy files; the editor takes new format.
        let saved_new = || legacy_to_new(&read("out.OTL")).expect("out.OTL");
        // A case without in.OTL is SKPlus started with no file: a new outline.
        let mut ed = match fs::read(dir.join("in.OTL")) {
            Ok(bytes) => {
                let new = legacy_to_new(&bytes).expect("in.OTL");
                Editor::from_otl(&new).expect("in.OTL")
            }
            Err(_) => Editor::new(),
        };
        // The Search Options as SKPlus is installed: it searches the
        // headlines only, and its *Search Replace* works on one place. Its
        // menu, which otled's is not, is `SkplusMenu`.
        ed.search.options = search::Options::skplus();
        let mut menu: Option<SkplusMenu> = None;
        let mut wrong = Vec::new();
        // Whether the next key is the second of `c-k` or `c-q`.
        let mut second = false;
        for token in String::from_utf8(read("keys.txt")).unwrap().lines() {
            if token.starts_with("sleep:") {
                continue; // a pause the recorder needed, after a save
            }
            // text:abc types the characters; anything else is one key by name.
            let keys: Vec<Key> = match token.strip_prefix("text:") {
                Some(text) => text
                    .chars()
                    .map(|c| Key::new(Base::Char(c), false, false, false))
                    .collect(),
                None => vec![Key::parse(token).unwrap_or_else(|| panic!("{token}: not a key"))],
            };
            for key in keys {
                // A key in SKPlus's Search Options, until `esc` closes them.
                if let Some(open) = menu.as_mut() {
                    match key.base {
                        Base::Esc => {
                            menu = None;
                            ed.key(key);
                        }
                        _ => open.key(&mut ed.search.options, key),
                    }
                    continue;
                }
                let key = otled_key(&mut ed, key);
                let outcome = if !second
                    && key == Key::parse("f2").unwrap()
                    && ed.notice().is_none()
                    && ed.prompt().is_none()
                {
                    // SKPlus's F2 saves the outline and does nothing in a note.
                    if ed.note().is_none() {
                        ed.key(Key::parse("c-k").unwrap());
                        ed.key(Key::parse("d").unwrap())
                    } else {
                        Outcome::Done
                    }
                } else {
                    ed.key(key)
                };
                if matches!(ed.prompt(), Some(Prompt::Options { .. })) {
                    menu = Some(SkplusMenu::default());
                }
                second = outcome == Outcome::Prefix;
                match outcome {
                    Outcome::Unknown(key) => {
                        wrong.push(format!("key: the editor does not know {key}"))
                    }
                    // What the program does once the file is written.
                    Outcome::Save => ed.set_changed(false),
                    // The program types the time and date; here they are the
                    // ones SKPlus typed, if it typed any.
                    Outcome::Date => {
                        let text = skplus_date(&read("out.OTL")).unwrap_or_default();
                        ed.date(&text);
                    }
                    _ => {}
                }
            }
        }
        let screen = String::from_utf8(read("screen.txt")).unwrap();
        if let Some(screen) = read_note_screen(&screen) {
            wrong.extend(compare_note(&mut ed, &screen, &saved_new()));
            return wrong;
        }
        if ed.note().is_some() {
            wrong.push("window: SKPlus shows the outline, here a note's window is open".into());
            return wrong;
        }
        let screen = read_screen(&screen);
        let notice = ed.notice();
        // The box can be over the outline's own cursor (*Search Again* asking
        // at the first headline's start): its blinking takes one letter of
        // the box's words away in the recording.
        let same = |want: &str, got: &str| {
            let cursor = screen.cursor.filter(|at| at.0 == 0).map(|at| at.1);
            want.chars().count() == got.chars().count()
                && want
                    .chars()
                    .zip(got.chars())
                    .enumerate()
                    .all(|(n, (w, g))| w == g || w == ' ' && cursor == Some(n + 1))
        };
        let boxes = (screen.notice.as_deref(), notice.map(|n| n.text()));
        if !matches!(boxes, (None, None))
            && !matches!(boxes, (Some(want), Some(got)) if same(want, got))
        {
            let (want, got) = boxes;
            wrong.push(format!("box: SKPlus {want:?}, here {got:?}"));
        }
        if ed.line_and_level() != screen.line_and_level {
            let (want, got) = (screen.line_and_level, ed.line_and_level());
            wrong.push(format!("line and level: SKPlus {want:?}, here {got:?}"));
        }
        let mut rows: Vec<String> = ed
            .window()
            .into_iter()
            .map(|r| time_masked(&r.text))
            .collect();
        rows.resize(SKPLUS_ROWS, String::new());
        for (n, (want, got)) in screen.rows.iter().zip(&rows).enumerate() {
            // The box covers the start of the window's first two rows.
            let under_box = if n < 2 { screen.covered } else { 0 };
            let seen = |row: &str| row.chars().skip(under_box).collect::<String>();
            if seen(want) != seen(got) {
                wrong.push(format!("rows: row {n}: SKPlus {want:?}, here {got:?}"));
                break;
            }
        }
        // An outline without headlines has no bar.
        let bar_row = ed.line_and_level().map(|_| ed.cursor_row());
        if screen.bar_row != bar_row {
            let want = screen.bar_row;
            wrong.push(format!(
                "bar: SKPlus on row {want:?}, here on row {bar_row:?}"
            ));
        }
        let window = ed.window();
        let block_rows: Vec<usize> = (0..window.len())
            .filter(|&n| window[n].in_block && !window[n].current)
            .collect();
        if block_rows != screen.block_rows {
            let want = &screen.block_rows;
            wrong.push(format!(
                "block: SKPlus on rows {want:?}, here on rows {block_rows:?}"
            ));
        }
        if ed.changed() != screen.changed {
            let (want, got) = (screen.changed, ed.changed());
            wrong.push(format!("changed: SKPlus {want}, here {got}"));
        }
        // otled has no overwrite mode; no case that is replayed ends in it.
        if !screen.insert {
            wrong.push("insert mode: SKPlus false".to_string());
        }
        // With a box up the cursor is in the box.
        if let Some(want) = screen.cursor.filter(|_| screen.notice.is_none()) {
            let got = (ed.cursor_row(), ed.cursor_col());
            if want != got {
                wrong.push(format!("cursor: SKPlus at {want:?}, here at {got:?}"));
            }
        }
        // The file, last: the recorder gives f2 twice, and the first only takes
        // a "Cannot" box away. While SKPlus asks a question, neither saves.
        if !notice.is_some_and(|n| n.is_question()) {
            if notice.is_some() {
                ed.key(Key::parse("f2").unwrap());
            }
            if ed.to_otl().unwrap() != saved_new() {
                // Named after a key that is not known and after the box.
                let at = wrong
                    .iter()
                    .take_while(|w| w.starts_with("key:") || w.starts_with("box:"))
                    .count();
                wrong.insert(at, "file: not as SKPlus saved it".to_string());
            }
        }
        wrong
    }

    /// Where SKPlus stops taking keys, *Go to Previous Position* says that there
    /// is none and does nothing (about_skplus/otled_differences.md).
    #[test]
    fn no_previous_position() {
        // A new outline has none, and typing gives it none.
        let mut ed = Editor::new();
        let outcomes = keys(&mut ed, "a b c-q p c");
        assert_eq!(
            outcomes[2..],
            [Outcome::Prefix, Outcome::NoPrevious, Outcome::Done]
        );
        assert_eq!(ed.headlines()[0].text, b"abc");
        // A file without the cursor's bit: none until a command sets one.
        let mut ed = editor("previous-after-load-no-bit");
        assert_eq!(keys(&mut ed, "c-q p")[1], Outcome::NoPrevious);
        assert_eq!(keys(&mut ed, "down down c-q p")[3], Outcome::Done);
        assert_eq!(ed.line_and_level(), Some((2, 2)));
        // The headline that was the previous position is deleted: none.
        let mut ed = editor("previous-gone-delete");
        assert_eq!(keys(&mut ed, "c-y c-q p")[2], Outcome::NoPrevious);
        assert_eq!(ed.line_and_level(), Some((1, 1)));
        assert_eq!(ed.headlines()[0].text, b"line 002");
    }

    /// A new outline is one empty headline, as SKPlus starts without a file.
    #[test]
    fn a_new_outline() {
        let mut ed = Editor::new();
        assert_eq!(ed.line_and_level(), Some((1, 1)));
        assert_eq!(ed.window()[0].text, "  ▌");
        assert!(!ed.changed());
        keys(&mut ed, "a enter b");
        let texts: Vec<&[u8]> = ed.lines.iter().map(|h| &h.text[..]).collect();
        assert_eq!(texts, [b"a", b"b"]);
    }

    pub(super) const IN_TEXT: Pasted = Pasted::AtCursor {
        beyond_skplus: false,
    };

    pub(super) fn in_note(lines: usize, headline: bool, too_long: bool) -> Pasted {
        Pasted::InNote {
            lines,
            headline,
            too_long,
            beyond_skplus: false,
        }
    }

    pub(super) fn note_of(ed: &Editor) -> Option<String> {
        let note = ed.current().unwrap().note.clone()?;
        Some(String::from_utf8(note).unwrap())
    }

    /// The text fields of Arg and Search Replace as the program sees them:
    /// the text offered again, typing and `bksp` in it, a paste, `esc`.
    #[test]
    fn search_fields_take_text() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:one enter text:two enter text:one space text:two",
        );
        keys(&mut ed, "c-pgup");
        let field = |ed: &Editor| match ed.prompt() {
            Some(Prompt::Replace {
                text: field,
                with: None,
            }) => String::from_utf8(field.text.clone()).unwrap(),
            Some(Prompt::Replace {
                with: Some(field), ..
            }) => {
                format!("with:{}", String::from_utf8(field.text.clone()).unwrap())
            }
            other => format!("{other:?}"),
        };
        let argument = |ed: &Editor| ed.argument_field().unwrap().text.clone();
        keys(&mut ed, "f10 text:tw down f6 c-y text:x bksp text:o");
        assert_eq!(argument(&ed), b"two");
        assert_eq!(
            ed.key(Key::new(Base::Char('€'), false, false, false)),
            Outcome::NoSuchChar('€')
        );
        assert_eq!(argument(&ed), b"two");
        keys(&mut ed, "f3");
        assert!(!ed.argument_active());
        assert_eq!((ed.line_and_level(), ed.pos()), (Some((2, 1)), 0));

        // A paste appends the first nonempty line. Esc keeps the saved search.
        keys(&mut ed, "f10 text:o");
        assert_eq!(ed.paste("\n  one \nmore"), Ok(Pasted::Field));
        assert_eq!(argument(&ed), b"o  one");
        assert_eq!(ed.paste("caf€"), Err(NotPasted::NoSuchChar('€')));
        assert_eq!(argument(&ed), b"o  one");
        keys(&mut ed, "esc f3");
        assert_eq!((ed.line_and_level(), ed.pos()), (Some((3, 1)), 4));

        // Search Replace asks for two texts, and offers both again.
        keys(&mut ed, "c-pgup c-q a text:two");
        assert_eq!(field(&ed), "two");
        keys(&mut ed, "enter");
        assert_eq!(field(&ed), "with:");
        keys(&mut ed, "text:2 enter");
        assert_eq!(ed.notice(), Some(Notice::Replace));
        // (It asks on at the next place; Q ends it.)
        keys(&mut ed, "y q c-q a");
        assert_eq!(field(&ed), "two");
        keys(&mut ed, "enter");
        assert_eq!(field(&ed), "with:2");
        // `esc` in the second box: nothing is replaced.
        keys(&mut ed, "esc");
        assert!(ed.prompt().is_none() && ed.notice().is_none());
        let texts: Vec<&[u8]> = ed.lines.iter().map(|h| &h.text[..]).collect();
        assert_eq!(texts, [&b"one"[..], b"2", b"one two"]);
        assert!(ed.changed());
        // Without a text to search for, `enter` asks for nothing more.
        let mut ed = Editor::new();
        keys(&mut ed, "text:x c-q a enter");
        assert!(ed.prompt().is_none());
        let mut ed = editor("show-empty");
        keys(&mut ed, "c-q a");
        ed.paste("x").unwrap();
        assert_eq!(field(&ed), "x");
        keys(&mut ed, "enter text:y enter");
        assert!(ed.prompt().is_none() && ed.notice().is_none());
        assert!(ed.headlines().is_empty() && !ed.changed());
    }

    #[test]
    fn retired_find_keys_are_unassigned_in_headlines_and_notes() {
        let mut ed = noted_apples();
        for open_note in [false, true] {
            if open_note {
                keys(&mut ed, "f9");
            }
            let before = ed.to_otl().unwrap();
            for (keys_to_send, key) in [("c-q f", "f"), ("c-q c-f", "c-f"), ("c-l", "c-l")] {
                assert_eq!(
                    keys(&mut ed, keys_to_send).last(),
                    Some(&Outcome::Unknown(Key::parse(key).unwrap()))
                );
                assert!(ed.prompt().is_none() && ed.notice().is_none());
                assert_eq!(ed.note().is_some(), open_note);
                assert_eq!(ed.to_otl().unwrap(), before);
            }
        }
    }

    /// The Search Options: SKPlus's menu, its rows turned over with `enter`.
    #[test]
    fn the_search_options() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:x c-q o");
        assert_eq!(ed.prompt(), Some(&Prompt::Options { row: 0 }));
        let row = |ed: &Editor| match ed.prompt() {
            Some(Prompt::Options { row }) => *row,
            _ => 99,
        };
        let installed = *ed.search_options();
        assert!(installed.ignore_case && installed.global && installed.notes);
        assert!(!installed.whole_words);
        // Four rows. `enter` turns the row's YES or NO over; `down` on the
        // last row goes to the first, and `up` on the first to the last.
        keys(&mut ed, "enter down down enter");
        assert_eq!(row(&ed), 2);
        assert!(!ed.search_options().ignore_case && !ed.search_options().notes);
        keys(&mut ed, "down down");
        assert_eq!(row(&ed), 0);
        keys(&mut ed, "up enter");
        assert_eq!(row(&ed), 3);
        let now = *ed.search_options();
        assert!(now.whole_words && now.global);
        // What SKPlus's menu has besides is not to be had: otled asks before
        // it replaces, and goes on to the outline's end.
        assert!(now.ask && now.times.is_none());
        // Other keys do nothing, digits too, and the outline has not changed.
        keys(&mut ed, "text:5 x f2 c-y bksp");
        assert_eq!((row(&ed), *ed.search_options()), (3, now));
        keys(&mut ed, "esc");
        assert!(ed.prompt().is_none());
        assert!(ed.changed()); // by the x typed at the start only
        assert_eq!(ed.headlines().len(), 1);
        assert_eq!(ed.headlines()[0].text, b"x");
    }

    #[test]
    fn recovery_ignores_siblings_under_another_parent_with_the_same_title() {
        let old = dotted(&["P", ".X", "P", ".X", ".Lost"]);
        let mut now = dotted(&["P", ".X", "P"]);
        let rows = crate::lost::taken_away(&old.lines, &now.lines, "then");
        let lost = rows.iter().find(|r| r.lines[0].text == b"Lost").unwrap();
        assert_eq!(now.bring_back(lost), Some(Back::Under(b"P".to_vec())));
        assert_eq!(shape(&now), ["P", ".X", "P", ".Lost"]);
        keys(&mut now, "a-bksp");
        assert_eq!(shape(&now), ["P", ".X", "P"]);
    }

    #[test]
    fn recovery_prefers_the_nearest_sibling_across_identically_named_parents() {
        let old = dotted(&["P", ".A", "P", ".A", ".B", ".C", "Z"]);
        let mut ed = dotted(&["P", ".A", "P", ".A", ".B", "Z"]);
        let lost = crate::lost::taken_away(&old.lines, &ed.lines, "then");
        assert_eq!(ed.bring_back(&lost[0]), Some(Back::After(b"B".to_vec())));
        assert_eq!(ed.lines, old.lines);
    }

    #[test]
    fn recovery_puts_the_old_note_after_its_renamed_headline_and_children() {
        let mut old = dotted(&["A", "Project 1", ".task", "Z"]);
        old.lines[1].note = Some(b"lost".to_vec());
        let mut ed = dotted(&["A", "Project 2", ".task", "Z"]);
        let lost = crate::lost::taken_away(&old.lines, &ed.lines, "then");
        assert!(lost[0].note_only);
        assert_eq!(
            ed.bring_back(&lost[0]),
            Some(Back::After(b"Project 2".to_vec()))
        );
        assert_eq!(ed.cur, 3);
        assert_eq!(ed.lines[3], old.lines[1]);
    }

    #[test]
    fn recovery_keeps_a_lost_note_next_to_the_right_duplicate() {
        let mut old = dotted(&["Item", "Item", "Z"]);
        old.lines[1].note = Some(b"lost".to_vec());
        let mut ed = dotted(&["Item", "Item", "Z"]);
        let lost = crate::lost::taken_away(&old.lines, &ed.lines, "then");
        assert!(lost[0].note_only);
        assert_eq!(ed.bring_back(&lost[0]), Some(Back::After(b"Item".to_vec())));
        assert_eq!(ed.cur, 2);
    }

    /// A headline that a save took away comes back where it was, as far as
    /// the outline still has the place, and else after the cursor's headline.
    #[test]
    fn a_lost_headline_comes_back_where_it_was() {
        use crate::lost::taken_away;
        let shape = |ed: &Editor| -> Vec<String> {
            let line = |h: &Headline| {
                let text = String::from_utf8(h.text.clone()).unwrap();
                format!("{}{text}", "  ".repeat(h.level))
            };
            ed.headlines().iter().map(line).collect()
        };
        // A top; B kid; C deep; C2 deep; D kid; D2 kid; E top; ...
        let whole = editor("block-copy");
        assert_eq!(
            shape(&whole)[..7],
            [
                "A top",
                "  B kid",
                "    C deep",
                "    C2 deep",
                "  D kid",
                "  D2 kid",
                "E top"
            ]
        );
        let old = whole.headlines().to_vec();
        // A save took B kid away with the two under it.
        let mut ed = editor("block-copy");
        keys(&mut ed, "down kp- c-y y");
        let lost = taken_away(&old, &ed.headlines(), "then");
        assert_eq!(lost.len(), 1);
        assert_eq!(
            (lost[0].below(), lost[0].under.as_deref()),
            (2, Some(&b"A top"[..]))
        );
        ed.set_changed(false);
        keys(&mut ed, "c-pgdn");
        // It was the first under A top: there it goes, and the cursor to it.
        assert_eq!(
            ed.bring_back(&lost[0]),
            Some(Back::Under(b"A top".to_vec()))
        );
        assert_eq!(shape(&ed), shape(&whole));
        assert_eq!(ed.line_and_level(), Some((2, 2)));
        assert!(ed.changed());
        assert!(sound(&ed).is_ok());
        // Again: it only adds, also what is there already.
        assert_eq!(
            ed.bring_back(&lost[0]),
            Some(Back::Under(b"A top".to_vec()))
        );
        assert_eq!(
            shape(&ed)[1..5],
            ["  B kid", "    C deep", "    C2 deep", "  B kid"]
        );
        // D2 kid goes after D kid and all under it, the nearest before it that
        // is still there.
        let mut ed = editor("block-copy");
        keys(&mut ed, "down down down down down c-y");
        let lost = taken_away(&old, &ed.headlines(), "then");
        assert!(lost[0]
            .after
            .iter()
            .map(Vec::as_slice)
            .eq([&b"D kid"[..], b"B kid"]));
        keys(&mut ed, "c-pgup");
        assert_eq!(
            ed.bring_back(&lost[0]),
            Some(Back::After(b"D kid".to_vec()))
        );
        assert_eq!(shape(&ed), shape(&whole));
        assert_eq!(ed.line_and_level(), Some((6, 2)));
        // Without D kid it goes after B kid, and all under that.
        keys(&mut ed, "up c-y down");
        assert_eq!(
            shape(&ed)[1..6],
            ["  B kid", "    C deep", "    C2 deep", "  D2 kid", "E top"]
        );
        assert_eq!(
            ed.bring_back(&lost[0]),
            Some(Back::After(b"B kid".to_vec()))
        );
        assert_eq!(
            shape(&ed)[1..6],
            [
                "  B kid",
                "    C deep",
                "    C2 deep",
                "  D2 kid",
                "  D2 kid"
            ]
        );
        // The first headline of all goes to the outline's start.
        let mut ed = editor("block-copy");
        keys(&mut ed, "c-kp- c-y y c-kp+");
        let lost = taken_away(&old, &ed.headlines(), "then");
        assert_eq!((lost.len(), lost[0].below()), (1, 5));
        keys(&mut ed, "c-pgdn");
        assert_eq!(ed.bring_back(&lost[0]), Some(Back::AtStart));
        assert_eq!(shape(&ed), shape(&whole));
        assert_eq!(ed.line_and_level(), Some((1, 1)));
        // What was brought back is one change: `a-bksp` takes it away again.
        let with = ed.headlines().len();
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!(ed.headlines().len(), with - 6);
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::Done]);
        assert_eq!(shape(&ed), shape(&whole));
        // What it was under is gone, and so is what was before it: it goes
        // after the cursor's headline and all under that, at that level.
        let mut ed = editor("block-copy");
        keys(&mut ed, "down down c-y");
        let deep = taken_away(&old, &ed.headlines(), "then");
        assert_eq!(deep[0].under.as_deref(), Some(&b"B kid"[..]));
        keys(&mut ed, "up c-y up");
        assert_eq!(shape(&ed)[..3], ["A top", "  C2 deep", "  D kid"]);
        assert_eq!(ed.bring_back(&deep[0]), Some(Back::AfterCursor));
        assert_eq!(shape(&ed)[2..6], ["  D kid", "  D2 kid", "C deep", "E top"]);
        assert_eq!(ed.line_and_level(), Some((5, 1)));
        assert!(sound(&ed).is_ok());
        // Under a closed headline: that one is opened, so that it shows.
        let mut ed = editor("block-copy");
        keys(&mut ed, "down down c-y up kp- c-pgdn");
        assert_eq!(
            ed.bring_back(&deep[0]),
            Some(Back::Under(b"B kid".to_vec()))
        );
        assert_eq!(shape(&ed), shape(&whole));
        assert_eq!(ed.line_and_level(), Some((3, 3)));
        // A note that lost a line: the headline as it was goes after itself.
        let mut ed = editor("enter-noted");
        let old = ed.headlines().to_vec();
        let noted = old.iter().position(|h| h.note.is_some()).unwrap();
        keys(&mut ed, "c-pgup");
        for _ in 0..noted {
            keys(&mut ed, "down");
        }
        keys(&mut ed, "f9 c-y esc");
        let lost = taken_away(&old, &ed.headlines(), "then");
        assert_eq!(lost.len(), 1);
        assert!(lost[0].note_only);
        let before = ed.headlines().len();
        assert!(matches!(ed.bring_back(&lost[0]), Some(Back::After(_))));
        assert_eq!(ed.headlines().len(), before + 1);
        let back = ed.current().unwrap();
        assert_eq!(
            (&back.text, &back.note),
            (&old[noted].text, &old[noted].note)
        );
        assert!(sound(&ed).is_ok());
        // Not while a note's window is open.
        keys(&mut ed, "f9");
        assert_eq!(ed.bring_back(&lost[0]), None);
    }

    /// `c-d` asks the program for the time and date, and `Editor::date`
    /// puts the text at the cursor. What SKPlus does with its own
    /// is in the recordings (`date-...`, `note-date`).
    #[test]
    fn the_date_goes_in_at_the_cursor() {
        let texts = |ed: &Editor| -> Vec<String> {
            let lines = ed.lines.iter();
            lines
                .map(|h| String::from_utf8(h.text.clone()).unwrap())
                .collect()
        };
        let date = "20261205_1146 Sat ";
        let mut ed = Editor::new();
        keys(&mut ed, "text:abc enter text:def c-pgup right");
        ed.set_changed(false);
        // The keys only ask; nothing has changed yet.
        assert_eq!(keys(&mut ed, "c-d"), [Outcome::Date]);
        assert!(matches!(keys(&mut ed, "c-q t")[1], Outcome::Unknown(_)));
        assert!(!ed.changed());
        // At the cursor, which goes behind it.
        assert_eq!(ed.date(date), Outcome::Done);
        assert_eq!(texts(&ed), ["a20261205_1146 Sat bc", "def"]);
        assert_eq!(ed.cursor_col(), 3 + 1 + date.len());
        assert!(ed.changed());
        // It is one change.
        keys(&mut ed, "a-bksp");
        assert_eq!(texts(&ed), ["abc", "def"]);
        keys(&mut ed, "as-bksp");
        assert_eq!(texts(&ed), ["a20261205_1146 Sat bc", "def"]);
        assert_eq!(ed.cursor_col(), 3 + 1 + date.len());
        // A headline without room for all of it gets none of it.
        keys(&mut ed, "ins down");
        ed.lines[1].text = vec![b'x'; MAX_HEADLINE_CHARS - date.len() + 1];
        keys(&mut ed, "end");
        ed.set_changed(false);
        assert_eq!(ed.date(date), Outcome::Full);
        assert!(!ed.changed());
        // At a headline's end the text keeps no space, and the cursor is behind it.
        keys(&mut ed, "bksp");
        assert_eq!(ed.date(date), Outcome::Done);
        assert_eq!(ed.headlines()[1].text.len(), MAX_HEADLINE_CHARS - 1);
        assert_eq!(ed.pos(), MAX_HEADLINE_CHARS);
        // In a note, at the cursor.
        keys(&mut ed, "c-pgup f9 text:on space");
        assert_eq!(keys(&mut ed, "c-d"), [Outcome::Date]);
        assert_eq!(ed.date(date), Outcome::Done);
        assert_eq!(ed.note().unwrap().window()[0], "on 20261205_1146 Sat");
        assert_eq!(ed.note().unwrap().line_and_col(), (1, 22));
        assert_eq!(texts(&ed).len(), 2);
    }

    /// An outline for the searches in notes: "apple pie" with a note of three
    /// lines, "pear", and "last apple" with a note. The cursor is at its start.
    fn noted_apples() -> Editor {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:apple space text:pie enter text:pear enter text:last space text:apple c-pgup",
        );
        ed.lines[0].note = Some(b"red apple\r\nno fruit here\r\ngreen apple and apple".to_vec());
        ed.lines[2].note = Some(b"x".to_vec());
        ed.set_changed(false);
        ed
    }

    /// Where the cursor is: the headline, and the place in its text, or the
    /// line of the open note and the place in it.
    fn place(ed: &Editor) -> (usize, Option<usize>, usize) {
        match ed.note() {
            Some(note) => (ed.cur, Some(note.place().0), note.place().1),
            None => (ed.cur, None, ed.pos()),
        }
    }

    fn note_text(ed: &Editor, i: usize) -> String {
        String::from_utf8(ed.headlines()[i].note.clone().unwrap_or_default()).unwrap()
    }

    fn forward_find(text: &str, found: bool) -> Outcome {
        Outcome::Find {
            direction: Direction::Forward,
            text: text.into(),
            regex: false,
            found,
        }
    }

    /// Find visits the note after its headline, then moves to the next headline.
    #[test]
    fn a_search_goes_through_the_notes() {
        let mut ed = noted_apples();
        keys(&mut ed, "end f10 text:apple f4");
        assert_eq!(place(&ed), (0, None, 0));
        keys(&mut ed, "f3");
        assert_eq!(place(&ed), (0, Some(0), 4));
        assert_eq!(ed.note().map(Note::line_and_col), Some((1, 5)));
        keys(&mut ed, "f3");
        assert_eq!(place(&ed), (0, Some(2), 6));
        keys(&mut ed, "f3");
        assert_eq!(place(&ed), (0, Some(2), 16));
        keys(&mut ed, "f3");
        assert_eq!(place(&ed), (2, None, 5));
        assert_eq!(keys(&mut ed, "f3"), [forward_find("apple", false)]);
        assert!(!ed.changed());

        keys(&mut ed, "c-pgup f3 esc f3");
        assert_eq!(place(&ed), (0, Some(2), 6));
        let outcomes = keys(&mut ed, "esc f10 text:fruit f3");
        assert_eq!(outcomes.last(), Some(&forward_find("fruit", false)));
        keys(&mut ed, "c-pgup f10 text:apple f3 esc f10 text:fruit f3");
        assert_eq!(place(&ed), (0, Some(1), 3));
        keys(&mut ed, "esc f10 text:apple f4");
        assert_eq!(place(&ed), (0, Some(0), 4));
        keys(&mut ed, "esc c-pgup f3 down down home esc f3");
        assert_eq!(place(&ed), (0, Some(2), 6));
        keys(&mut ed, "esc down up f3");
        assert_eq!(place(&ed), (0, Some(0), 4));
        keys(&mut ed, "esc f9 down down esc f3");
        assert_eq!(place(&ed), (0, Some(0), 4));
        keys(&mut ed, "down home f3");
        assert_eq!(place(&ed), (0, Some(2), 6));
        let outcomes = keys(&mut ed, "esc c-pgup f10 text:apple space text:no f3");
        assert_eq!(outcomes.last(), Some(&forward_find("apple no", false)));
    }

    /// The Search Options hold for notes as for headlines, and *Include Notes* NO
    /// leaves the notes out, as SKPlus does.
    #[test]
    fn the_options_of_a_search_in_notes() {
        let mut ed = noted_apples();
        keys(&mut ed, "c-q o down down enter esc f10 text:apple f3");
        assert!(!ed.search_options().notes);
        assert_eq!(place(&ed), (2, None, 5));
        // The Search Options open from inside a note too, and give it back.
        let mut ed = noted_apples();
        keys(&mut ed, "f9 down c-q o");
        assert!(matches!(ed.prompt(), Some(Prompt::Options { row: 0, .. })));
        keys(&mut ed, "down down enter esc");
        assert!(!ed.search_options().notes && ed.prompt().is_none());
        assert_eq!(place(&ed), (0, Some(1), 0));
        // Capitals count in a note too, and so do whole words.
        let mut ed = noted_apples();
        ed.lines[0].note = Some(b"pineapple, Apple\r\nan apple".to_vec());
        keys(
            &mut ed,
            "down c-q o enter esc c-pgup right f10 text:apple f3",
        );
        assert_eq!(place(&ed), (0, Some(0), 4));
        keys(&mut ed, "f3");
        assert_eq!(place(&ed), (0, Some(1), 3));
        keys(
            &mut ed,
            "esc c-pgup right c-q o enter down down down enter esc f3",
        );
        assert_eq!(place(&ed), (0, Some(0), 11));
        // A hidden headline and its note are both searched.
        let mut ed = noted_apples();
        keys(&mut ed, "down down tab up kp- up right");
        assert_eq!(ed.window().len(), 2);
        ed.lines[2].note = Some(b"an apple under pear".to_vec());
        keys(&mut ed, "f10 text:apple f3 f3 f3");
        assert_eq!(place(&ed), (0, Some(2), 16));
        keys(&mut ed, "esc f3");
        assert_eq!(place(&ed), (2, None, 5));
        keys(&mut ed, "f3");
        assert_eq!(place(&ed), (2, Some(0), 3));
        assert_eq!(ed.window().len(), 3);
        // Marking a block alone does not exclude unmarked notes.
        let mut ed = noted_apples();
        keys(&mut ed, "down down c-k l c-pgup f10 text:apple f3");
        assert_eq!(place(&ed), (0, Some(0), 4));
    }

    /// Replacements stay out of link targets, in headlines and notes, while
    /// labels and surrounding prose are still replaced.
    #[test]
    fn a_replacement_leaves_link_targets_alone() {
        let text = b"apple [apple] https://a.example/apple apple";
        let mut ed = Editor::new();
        ed.lines[0].text = text.to_vec();
        ed.lines[0].note = Some(text.to_vec());
        // A replacement whose length changes shifts the later target spans.
        keys(&mut ed, "c-q a text:apple enter text:plums enter");
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(6)]);
        let want = b"plums [plums] https://a.example/apple plums";
        assert_eq!(ed.lines[0].text, want);
        assert_eq!(note_text(&ed, 0), String::from_utf8(want.to_vec()).unwrap());
        // A match that starts in prose and reaches into the target is skipped.
        let mut ed = Editor::new();
        ed.lines[0].text = b"see [label] https://a.example/x".to_vec();
        keys(
            &mut ed,
            "c-q a text:label] space text:https enter text:no enter",
        );
        assert_eq!(keys(&mut ed, "a"), [Outcome::Done]);
        assert_eq!(ed.lines[0].text, b"see [label] https://a.example/x");
    }

    /// *Search Replace* in a note asks with the note's window open and tells
    /// the place; the note's undo takes a replacement back.
    #[test]
    fn a_replacement_in_a_note() {
        let mut ed = noted_apples();
        keys(&mut ed, "c-q a text:apple enter text:fig enter");
        // The headline's text first, where the row tells the place.
        assert_eq!(ed.notice(), Some(Notice::Replace));
        assert_eq!((place(&ed), ed.note_asked()), ((0, None, 0), None));
        assert!(ed.window()[0].asked.is_some());
        keys(&mut ed, "y");
        // Then the note: its window opens, and tells the place.
        assert_eq!(ed.notice(), Some(Notice::Replace));
        assert_eq!(place(&ed), (0, Some(0), 4));
        assert_eq!(ed.note_asked(), Some((0, 4..9)));
        keys(&mut ed, "y");
        assert_eq!(
            note_text(&ed, 0),
            "red fig\r\nno fruit here\r\ngreen apple and apple"
        );
        assert_eq!(ed.note_asked(), Some((2, 6..11)));
        keys(&mut ed, "n");
        assert_eq!(ed.note_asked(), Some((2, 16..21)));
        keys(&mut ed, "y");
        // On to the next headline: the note's window closes.
        assert_eq!(ed.notice(), Some(Notice::Replace));
        assert_eq!((place(&ed), ed.note_asked()), ((2, None, 5), None));
        // Q ends it, and the editor says in how many places it replaced.
        assert_eq!(keys(&mut ed, "q"), [Outcome::Replaced(3)]);
        assert_eq!(
            note_text(&ed, 0),
            "red fig\r\nno fruit here\r\ngreen apple and fig"
        );
        assert_eq!(ed.headlines()[0].text, b"fig pie");
        assert!(ed.changed() && ed.notice().is_none());
        // The note's undo takes back a replacement, the latest first, also
        // one made while the note's window was closed (below).
        keys(&mut ed, "c-pgup f9 a-bksp");
        assert_eq!(
            note_text(&ed, 0),
            "red fig\r\nno fruit here\r\ngreen apple and apple"
        );
        keys(&mut ed, "a-bksp");
        assert_eq!(
            note_text(&ed, 0),
            "red apple\r\nno fruit here\r\ngreen apple and apple"
        );
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::NothingToUndo]);
        // A at the first question: every place, in notes whose windows are
        // closed too. The cursor goes behind the last replacement, here in a
        // note.
        let mut ed = noted_apples();
        ed.lines[2].note = Some(b"an apple".to_vec());
        keys(&mut ed, "c-q a text:apple enter text:plum enter");
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(6)]);
        assert_eq!(ed.headlines()[0].text, b"plum pie");
        assert_eq!(
            note_text(&ed, 0),
            "red plum\r\nno fruit here\r\ngreen plum and plum"
        );
        assert_eq!(ed.headlines()[2].text, b"last plum");
        assert_eq!(note_text(&ed, 2), "an plum");
        assert_eq!(place(&ed), (2, Some(0), 7));
        assert!(ed.notice().is_none());
        keys(&mut ed, "a-bksp esc c-pgup f9 a-bksp");
        assert_eq!(note_text(&ed, 2), "an apple");
        assert_eq!(
            note_text(&ed, 0),
            "red plum\r\nno fruit here\r\ngreen plum and apple"
        );
        // After a No, A takes the places that are left.
        let mut ed = noted_apples();
        keys(&mut ed, "c-q a text:apple enter text:fig enter n");
        assert_eq!(ed.note_asked(), Some((0, 4..9)));
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(4)]);
        assert_eq!(ed.headlines()[0].text, b"apple pie");
        assert_eq!(
            note_text(&ed, 0),
            "red fig\r\nno fruit here\r\ngreen fig and fig"
        );
        assert_eq!(ed.headlines()[2].text, b"last fig");
        assert_eq!(place(&ed), (2, None, 8));
        // A note that a replacement leaves without text is no note.
        let mut ed = noted_apples();
        keys(&mut ed, "c-q a text:x enter enter");
        assert_eq!(place(&ed), (2, Some(0), 0));
        assert_eq!(keys(&mut ed, "y"), [Outcome::Replaced(1)]);
        assert_eq!(ed.headlines()[2].note, None);
    }

    #[test]
    fn deleting_between_cr_and_lf_keeps_search_and_undo_on_the_right_rows() {
        for answers in ["y y", "a"] {
            let mut ed = Editor::new();
            ed.lines[0].note = Some(b"\rX\nX\r\nsentinel".to_vec());
            keys(&mut ed, "c-q a X enter enter");
            assert_eq!(keys(&mut ed, answers).last(), Some(&Outcome::Replaced(2)));
            assert_eq!(note_text(&ed, 0), "\r\n\r\nsentinel");
            assert_eq!(place(&ed), (0, Some(1), 0));
            keys(&mut ed, "esc f9 a-bksp");
            assert_eq!(note_text(&ed, 0), "\r\nX\r\nsentinel");
            keys(&mut ed, "a-bksp");
            assert_eq!(note_text(&ed, 0), "\rX\nX\r\nsentinel");
            keys(&mut ed, "as-bksp");
            assert_eq!(place(&ed), (0, Some(1), 0));
            keys(&mut ed, "as-bksp");
            assert_eq!(note_text(&ed, 0), "\r\n\r\nsentinel");
        }
    }

    #[test]
    fn replace_all_in_a_maximum_length_imported_line_keeps_individual_undo() {
        let mut ed = Editor::new();
        ed.lines[0].note = Some(vec![b'x'; MAX_NOTE_BYTES]);
        keys(&mut ed, "c-q a x enter y enter");
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(MAX_NOTE_BYTES)]);
        assert_eq!(
            ed.lines[0].note.as_deref(),
            Some(&[b'y'; MAX_NOTE_BYTES][..])
        );
        keys(&mut ed, "a-bksp");
        assert!(ed.lines[0].note.as_ref().unwrap().ends_with(b"yyx"));
        keys(&mut ed, "as-bksp esc a-bksp");
        assert!(ed.lines[0].note.as_deref() == Some(&[b'x'; MAX_NOTE_BYTES][..]));
    }

    /// Inside a note's window *Search Replace* starts at the cursor, whatever
    /// *Global Search* says, and goes on through the outline from there.
    #[test]
    fn a_replace_from_inside_a_note_starts_at_its_cursor() {
        let mut ed = noted_apples();
        assert!(ed.search_options().global);
        keys(
            &mut ed,
            "f9 down down c-q a text:apple enter text:fig enter",
        );
        assert_eq!(ed.note_asked(), Some((2, 6..11)));
        // It goes on in the note, and from the note to the headlines after it.
        keys(&mut ed, "y");
        assert_eq!(
            note_text(&ed, 0),
            "red apple\r\nno fruit here\r\ngreen fig and apple"
        );
        assert_eq!(ed.note_asked(), Some((2, 14..19)));
        keys(&mut ed, "n");
        assert_eq!(ed.notice(), Some(Notice::Replace));
        assert_eq!(place(&ed), (2, None, 5));
        assert!(ed.window()[2].asked.is_some());
        // No more places: the command ends where it is.
        assert_eq!(keys(&mut ed, "n"), [Outcome::Replaced(1)]);
        assert!(ed.notice().is_none());
        assert_eq!(place(&ed), (2, None, 5));
        // Another replacement in a note starts at the note's cursor. After a
        // Q it asks about the same place again, as in the outline.
        keys(&mut ed, "c-pgup f9 down down c-q a enter enter");
        assert_eq!(ed.note_asked(), Some((2, 14..19)));
        keys(&mut ed, "q c-q a enter enter");
        assert_eq!(ed.note_asked(), Some((2, 14..19)));
        // From the outline it starts at the first headline, as SKPlus's does.
        keys(&mut ed, "q esc c-q a enter enter");
        assert_eq!((place(&ed), ed.note_asked()), ((0, None, 0), None));
        assert!(ed.window()[0].asked.is_some());
    }

    /// A replacement can grow a note line past 248 characters.
    #[test]
    fn a_replacement_can_grow_a_note_line_past_248() {
        let mut ed = noted_apples();
        let line = format!("{}ab ab", "x".repeat(242));
        ed.lines[0].note = Some(format!("ab\r\n{line}").into_bytes());
        keys(&mut ed, "c-q a text:b enter text:cd enter");
        assert_eq!(ed.note_asked(), Some((0, 1..2)));
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(3)]);
        assert_eq!(
            note_text(&ed, 0),
            format!("acd\r\n{}acd acd", "x".repeat(242))
        );
    }

    /// A replacement that the note as a whole has no room for is not made,
    /// and the command ends at the place.
    #[test]
    fn a_replacement_that_a_note_has_no_room_for() {
        // The note as a whole: MAX_NOTE_BYTES are all it holds.
        let mut ed = noted_apples();
        let mut lines = vec!["y".repeat(98); 1310];
        lines.last_mut().unwrap().push_str(&"z".repeat(36));
        let note = format!("{}\r\nabcdefghijklmn apple", lines.join("\r\n"));
        assert_eq!(note.len(), MAX_NOTE_BYTES - 15);
        ed.lines[1].note = Some(note.clone().into_bytes());
        keys(&mut ed, "down c-q o down enter esc");
        let long = "z".repeat(21);
        let outcomes = keys(
            &mut ed,
            &format!("c-q a text:apple enter text:{long} enter y"),
        );
        assert_eq!(outcomes.last(), Some(&Outcome::ReplaceNoteFull));
        assert_eq!(note_text(&ed, 1), note);
        assert_eq!(
            keys(&mut ed, "c-q a enter enter y").last(),
            Some(&Outcome::ReplaceNoteFull)
        );
        keys(&mut ed, "c-q a enter text:12345678901234567890 enter");
        assert_eq!(keys(&mut ed, "y"), [Outcome::Done]);
        assert_eq!(
            ed.headlines()[1].note.as_ref().map(Vec::len),
            Some(MAX_NOTE_BYTES)
        );
    }

    /// The question of *Search Replace* has two answers that SKPlus's does not
    /// have, and the place it asks about is told for the window to set off.
    #[test]
    fn the_replace_question_takes_a_and_q_and_tells_its_place() {
        let asked = |ed: &Editor| -> Vec<Option<Range<usize>>> {
            ed.window().into_iter().map(|row| row.asked).collect()
        };
        let texts = |ed: &Editor| -> Vec<String> {
            let lines = ed.lines.iter();
            lines
                .map(|h| String::from_utf8(h.text.clone()).unwrap())
                .collect()
        };
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:apple space text:or space text:apple enter text:an space text:apple enter text:pear c-pgup",
        );
        ed.set_changed(false);
        assert_eq!(asked(&ed), [None, None, None]);
        // The place asked about: the columns of the window with the text found.
        keys(&mut ed, "c-q a text:apple enter text:fig enter");
        assert_eq!(ed.notice(), Some(Notice::Replace));
        assert_eq!(ed.notice().map(Notice::said), Some("Replace (Y/N/A/Q)?"));
        assert_eq!(asked(&ed), [Some(3..8), None, None]);
        // Q ends the command as `esc` does: nothing is replaced, nothing is
        // said, and the next key is a key in the outline.
        assert_eq!(keys(&mut ed, "q"), [Outcome::Done]);
        assert!(ed.notice().is_none() && !ed.changed());
        assert_eq!(asked(&ed), [None, None, None]);
        assert_eq!(texts(&ed)[0], "apple or apple");
        assert_eq!(keys(&mut ed, "down up").len(), 2);
        // A replaces here and at every place after it, and asks no more. The
        // cursor is behind the last.
        keys(&mut ed, "c-q a enter text:fig enter");
        assert_eq!(keys(&mut ed, "A"), [Outcome::Replaced(3)]);
        assert_eq!(texts(&ed), ["fig or fig", "an fig", "pear"]);
        assert!(ed.notice().is_none() && ed.changed());
        assert_eq!((ed.cur, ed.pos()), (1, 6));
        // After a No the question comes again at the next place, and A
        // takes the places that are left.
        keys(&mut ed, "c-q a text:fig enter text:plum enter n");
        assert_eq!(asked(&ed), [Some(10..13), None, None]);
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(2)]);
        assert_eq!(texts(&ed), ["fig or plum", "an plum", "pear"]);
        // Y replaces and goes on to the next place. After the last the
        // command ends, and the editor says in how many places it replaced;
        // nothing is said of a search string not found.
        keys(&mut ed, "c-q a text:plum enter text:kiwi enter");
        assert_eq!(asked(&ed), [Some(10..14), None, None]);
        assert_eq!(keys(&mut ed, "y"), [Outcome::Done]);
        assert_eq!(asked(&ed), [None, Some(6..10), None]);
        assert_eq!(keys(&mut ed, "y"), [Outcome::Replaced(2)]);
        assert_eq!(texts(&ed), ["fig or kiwi", "an kiwi", "pear"]);
        assert!(ed.notice().is_none());
        assert_eq!((ed.cur, ed.pos()), (1, 7));
        // All answered No: nothing to say. No place at all: SKPlus's words.
        assert_eq!(
            keys(&mut ed, "c-q a text:kiwi enter enter n n").last(),
            Some(&Outcome::Done)
        );
        assert!(ed.notice().is_none());
        keys(&mut ed, "c-q a text:quince enter enter");
        assert_eq!(ed.notice(), Some(NOT_FOUND));
        keys(&mut ed, "x");
        // A place that has no room ends it there, with what was replaced
        // before it left so.
        let mut ed = Editor::new();
        keys(&mut ed, "text:ab enter");
        ed.lines[1].text = "ab "
            .repeat((MAX_HEADLINE_CHARS - 1) / 3)
            .trim_end()
            .as_bytes()
            .to_vec();
        keys(&mut ed, "c-pgup c-q a text:b enter text:xyz enter");
        assert_eq!(keys(&mut ed, "a"), [Outcome::ReplaceFull]);
        assert_eq!(texts(&ed)[0], "axyz");
        assert_eq!(ed.headlines()[1].text.len(), MAX_HEADLINE_CHARS);
        assert_eq!((ed.cur, ed.pos()), (1, 6));
        assert!(ed.notice().is_none());
    }

    /// A replacement that the headline has no room for is not made, and the
    /// command stops there (SKPlus cuts the headline off instead).
    #[test]
    fn a_labelled_link_hides_its_url_and_keeps_the_label_editable() {
        let mut ed = Editor::new();
        let url = "https://a.example/x";
        let raw = format!("Read [article] {url} today");
        ed.lines[0].text = raw.clone().into_bytes();
        assert!(ed.window()[0].text.ends_with("Read [article] today"));
        assert!(!ed.window()[0].text.contains("https://"));
        // The cursor goes from just before `]` to just after the URL, with no
        // stop inside it; the display column is the same either way.
        ed.set_pos(13);
        assert_eq!(ed.cursor_col(), 3 + 13);
        keys(&mut ed, "right");
        assert_eq!(ed.pos(), 15 + url.len());
        assert_eq!(ed.cursor_col(), 3 + 14);
        keys(&mut ed, "left");
        assert_eq!(ed.pos(), 13);
        // Typing just after a concealed link adds a separator so its URL is
        // not extended.
        ed.set_pos(15 + url.len());
        keys(&mut ed, "text:Z");
        assert_eq!(
            String::from_utf8(ed.lines[0].text.clone()).unwrap(),
            format!("Read [article] {url} Z today")
        );
        assert!(ed.window()[0].text.ends_with("Read [article] Z today"));
        // Backspace just after the link keeps the link and removes the
        // visible space before its label.
        let mut ed = Editor::new();
        ed.lines[0].text = raw.clone().into_bytes();
        ed.set_pos(15 + url.len());
        keys(&mut ed, "bksp");
        assert_eq!(
            String::from_utf8(ed.lines[0].text.clone()).unwrap(),
            format!("Rea [article] {url} today")
        );
        assert!(ed.window()[0].text.ends_with("Rea [article] today"));
        // Emptying a one-character label leaves the URL as plain text.
        let mut ed = Editor::new();
        ed.lines[0].text = format!("Read [x] {url}").into_bytes();
        ed.set_pos(7);
        keys(&mut ed, "bksp");
        assert_eq!(
            String::from_utf8(ed.lines[0].text.clone()).unwrap(),
            format!("Read {url}")
        );
        assert!(!ed.lines[0].text.contains(&b'['));
        // `a-u` leaves the label as plain text.
        let mut ed = Editor::new();
        ed.lines[0].text = raw.clone().into_bytes();
        ed.set_pos(8);
        keys(&mut ed, "a-u");
        assert_eq!(
            String::from_utf8(ed.lines[0].text.clone()).unwrap(),
            "Read article today"
        );
        // `a-e` edits the target, and `a-v` reveals and hides URLs.
        let mut ed = Editor::new();
        ed.lines[0].text = raw.clone().into_bytes();
        ed.set_pos(8);
        keys(&mut ed, "a-e");
        assert!(matches!(ed.prompt(), Some(Prompt::Link { .. })));
        keys(&mut ed, "text:https://b.example/y enter");
        assert_eq!(
            String::from_utf8(ed.lines[0].text.clone()).unwrap(),
            "Read [article] https://b.example/y today"
        );
        assert!(ed.window()[0].text.ends_with("Read [article] today"));
        keys(&mut ed, "a-v");
        assert!(ed.window()[0]
            .text
            .ends_with("Read [article] https://b.example/y today"));
        keys(&mut ed, "a-v");
        assert!(ed.window()[0].text.ends_with("Read [article] today"));
    }

    fn with_link(text: &[u8], in_note: bool) -> Editor {
        let mut h = Headline::empty(0, false);
        if in_note {
            h.note = Some(text.to_vec());
        } else {
            h.text = text.to_vec();
        }
        let mut ed = Editor::with(vec![h]);
        if in_note {
            keys(&mut ed, "f9");
        }
        ed
    }

    #[test]
    fn link_commands_respect_read_only_and_keep_original_cp437_bytes() {
        for note in [false, true] {
            let raw = b"[x] /caf\x82";
            let mut ed = with_link(raw, note);
            keys(&mut ed, "a-e enter");
            assert_eq!(ed.argument_line(ed.cursor_place()), raw);
            assert!(!ed.changed());
            keys(&mut ed, "a-e end text:s enter");
            assert_eq!(ed.argument_line(ed.cursor_place()), b"[x] /caf\x82s");
            keys(&mut ed, "a-bksp");
            assert_eq!(ed.argument_line(ed.cursor_place()), raw);
            keys(&mut ed, "a-e text:/other");
            ed.make_read_only();
            assert_eq!(keys(&mut ed, "enter"), [Outcome::ReadOnly]);
            assert_eq!(
                keys(&mut ed, "a-u a-e"),
                [Outcome::ReadOnly, Outcome::ReadOnly]
            );
            assert!(ed.prompt().is_none());
            assert_eq!(ed.argument_line(ed.cursor_place()), raw);
            keys(&mut ed, "a-v");
            assert!(ed.reveal);
        }
    }

    #[test]
    fn link_edits_survive_saving_and_keep_note_and_outline_undo() {
        let raw = b"[x] /old";
        for (cmd, after) in [("a-u", "x"), ("a-e text:/new enter", "[x] /new")] {
            let mut ed = with_link(raw, true);
            keys(&mut ed, cmd);
            assert!(ed.changed());
            for close in [false, true] {
                if close {
                    keys(&mut ed, "esc");
                }
                let reopened = Editor::from_otl(&ed.to_otl().unwrap()).unwrap();
                assert_eq!(reopened.lines[0].note_bytes(), after.as_bytes());
            }
            keys(&mut ed, "f9 a-bksp");
            assert_eq!(ed.lines[0].note_bytes(), raw);
            keys(&mut ed, "as-bksp esc a-bksp");
            assert_eq!(ed.lines[0].note_bytes(), raw);
            keys(&mut ed, "as-bksp");
            assert_eq!(ed.lines[0].note_bytes(), after.as_bytes());
        }
        // Editing a target in a prompt belongs to the same note visit.
        let mut ed = with_link(raw, true);
        keys(&mut ed, "right text:y a-e text:/new enter esc a-bksp");
        assert_eq!(ed.lines[0].note_bytes(), raw);
    }

    #[test]
    fn link_edits_respect_capacity_including_the_inserted_separator() {
        let mut full = b"[x] /a ".to_vec();
        full.resize(MAX_FIELD_BYTES, b'z');
        for note in [false, true] {
            let mut ed = with_link(&full, note);
            keys(&mut ed, "a-e text:/ab");
            assert_eq!(
                keys(&mut ed, "enter"),
                [if note {
                    Outcome::NoteFull
                } else {
                    Outcome::Full
                }]
            );
            assert!(!ed.changed());
            assert_eq!(ed.argument_line(ed.cursor_place()), full);
            ed.to_otl().unwrap();
        }
        let mut raw = vec![b'a'; MAX_HEADLINE_CHARS - 8];
        raw.extend_from_slice(b" [x] /a");
        let mut ed = with_link(&raw, false);
        keys(&mut ed, "end");
        ed.import_clipboard("z").unwrap();
        assert_eq!(keys(&mut ed, "z ins"), [Outcome::Full, Outcome::Full]);
        assert_eq!(ed.date("z"), Outcome::Full);
        assert!(!ed.changed());
        assert!(matches!(
            ed.paste("z"),
            Ok(Pasted::InNote { too_long: true, .. })
        ));
        assert_eq!(ed.text(), raw);
        assert_eq!(ed.lines[0].note_bytes(), b"z");
        ed.to_otl().unwrap();
    }

    #[test]
    fn edits_beside_a_hidden_target_preserve_its_separator() {
        for note in [false, true] {
            let raw = b"[x] /file next";
            for moves in ["", "right right", "right right right"] {
                let mut ed = with_link(raw, note);
                keys(&mut ed, moves);
                keys(&mut ed, "del");
                assert_eq!(ed.argument_line(ed.cursor_place()), b"[x] /file ext");
                keys(&mut ed, "a-bksp");
                assert_eq!(ed.argument_line(ed.cursor_place()), raw);
            }
            let mut ed = with_link(raw, note);
            keys(&mut ed, "right right right right bksp");
            assert_eq!(ed.argument_line(ed.cursor_place()), raw);
            ed.paste("more").unwrap();
            assert_eq!(ed.argument_line(ed.cursor_place()), b"[x] /file more next");
            keys(&mut ed, "a-bksp");
            ed.import_clipboard("more").unwrap();
            keys(&mut ed, "ins");
            assert_eq!(ed.argument_line(ed.cursor_place()), b"[x] /file more next");
            keys(&mut ed, "a-bksp");
            ed.paste(" more").unwrap();
            assert_eq!(ed.argument_line(ed.cursor_place()), b"[x] /file more next");
            let mut ed = with_link(b"[x] /file, next", note);
            keys(&mut ed, "c-del");
            assert_eq!(ed.argument_line(ed.cursor_place()), raw);
            let adjacent = b"[x] /one [y] /two";
            let mut ed = with_link(adjacent, note);
            keys(&mut ed, "del c-del right right right del c-del");
            assert_eq!(ed.argument_line(ed.cursor_place()), adjacent);
            let mut ed = with_link(b"abc[", note);
            keys(&mut ed, "end c-bksp");
            assert!(ed.argument_line(ed.cursor_place()).is_empty());
        }
    }

    #[test]
    fn a_cut_or_join_cannot_append_the_suffix_to_a_concealed_target() {
        let raw = b"[x] /file next";
        for note in [false, true] {
            let mut ed = with_link(raw, note);
            keys(&mut ed, "right right right f10 right del");
            assert_eq!(ed.argument_line(ed.cursor_place()), raw);
            keys(&mut ed, "home right right right f10 right right kp-");
            assert_eq!(ed.argument_line(ed.cursor_place()), b"[x] /file ext");
        }
        for cmd in ["end del", "down home bksp", "end f10 right del"] {
            let mut ed = with_link(b"[x] /file\r\nnext", true);
            keys(&mut ed, cmd);
            assert_eq!(ed.lines[0].note_bytes(), raw, "{cmd}");
        }
        let mut ed = dotted(&["[x] /file", "next"]);
        keys(&mut ed, "end c-del");
        assert_eq!(ed.text(), raw);
        assert_eq!(ed.lines.len(), 1);
    }

    #[test]
    fn directional_find_checks_the_candidate_note_for_hidden_urls() {
        let mut ed = dotted(&["first", "second"]);
        ed.lines[0].note = Some(b"[x] /two two".to_vec());
        ed.lines[1].note = Some(b"here two".to_vec());
        keys(&mut ed, "f10 text:two f3");
        assert_eq!(ed.note().unwrap().place(), (0, 9));
        keys(&mut ed, "f3");
        assert_eq!(ed.cur, 1);
        assert_eq!(ed.note().unwrap().place(), (0, 5));
        keys(&mut ed, "f4");
        assert_eq!(ed.cur, 0);
        assert_eq!(ed.note().unwrap().place(), (0, 9));
        keys(&mut ed, "esc");
        assert!(matches!(
            keys(&mut ed, "f4")[0],
            Outcome::Find { found: false, .. }
        ));
    }

    #[test]
    fn concealed_link_boundaries_delete_surrounding_words_and_keep_the_link() {
        let url = "https://a.example/x";
        let raw = format!("one two [label] {url} three four");
        let open = raw.find('[').unwrap();
        let url_end = raw.find(url).unwrap() + url.len();
        let after = format!("one two [label] {url} four");
        for cursor in [open, url_end] {
            let mut ed = Editor::new();
            ed.lines[0].text = raw.clone().into_bytes();
            ed.set_pos(cursor);
            keys(&mut ed, "c-del");
            assert_eq!(ed.lines[0].text, after.as_bytes());
            let urls = url::urls(&[&ed.lines[0].text]);
            assert_eq!(urls.len(), 1);
            assert_eq!(urls[0].text, url);
            assert_eq!(urls[0].label.as_ref().unwrap().text, "label");
        }
        // Backward from after the link removes the word before its label and
        // keeps the whitespace that makes the label a label.
        let mut ed = Editor::new();
        ed.lines[0].text = raw.clone().into_bytes();
        ed.set_pos(url_end);
        keys(&mut ed, "c-bksp");
        assert_eq!(
            String::from_utf8(ed.lines[0].text.clone()).unwrap(),
            format!("one  [label] {url} three four")
        );
        assert_eq!(url::urls(&[&ed.lines[0].text])[0].text, url);
        // In a note too.
        let mut ed = Editor::new();
        ed.lines[0].note = Some(raw.clone().into_bytes());
        keys(&mut ed, "f9");
        ed.note.as_mut().unwrap().go_to(0, open);
        keys(&mut ed, "c-del");
        assert_eq!(ed.note().unwrap().lines()[0], after.as_bytes());
        ed.note.as_mut().unwrap().go_to(0, url_end);
        keys(&mut ed, "c-bksp");
        assert_eq!(
            ed.note().unwrap().lines()[0],
            format!("one  [label] {url} four").as_bytes()
        );
        assert_eq!(url::urls(ed.note().unwrap().lines())[0].text, url);
    }

    #[test]
    fn concealment_keeps_selection_moves_and_vertical_columns_display_mapped() {
        let url = "https://a.example/x";
        let raw = format!("A [label] {url} Z");
        let label_end = raw.find(']').unwrap() + 1;
        let close = label_end - 1;
        let url_end = raw.find(url).unwrap() + url.len();
        let mut ed = Editor::new();
        ed.lines[0].text = raw.clone().into_bytes();
        ed.set_pos(close);
        keys(&mut ed, "f10 right");
        assert_eq!(ed.pos(), url_end);
        let row = &ed.window()[0];
        assert_eq!(row.selected, Some(3 + close..3 + label_end));
        // In a note: movement and the selected columns both skip the URL.
        let mut ed = Editor::new();
        ed.lines[0].note = Some(raw.clone().into_bytes());
        keys(&mut ed, "f9");
        ed.note.as_mut().unwrap().go_to(0, close);
        keys(&mut ed, "f10 right");
        assert_eq!(ed.note().unwrap().place(), (0, url_end));
        assert!(ed
            .note_selection()
            .iter()
            .any(|(row, cols)| *row == 0 && *cols == (close..label_end)));

        // Moving down keeps the display column, not the source column.
        let second = format!("[label] {url} Z");
        let z = second.find('Z').unwrap();
        let mut ed = Editor::new();
        ed.lines[0].text = b"0123456789".to_vec();
        keys(&mut ed, "end enter");
        ed.lines[1].text = second.clone().into_bytes();
        keys(&mut ed, "up");
        ed.set_pos(8);
        let before = ed.cursor_col();
        keys(&mut ed, "down");
        assert_eq!(ed.cursor_col(), before);
        assert_eq!(ed.pos(), z);
        keys(&mut ed, "up");
        assert_eq!(ed.pos(), 8);
        // In a note too.
        let mut ed = Editor::new();
        ed.lines[0].note = Some(format!("0123456789\r\n{second}").into_bytes());
        keys(&mut ed, "f9");
        ed.note.as_mut().unwrap().go_to(0, 8);
        keys(&mut ed, "down");
        assert_eq!(ed.note().unwrap().place(), (1, z));
        assert_eq!(ed.note().unwrap().cursor_col(), 8);
    }

    #[test]
    fn a_note_hides_labelled_link_urls_and_edits_them_with_its_keys() {
        let mut ed = Editor::new();
        let url = "https://a.example/x";
        ed.lines[0].note = Some(format!("Read [article] {url} today").into_bytes());
        keys(&mut ed, "f9");
        assert_eq!(ed.note().unwrap().window()[0], "Read [article] today");
        // Left from after the link goes to before `]`, not into the URL.
        keys(&mut ed, "end");
        let before = ed.note().unwrap().place();
        keys(&mut ed, "home");
        for _ in 0..14 {
            keys(&mut ed, "right");
        }
        assert_eq!(ed.note().unwrap().place(), (0, 15 + url.len()));
        keys(&mut ed, "left");
        assert_eq!(ed.note().unwrap().place(), (0, 13));
        keys(&mut ed, "a-u");
        assert_eq!(ed.note().unwrap().lines()[0], b"Read article today");
        // The undo of the note takes the link back.
        keys(&mut ed, "a-bksp");
        assert_eq!(
            ed.note().unwrap().lines()[0],
            format!("Read [article] {url} today").as_bytes()
        );
        keys(&mut ed, "home");
        for _ in 0..8 {
            keys(&mut ed, "right");
        }
        keys(&mut ed, "a-e text:https://b.example/y enter");
        assert_eq!(
            ed.note().unwrap().lines()[0],
            b"Read [article] https://b.example/y today"
        );
        assert_eq!(ed.note().unwrap().window()[0], "Read [article] today");
        keys(&mut ed, "a-v");
        assert_eq!(
            ed.note().unwrap().window()[0],
            "Read [article] https://b.example/y today"
        );
        let _ = before;
    }

    #[test]
    fn a_replacement_must_fit() {
        let mut ed = Editor::new();
        ed.lines[0].text = "ab "
            .repeat((MAX_HEADLINE_CHARS - 1) / 3)
            .trim_end()
            .as_bytes()
            .to_vec();
        assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS - 2);
        keys(&mut ed, "c-q a text:a enter text:xyz enter");
        assert_eq!(keys(&mut ed, "a"), [Outcome::ReplaceFull]);
        // One fit, the second did not: the cursor is on it.
        let text = &ed.headlines()[0].text;
        assert!(text.starts_with(b"xyzb ab ab") && text.len() == MAX_HEADLINE_CHARS);
        assert_eq!(ed.pos(), 5);
        assert!(ed.notice().is_none());
        // Asked, the same.
        keys(&mut ed, "c-q a enter enter");
        assert_eq!(ed.notice(), Some(Notice::Replace));
        assert_eq!(keys(&mut ed, "y"), [Outcome::ReplaceFull]);
        assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);
        assert!(ed.notice().is_none());
        // A letter with `ctrl` is no answer; `c-u` ends the command, and
        // the next key only takes away what SKPlus says to that.
        keys(&mut ed, "c-q a enter enter c-y c-n");
        assert_eq!(ed.notice(), Some(Notice::Replace));
        keys(&mut ed, "c-u");
        assert_eq!(ed.notice().map(Notice::text), Some("*** INTERRUPTED"));
        keys(&mut ed, "y");
        assert!(ed.notice().is_none());
        assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);
        // What fits goes on.
        let outcomes = keys(&mut ed, "c-q a enter text:c enter y");
        assert_eq!(outcomes.last(), Some(&Outcome::Done));
        assert!(ed.headlines()[0].text.starts_with(b"xyzb cb ab"));
        // A text put in the place of the same text is no change of the
        // outline.
        let mut ed = editor("type-insert");
        let text = ed.headlines()[0].text.clone();
        ed.key(Key::parse("c-q").unwrap());
        ed.key(Key::parse("a").unwrap());
        ed.paste(std::str::from_utf8(&text).unwrap()).unwrap();
        keys(&mut ed, "enter");
        ed.paste(std::str::from_utf8(&text).unwrap()).unwrap();
        keys(&mut ed, "enter y");
        assert_eq!(ed.headlines()[0].text, text);
        assert_eq!(ed.pos(), text.len());
        assert!(!ed.changed());
    }

    #[test]
    fn desktop_export_uses_the_session_or_a_selection_without_replacing_it() {
        let mut ed = Editor::new();
        assert_eq!(keys(&mut ed, "c-c"), [Outcome::EmptyClipboard]);
        let original = "café ► x\r\ntwö";
        assert_eq!(ed.import_clipboard(original), Ok(Pasted::Imported));
        assert_eq!(
            ed.import_clipboard("lost\n€"),
            Err(NotPasted::NoSuchChar('€'))
        );
        let exported = Outcome::Export("café ► x\ntwö".into());
        assert_eq!(keys(&mut ed, "c-c"), std::slice::from_ref(&exported));
        keys(
            &mut ed,
            "f9 text:one enter text:two c-pgup f10 right right right right right",
        );
        assert_eq!(keys(&mut ed, "c-c"), [Outcome::Export("one\nt".into())]);
        assert_eq!(keys(&mut ed, "c-c"), [exported]);
        keys(&mut ed, "a-bksp");
        assert_eq!(note_of(&ed).unwrap(), "one\r\n");
        keys(&mut ed, "a-bksp");
        assert_eq!(note_of(&ed).unwrap(), "one");
    }

    #[test]
    fn clipboard_exchange_does_not_expand_a_date_or_edit_the_outline() {
        let mut ed = Editor::new();
        ed.set_clock(monday_noon());
        keys(&mut ed, "text:@wed");
        ed.set_changed(false);
        keys(&mut ed, "c-v c-c a-y");
        assert!(!ed.changed());
        assert_eq!(ed.text(), b"@wed");
    }

    #[test]
    fn the_clipboard_s_keys() {
        use Outcome::{BadArgument, Done, Import, Prefix};
        let mut ed = editor("view-close-all");
        assert_eq!(keys(&mut ed, "c-v"), [Import]);
        assert_eq!(keys(&mut ed, "f9 c-v esc"), [Done, Import, Done]);
        // Terminal paste can still edit Arg. Ctrl+V is a separate command.
        assert_eq!(keys(&mut ed, "f10 x c-v"), [Done, Done, BadArgument]);
        ed.paste("mid\n").unwrap();
        assert_eq!(ed.argument_field().unwrap().text, b"xmid");
        // The Search Options take no paste.
        assert_eq!(keys(&mut ed, "esc c-q o c-v"), [Done, Prefix, Done, Done]);
        assert_eq!(ed.paste("mid"), Ok(Pasted::Nothing));
        keys(&mut ed, "esc");
        assert!(matches!(keys(&mut ed, "c-q c-c")[1], Outcome::Unknown(_)));
        assert!(!ed.changed());
        // Insert uses the internal clipboard in both views.
        let mut ed = editor("view-close-all");
        assert!(matches!(keys(&mut ed, "a-j")[..], [Outcome::Unknown(_)]));
        assert_eq!(keys(&mut ed, "ins"), [Outcome::EmptyClipboard]);
        keys(&mut ed, "f9");
        assert!(matches!(keys(&mut ed, "a-j")[..], [Outcome::Unknown(_)]));
        assert_eq!(keys(&mut ed, "ins"), [Outcome::EmptyClipboard]);
    }

    #[test]
    fn retired_keys_and_shifted_alt_letters_do_not_run_other_commands() {
        for view in ["", "f9"] {
            let mut ed = editor("block-copy");
            keys(&mut ed, view);
            for name in [
                "a-c", "c-e", "c-x", "c-r", "c-h", "c-t", "c-g", "c-m", "c-q t", "c-q s", "c-q d",
                "c-q e", "c-q x", "c-q r", "c-q c", "c-q y", "c-q c-y", "c-k b", "c-k k", "as-c",
                "as-x", "as-d", "as-u",
            ] {
                assert!(
                    matches!(keys(&mut ed, name).last(), Some(Outcome::Unknown(_))),
                    "{name}"
                );
            }
        }
    }

    /// A note of the most bytes the file can hold is saved whole and comes back
    /// whole, and its window takes keys.
    #[test]
    fn a_note_as_long_as_the_file_can_hold() {
        let mut ed = Editor::new();
        keys(&mut ed, "a");
        let long: Vec<u8> = b"sixty-two characters to a line, with the line's end counted..\r\n"
            .iter()
            .copied()
            .cycle()
            .take(MAX_NOTE_BYTES)
            .collect();
        ed.lines[0].note = Some(long.clone());
        let mut back = Editor::from_otl(&ed.to_otl().unwrap()).expect("the file loads");
        assert_eq!(back.headlines()[0].note.as_deref(), Some(&long[..]));
        // One character fewer, and one fits again; a second does not.
        let outcomes = keys(&mut back, "f9 del x y esc");
        assert_eq!(outcomes[2..4], [Outcome::Done, Outcome::NoteFull]);
        let note = back.headlines()[0].note.clone().expect("the note is there");
        assert_eq!(note.len(), MAX_NOTE_BYTES);
        assert!(note.starts_with(b"xixty-two"));
        assert_eq!(
            Editor::from_otl(&back.to_otl().unwrap())
                .unwrap()
                .headlines()[0]
                .note,
            Some(note)
        );
    }

    /// The outline stays sound whatever is typed: levels that follow from each
    /// other, the cursor on a headline that shows, inside the window, at a place
    /// in its text, and a file that reads back as the same outline. The same for
    /// a note whose window is open: its cursor inside the window, and its text
    /// what the headline has.
    #[test]
    fn no_keys_break_the_outline() {
        const KEYS: &[&str] = &[
            "f10",
            "kp-center",
            "c-s",
            "f2",
            "ins",
            "as-x",
            "a-d",
            "as-c",
            "c-c",
            "esc",
            "esc",
            "esc",
            "a-r",
            "a-f",
            "a-x",
            "a-left",
            "a-right",
            "a-[",
            "a-[",
            "a-]",
            "[",
            "[",
            "l",
            "c-q",
            "f",
            "o",
            "f3",
            "f4",
            "c-u",
            "?",
            "1",
            "9",
            "c-k",
            "c-k",
            "c",
            "v",
            "f7",
            "f8",
            "c-k",
            "c-k",
            "h",
            "b",
            "k",
            "a-bksp",
            "a-bksp",
            "as-bksp",
            "up",
            "down",
            "left",
            "right",
            "home",
            "end",
            "pgup",
            "pgdn",
            "c-pgup",
            "c-pgdn",
            "enter",
            "enter",
            "a-enter",
            "c-y",
            "y",
            "n",
            "c-left",
            "c-right",
            "tab",
            "s-tab",
            "c-up",
            "c-down",
            "bksp",
            "bksp",
            "del",
            "c-del",
            "c-bksp",
            "c-q",
            "l",
            "c-a",
            "c-f",
            "kp+",
            "kp-",
            "c-kp+",
            "c-kp-",
            "c-i",
            "a",
            "space",
            "x",
            "esc",
            "f9",
            "f9",
            "kp*",
            "w",
            "z",
            "c-q",
            "c-home",
            "c-end",
            "c-w",
            "c-z",
            "c-z",
            "c-q",
            "p",
            "p",
            "c-d",
            "t",
            "u",
        ];
        let mut seed: u32 = 1988;
        // How often a key found a headline hoisted, and an undo left a hoist.
        let (mut hoisted, mut left_hoist) = (0, 0);
        // How often a key found several parts hoisted, how often one hoist was
        // inside another then, and how often a command was taken back.
        let (mut parted, mut nested, mut refused) = (0, 0, 0);
        // And how often the cursor went back or forward to a place, into a
        // note's window and into a hoist among them.
        let (mut went, mut to_note, mut to_hoist) = (0, 0, 0);
        // And how often a word was typed that stands for a date, and a key
        // found a filter's view in place.
        let (mut dated, mut filtered) = (0, 0);
        for round in 0..300 {
            let mut ed = editor(["deeper-at-end", "enter-noted", "enter-no-indent"][round % 3]);
            ed.set_clock(monday_noon());
            if round % 2 == 1 {
                ed.set_size(5, 14);
            }
            if round % 4 >= 2 {
                // A long note with long lines, to wrap and to scroll in.
                let line = [&b"word "[..]; 15].concat();
                ed.lines[0].note = Some([&line[..]; 30].join(&b"\r\n"[..]));
                ed.kept.clone_from(&ed.lines);
            }
            let start = ed.headlines().to_vec();
            let mut typed = Vec::new();
            for _ in 0..200 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let key = KEYS[(seed >> 16) as usize % KEYS.len()];
                typed.push(key);
                let places = (ed.jumps.back.len(), ed.jumps.ahead.len());
                // The time and date are the program's to give.
                let several = |out: &Outside| out.parts.len() > 1;
                if ed.hoists.iter().any(several) {
                    parted += 1;
                    nested += usize::from(ed.hoists.len() > 1);
                }
                let outcome = match ed.key(Key::parse(key).unwrap()) {
                    Outcome::Date => ed.date("20261205_1146 Sat "),
                    outcome => outcome,
                };
                if outcome == Outcome::Save {
                    ed.set_changed(false);
                }
                let taken_back = [Outcome::AcrossParts, Outcome::PartsFirst].contains(&outcome);
                refused += usize::from(taken_back);
                if key.starts_with("a-") && places != (ed.jumps.back.len(), ed.jumps.ahead.len()) {
                    went += 1;
                    to_note += usize::from(ed.note.is_some());
                    to_hoist += usize::from(!ed.hoists.is_empty());
                }
                // Now and then a paste: of one line, of several, of what no file holds.
                if (seed >> 10).is_multiple_of(23) {
                    const PASTES: [&str; 5] = [
                        "pasted",
                        "a line\nand another\n\n  and a third",
                        "tab\there",
                        "one two three four five six seven eight nine ten eleven twelve thirteen fourteen",
                        "not this: €",
                    ];
                    typed.push("(a paste)");
                    let _ = ed.paste(PASTES[(seed >> 20) as usize % PASTES.len()]);
                }
                // And a URL, one that fits a note's line or one that does not:
                // as a normal paste.
                if (seed >> 9).is_multiple_of(29) {
                    let more = "x".repeat(if seed >> 21 & 1 == 0 { 3 } else { 600 });
                    let url = format!("https://a.example/{more}");
                    typed.push("(a URL)");
                    let _ = ed.paste(&url);
                }
                // And the ways of a WikiWord: to a headline anywhere in the
                // outline, and a headline made at its end.
                if !ed.argument_active() && (seed >> 12).is_multiple_of(37) {
                    typed.push("(a WikiWord)");
                    let all = ed.headlines().len();
                    match seed >> 20 & 3 {
                        0 => drop(ed.make_headline("XY")),
                        _ => drop(ed.go_to_headline((seed >> 5) as usize % all)),
                    }
                }
                // And the block hoisted: two headlines marked, each with
                // those under it, some way apart.
                if (seed >> 11).is_multiple_of(41) {
                    let apart = ["down"; 3];
                    let apart = &apart[..1 + (seed >> 18) as usize % 3];
                    let marks = ["c-k", "l"];
                    let hoist = ["c-k", "["];
                    for key in marks.iter().chain(apart).chain(&marks).chain(&hoist) {
                        typed.push(key);
                        ed.key(Key::parse(key).unwrap());
                    }
                }
                // And a word that becomes a date when the next key ends it,
                // or a tag that is one as it is typed.
                if (seed >> 13).is_multiple_of(31) {
                    typed.push("(a word)");
                    const WORDS: [&str; 10] = [
                        "@wed",
                        "@12/9",
                        "@tomorrow",
                        "@today",
                        "@<fri",
                        "@>12/31",
                        "@nothing",
                        "@261201",
                        "@<261203",
                        "@>261205",
                    ];
                    let word = (seed >> 19) as usize % WORDS.len();
                    type_text(&mut ed, WORDS[word]);
                    dated += usize::from(ed.word_here().is_some() && word < 6);
                }
                // And a filter, as the list of `a-f` runs one.
                if !ed.argument_active() && (seed >> 14).is_multiple_of(19) {
                    typed.push("(a filter)");
                    let _ = ed.filter(Filter::ALL[(seed >> 22) as usize % Filter::ALL.len()]);
                }
                filtered += usize::from(ed.judging().is_some());
                if let Err(what) = sound(&ed) {
                    panic!("{what} after {}", typed.join(" "));
                }
                hoisted += usize::from(!ed.hoists.is_empty());
            }
            // Out of a box, a two-key command and a note's window: then all
            // that was done is taken back, to the outline as it started, and
            // put back, to the outline as it was left.
            for _ in 0..6 {
                ed.key(Key::parse("esc").unwrap());
            }
            assert!(ed.note.is_none() && ed.notice.is_none() && ed.prompt.is_none());
            let same = |now: &[Headline], then: &[Headline]| {
                now.len() == then.len() && now.iter().zip(then).all(|(now, then)| now.is(then))
            };
            let typed = typed.join(" ");
            let left = ed.headlines().to_vec();
            let mut taken_back = 0;
            let mut depth = ed.hoists.len();
            while ed.key(Key::parse("a-bksp").unwrap()) == Outcome::Done {
                taken_back += 1;
                left_hoist += usize::from(ed.hoists.len() < depth);
                depth = ed.hoists.len();
                if let Err(what) = sound(&ed) {
                    panic!("{what} after {typed} and a-bksp {taken_back} times");
                }
            }
            assert!(same(&ed.headlines(), &start), "not as it started: {typed}");
            for _ in 0..taken_back {
                assert_eq!(ed.key(Key::parse("as-bksp").unwrap()), Outcome::Done);
                if let Err(what) = sound(&ed) {
                    panic!("{what} after {typed}, all taken back and put back");
                }
            }
            assert!(same(&ed.headlines(), &left), "not as it was left: {typed}");
        }
        // The hoist had its share of all this, and so had the ways back.
        assert!(hoisted > 5000 && left_hoist > 20, "{hoisted} {left_hoist}");
        assert!(dated > 200 && filtered > 1000, "{dated} {filtered}");
        assert!(
            parted > 1000 && nested > 100 && refused > 20,
            "{parted} {nested} {refused}"
        );
        assert!(
            went > 200 && to_note > 5 && to_hoist > 5,
            "{went} {to_note} {to_hoist}"
        );
    }

    pub(super) fn sound(ed: &Editor) -> Result<(), String> {
        let check = |ok: bool, what: &str| if ok { Ok(()) } else { Err(what.to_string()) };
        // The whole outline is sound, and so is what a hoist leaves in sight,
        // which the cursor and the window are in.
        let whole = ed.headlines();
        let mut identities = HashSet::new();
        check(
            whole
                .iter()
                .all(|h| h.id < ed.next_id && identities.insert(h.id)),
            "duplicate or unknown headline identity",
        )?;
        for lines in [&whole[..], &ed.lines[..]] {
            check(!lines.is_empty(), "no headline")?;
            check(
                lines[0].level == 0,
                "the first headline is not on the top level",
            )?;
            let steps = lines.windows(2).all(|w| w[1].level <= w[0].level + 1);
            check(steps, "a headline two levels below the one before it")?;
            check(
                lines.iter().all(|h| h.text.len() <= MAX_HEADLINE_CHARS),
                "a text too long",
            )?;
        }
        if let Some(field) = ed.argument_field() {
            check(field.cursor <= field.text.len(), "Arg cursor beyond field")?;
        }
        // Each hoist's parts are as long as what they hold, the outermost
        // hoist's last: its own headlines for the innermost, and for each
        // other one all that the hoist inside it holds. Of several parts each
        // has its first headline on the top level.
        let mut held = ed.lines.clone();
        let mut inside: Option<&Outside> = None;
        for out in ed.hoists.iter().rev() {
            check(out.gaps.len() == out.parts.len() + 1, "a hoist's gaps")?;
            let own: usize = out.parts.iter().map(|part| part.len).sum();
            check(
                own == held.len(),
                "a hoist's parts are not as long as what they hold",
            )?;
            if out.parts.len() > 1 {
                let first_on_top =
                    |(start, part): (usize, &Part)| part.len == 0 || held[start].level == 0;
                check(
                    out.starts().zip(&out.parts).all(first_on_top),
                    "a part's first headline is not on the top level",
                )?;
            }
            if let Some(inside) = inside {
                let known = inside.parts.iter().all(|part| part.of < out.parts.len());
                check(known, "a part lies in no part")?;
            }
            held = put_around(&out.parts, out.gaps.iter().cloned(), held);
            inside = Some(out);
        }
        check(
            held.len() == whole.len(),
            "the hoists do not hold the outline",
        )?;
        // A place to go back or forward to is on a headline, and so is each
        // headline that was hoisted there.
        for stop in ed.jumps.back.iter().chain(&ed.jumps.ahead) {
            let on = |&i: &usize| i < whole.len();
            check(
                on(&stop.head)
                    && stop
                        .hoisted
                        .iter()
                        .all(|view| view.roots.iter().all(|(i, _)| on(i))),
                "a place to go back to is on no headline",
            )?;
        }
        check(
            ed.jumps.back.len() <= MAX_STOPS,
            "more places to go back to than are kept",
        )?;
        let lines = &ed.lines;
        let shows = |i: usize| {
            let mut up = ed.parent(i);
            while let Some(p) = up {
                if !lines[p].open {
                    return false;
                }
                up = ed.parent(p);
            }
            true
        };
        check(
            ed.cur < lines.len() && shows(ed.cur),
            "the cursor's headline does not show",
        )?;
        check(
            ed.top <= ed.cur && shows(ed.top),
            "the window starts after the cursor",
        )?;
        check(ed.cursor_row() < ed.rows, "the cursor is below the window")?;
        check(
            ed.previous.is_none_or(|i| i < lines.len()),
            "the previous position is on no headline",
        )?;
        check(
            ed.col >= ed.text_col(ed.cur),
            "the cursor is left of the text",
        )?;
        check(
            ed.pos() <= ed.lines[ed.cur].limit(),
            "the cursor is beyond a headline's end",
        )?;
        check(
            ed.col >= ed.left && ed.cursor_col() < ed.cols,
            "the cursor is beside the window",
        )?;
        if let Some(note) = ed.note() {
            check(
                note.cursor_row() < ed.note_rows && note.cursor_col() < ed.note_cols,
                "the cursor is outside the note's window",
            )?;
            check(
                note.bytes() == lines[ed.cur].note,
                "the headline does not have what the note's window shows",
            )?;
            check(
                note.history_fits(),
                "the open note's undo is another text's",
            )?;
        }
        // What a note's undo would take back is what was done to that note.
        let fits = |h: &Headline| {
            let mut note = Note::open(h.note.as_deref(), 2, 2);
            note.set_history(h.note_history.clone());
            note.history_fits()
        };
        check(whole.iter().all(fits), "a note's undo is another text's")?;
        let fits = |h: &Headline| h.note.as_ref().is_none_or(|n| n.len() <= MAX_NOTE_BYTES);
        check(whole.iter().all(fits), "a note too long")?;
        // What the outline's undo would take back is what was done to this
        // outline. (While a note's window is open, what it changed is not
        // among the outline's changes yet.)
        check(
            ed.note.is_some() || ed.history.fits(&whole),
            "the outline's undo is another outline's",
        )?;
        // Read back, the open word has what `open` says in its bit 0.
        let back = Editor::from_otl(&ed.to_otl().unwrap()).map_err(|e| format!("the file: {e}"))?;
        let plain = |h: &Headline| (h.text.clone(), h.note.clone(), h.level, h.open, h.marked);
        let same = back
            .headlines()
            .iter()
            .map(plain)
            .eq(whole.iter().map(plain));
        check(same, "the file reads back as another outline")
    }

    /// SKPlus drops the marks of a file it loads unless they are showing at the
    /// save; otled writes them back as read (about_skplus/otled_differences.md).
    #[test]
    fn marks_survive_a_save() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/skplus_features.OTL");
        let bytes = legacy_to_new(&fs::read(fixture).unwrap()).unwrap();
        let ed = Editor::from_otl(&bytes).unwrap();
        assert_eq!(ed.headlines().iter().filter(|h| h.marked).count(), 2);
        // The cursor's bit is on the first headline in the fixture, as after a load,
        // so the file comes back whole: marks, the note, bit 40h and open word FFFD.
        assert_eq!(ed.to_otl().unwrap(), bytes);
    }

    #[test]
    fn legacy_files_are_refused_by_the_editor_but_still_readable_for_comparison() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/skplus_features.OTL");
        let legacy = fs::read(fixture).unwrap();
        let err = match Editor::from_otl(&legacy) {
            Ok(_) => panic!("legacy file opened in the editor"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("otl-convert"), "{err}");
        let lines = headlines_from_otl(&legacy).unwrap();
        assert!(!lines.is_empty());
        let converted = legacy_to_new(&legacy).unwrap();
        let ed = Editor::from_otl(&converted).unwrap();
        assert_eq!(ed.headlines().len(), lines.len());
    }

    /// An outline without headlines: nothing to draw, and every command is idle.
    #[test]
    fn an_outline_without_headlines() {
        let legacy = [0x1a, 0x93, 0x1a, 0xff, 0x00, 0xff, 0xff, 0xff, 0xff, 0x1a];
        let file = legacy_to_new(&legacy).unwrap();
        let mut ed = Editor::from_otl(&file).unwrap();
        for key in [
            "down", "up", "pgdn", "pgup", "c-pgdn", "c-pgup", "kp+", "kp-", "c-kp+",
        ] {
            assert_eq!(ed.key(Key::parse(key).unwrap()), Outcome::Done, "{key}");
        }
        assert!(ed.window().is_empty());
        assert_eq!(ed.line_and_level(), None);
        assert_eq!((ed.cursor_row(), ed.cursor_col()), (0, 0));
        assert_eq!(ed.to_otl().unwrap(), file);
        assert_eq!(keys(&mut ed, "f10 f10 f10 f2").last(), Some(&Outcome::Save));
    }

    /// An editor on the outline of a recorded case.
    pub(super) fn editor(case: &str) -> Editor {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata/cases")
            .join(case)
            .join("in.OTL");
        let bytes = legacy_to_new(&fs::read(path).unwrap()).unwrap();
        Editor::from_otl(&bytes).unwrap()
    }

    /// Give the editor keys by name, and `text:...` to type; what each led to.
    pub(super) fn keys(ed: &mut Editor, keys: &str) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        for token in keys.split_whitespace() {
            match token.strip_prefix("text:") {
                Some(text) => {
                    for c in text.chars() {
                        outcomes.push(ed.key(Key::new(Base::Char(c), false, false, false)));
                    }
                }
                None => outcomes.push(ed.key(Key::parse(token).unwrap())),
            }
        }
        outcomes
    }

    /// Noon on Monday, December 7, 2026, on a machine that keeps the world's
    /// time.
    fn monday_noon() -> Clock {
        let monday = tag::Day::new(2026, 12, 7).unwrap();
        Clock {
            utc: monday.count() * 86_400 + 12 * 3600,
            ahead: 0,
        }
    }

    /// Type a text, its spaces too.
    fn type_text(ed: &mut Editor, text: &str) -> Vec<Outcome> {
        let key = |c| Key::new(Base::Char(c), false, false, false);
        text.chars().map(|c| ed.key(key(c))).collect()
    }

    /// A new outline with a clock, and a text typed into its headline.
    fn typed_on_monday(text: &str) -> Editor {
        let mut ed = Editor::new();
        ed.set_clock(monday_noon());
        type_text(&mut ed, text);
        ed
    }

    fn text_of(ed: &Editor, i: usize) -> String {
        String::from_utf8_lossy(&ed.lines[i].text).into_owned()
    }

    /// A word typed behind an `@` becomes the date it stands for, which SKPlus
    /// knows nothing of, when the cursor leaves it: at a typed character
    /// that ends the word, and at the first key that is not at work inside
    /// the word. The cursor stays behind what it was behind.
    #[test]
    fn a_typed_word_becomes_its_date() {
        // A space ends the word.
        let mut ed = typed_on_monday("call @wed");
        assert_eq!(text_of(&ed, 0), "call @wed");
        type_text(&mut ed, " ");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("call @261209", 13));
        type_text(&mut ed, "at 3");
        assert_eq!(text_of(&ed, 0), "call @261209 at 3");
        assert!(ed.changed && !ed.date_unfit());
        // So does what ends a sentence or closes a bracket.
        let ed = typed_on_monday("(@fri) @sat, @Sunday.");
        assert_eq!(text_of(&ed, 0), "(@261211) @261212, @261213.");
        // And a key that moves the cursor, or makes a headline.
        let mut ed = typed_on_monday("@tomorrow");
        keys(&mut ed, "home");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("@261208", 0));
        let mut ed = typed_on_monday("pay the rent @12/9");
        keys(&mut ed, "enter");
        assert_eq!(
            (text_of(&ed, 0).as_str(), ed.cur),
            ("pay the rent @261209", 1)
        );
        let mut ed = typed_on_monday("@1/5/27");
        keys(&mut ed, "c-k");
        assert_eq!(text_of(&ed, 0), "@270105");
        // In the middle of a text, what is behind the word moves along.
        let mut ed = typed_on_monday("ab");
        keys(&mut ed, "left");
        type_text(&mut ed, " @today ");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("a @261207 b", 10));
        // `bksp` at the word's end is still at work on it.
        let mut ed = typed_on_monday("@wee");
        keys(&mut ed, "bksp");
        type_text(&mut ed, "d ");
        assert_eq!(text_of(&ed, 0), "@261209");
        // Until it has taken the `@` too.
        let mut ed = typed_on_monday("on @we");
        keys(&mut ed, "bksp bksp bksp");
        assert_eq!(
            (text_of(&ed, 0).as_str(), ed.word_here().is_none()),
            ("on", true)
        );
        type_text(&mut ed, "wed ");
        assert_eq!(text_of(&ed, 0), "on wed");
        // What else comes in ends the word too: a paste, the time and date.
        let mut ed = typed_on_monday("@wed");
        ed.paste(" late").unwrap();
        assert_eq!(text_of(&ed, 0), "@261209 late");
        let mut ed = typed_on_monday("@wed");
        assert_eq!(ed.date("!"), Outcome::Done);
        assert_eq!(text_of(&ed, 0), "@261209!");
        // What `c-d` types has the whole year, and behind an `@` it is a
        // tag as it is.
        let mut ed = typed_on_monday("at @");
        assert_eq!(ed.date("20261207_1200 Mon"), Outcome::Done);
        assert_eq!(text_of(&ed, 0), "at @20261207_1200 Mon");
        let start = ed.text_col(0);
        let tags = &ed.window()[0].tags;
        assert_eq!(tags[..], [(start + 3..start + 17, tag::Show::Known)]);
        // A save has the date.
        let mut ed = typed_on_monday("@wed");
        assert_eq!(keys(&mut ed, "f10 f10 f10 f2").last(), Some(&Outcome::Save));
        assert_eq!(text_of(&ed, 0), "@261209");
    }

    /// A typo in a word behind an `@`, taken out again, costs nothing: the
    /// word becomes its date when the cursor leaves it, whatever was typed
    /// and deleted in it before. (Below, `~` stands for `bksp`, `{` for
    /// `left` and `}` for `right`.)
    #[test]
    fn a_typo_taken_out_of_a_word_leaves_it_a_date() {
        let typed = |text: &str| {
            let mut ed = typed_on_monday("pay ");
            for c in text.chars() {
                match c {
                    '~' => drop(keys(&mut ed, "bksp")),
                    '{' => drop(keys(&mut ed, "left")),
                    '}' => drop(keys(&mut ed, "right")),
                    c => drop(type_text(&mut ed, &c.to_string())),
                }
            }
            ed
        };
        for (text, is) in [
            // The comma that `<` is without Shift, and an `@` twice.
            ("@,~<12/31 ", "pay @<261231"),
            ("@@~<wed ", "pay @<261209"),
            // In the word: a period or a question mark for the slash, a
            // hyphen, the `!` that `1` is with Shift, a space too early.
            ("@<12.~/31 ", "pay @<261231"),
            ("@<12?~/31 ", "pay @<261231"),
            ("@<12-~/31 ", "pay @<261231"),
            ("@<!~12/31 ", "pay @<261231"),
            ("@<12 ~/31 ", "pay @<261231"),
            // Two of them, and a letter.
            ("@we, ~~d ", "pay @261209"),
            ("@wex~d.", "pay @261209."),
            // Set right from inside the word, the cursor taken there with
            // the arrows: a character that is missing, and one too many.
            ("@<1/31{{{2}}} ", "pay @<261231"),
            ("@<122/31{{{~}}} ", "pay @<261231"),
            ("@wd{e} ", "pay @261209"),
            // A typo that stays in leaves a word that is no date.
            ("@we,d ", "pay @we,d"),
            ("@<12 /31 ", "pay @<12 /31"),
            // Behind a word that is none, the next `@` begins another.
            ("@walmart @wed ", "pay @walmart @261209"),
        ] {
            assert_eq!(text_of(&typed(text), 0), is, "{text}");
        }
        // A key that moves the cursor away makes the date as well.
        let mut ed = typed("@<12.~/31");
        assert_eq!(text_of(&ed, 0), "pay @<12/31");
        keys(&mut ed, "home");
        assert_eq!(text_of(&ed, 0), "pay @<261231");
    }

    /// A word behind an `@` becomes its date when the cursor leaves it, whoever
    /// wrote the word and however it was changed: so a tag's date is changed
    /// by typing another in its place, all of it or a part.
    #[test]
    fn a_word_becomes_its_date_when_the_cursor_leaves_it() {
        // A headline whose text was there before the clock was: one that
        // the cursor was never in, as one of the file. The cursor is so far
        // into it.
        let pasted = |text: &str, pos: usize| {
            let mut ed = Editor::new();
            ed.paste(text).unwrap();
            keys(&mut ed, "home");
            ed.set_clock(monday_noon());
            for _ in 0..pos {
                keys(&mut ed, "right");
            }
            ed
        };
        let rent = "@<261231 pay the rent";
        // The old date taken out with `bksp`, and a key that takes the
        // cursor out of the new one, or a space behind it.
        let mut ed = pasted(rent, 8);
        keys(&mut ed, "bksp bksp bksp bksp bksp bksp");
        type_text(&mut ed, "12/11");
        assert_eq!(text_of(&ed, 0), "@<12/11 pay the rent");
        keys(&mut ed, "right");
        assert_eq!(text_of(&ed, 0), "@<261211 pay the rent");
        let mut ed = pasted(rent, 8);
        keys(&mut ed, "bksp bksp bksp bksp bksp bksp");
        type_text(&mut ed, "fri ");
        assert_eq!(text_of(&ed, 0), "@<261211  pay the rent");
        // Only a part of it taken out: the year, and the day behind the
        // month, which stays for the new date.
        let mut ed = pasted("@<261231 this is a test", 8);
        keys(&mut ed, "bksp bksp left left bksp bksp right right");
        assert_eq!(text_of(&ed, 0), "@<12 this is a test");
        type_text(&mut ed, "/30");
        assert_eq!(text_of(&ed, 0), "@<12/30 this is a test");
        type_text(&mut ed, " ");
        assert_eq!(
            (text_of(&ed, 0).as_str(), ed.pos()),
            ("@<261230  this is a test", 9)
        );
        // Taken out with `del`, before the new one is typed or after.
        let mut ed = pasted(rent, 2);
        keys(&mut ed, "del del del del del del");
        type_text(&mut ed, "12/11");
        keys(&mut ed, "end");
        assert_eq!(text_of(&ed, 0), "@<261211 pay the rent");
        let mut ed = pasted(rent, 2);
        type_text(&mut ed, "12/11");
        assert_eq!(text_of(&ed, 0), "@<12/11261231 pay the rent");
        keys(&mut ed, "del del del del del del down");
        assert_eq!(text_of(&ed, 0), "@<261211 pay the rent");
        // The sign too, and a tag without one, in the middle of a text.
        let mut ed = pasted("call (@261231) today", 13);
        keys(&mut ed, "bksp bksp bksp bksp bksp bksp");
        type_text(&mut ed, ">wed");
        keys(&mut ed, "home");
        assert_eq!(text_of(&ed, 0), "call (@>261209) today");
        // The arrows inside a word leave it a word.
        let mut ed = typed_on_monday("@we");
        keys(&mut ed, "left right");
        type_text(&mut ed, "d ");
        assert_eq!(text_of(&ed, 0), "@261209");
        // A word that was only there, with the cursor at its end: a space
        // behind it, or any key that takes the cursor away.
        let mut ed = pasted("@<12/30", 0);
        keys(&mut ed, "end");
        assert_eq!(text_of(&ed, 0), "@<12/30");
        type_text(&mut ed, " ");
        assert_eq!(text_of(&ed, 0), "@<261230");
        let mut ed = pasted("see @wed", 0);
        keys(&mut ed, "end enter");
        assert_eq!(text_of(&ed, 0), "see @261209");
        // The cursor goes through a word: it is at the word from behind
        // its `@` to right behind its last character, and out of it one
        // farther on. It stays behind what it was behind.
        let mut ed = pasted("call @wed today", 5);
        keys(&mut ed, "right right right right");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("call @wed today", 9));
        keys(&mut ed, "right");
        assert_eq!(
            (text_of(&ed, 0).as_str(), ed.pos()),
            ("call @261209 today", 13)
        );
        // Out of it at its front, and the cursor is on the date's `@`.
        let mut ed = pasted("call @wed today", 7);
        keys(&mut ed, "left");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("call @wed today", 6));
        keys(&mut ed, "left");
        assert_eq!(
            (text_of(&ed, 0).as_str(), ed.pos()),
            ("call @261209 today", 5)
        );
        // From inside a word that is longer than its date, the cursor comes
        // to be behind the date.
        let mut ed = pasted("call @tomorrow today", 13);
        keys(&mut ed, "up");
        assert_eq!(
            (text_of(&ed, 0).as_str(), ed.pos()),
            ("call @261208 today", 12)
        );
        // A paste leaves the cursor at the word that it ends with.
        let mut ed = typed_on_monday("");
        ed.paste("see @wed").unwrap();
        assert_eq!(text_of(&ed, 0), "see @wed");
        keys(&mut ed, "home");
        assert_eq!(text_of(&ed, 0), "see @261209");
        // A word that the cursor comes to from another headline, and leaves.
        let mut ed = pasted("@wed ab", 0);
        keys(&mut ed, "end enter");
        ed.paste("@thu cd").unwrap();
        keys(&mut ed, "up home right");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("@wed ab", 1));
        keys(&mut ed, "down");
        assert_eq!(
            (text_of(&ed, 0).as_str(), text_of(&ed, 1).as_str(), ed.cur),
            ("@261209 ab", "@thu cd", 1)
        );
        keys(&mut ed, "up");
        assert_eq!(text_of(&ed, 1), "@261210 cd");
        // What stays: a word that the cursor was never at, one with the
        // old digits still behind it, and one behind an `@` that is inside
        // a word.
        let mut ed = pasted("@wed ab", 0);
        keys(&mut ed, "end enter");
        ed.paste("@thu cd").unwrap();
        keys(&mut ed, "up home down end up");
        assert_eq!(
            (text_of(&ed, 0).as_str(), text_of(&ed, 1).as_str()),
            ("@wed ab", "@thu cd")
        );
        let mut ed = pasted(rent, 2);
        type_text(&mut ed, "12/11");
        keys(&mut ed, "end");
        assert_eq!(text_of(&ed, 0), "@<12/11261231 pay the rent");
        let mut ed = pasted("joe@", 4);
        type_text(&mut ed, "wed ");
        assert_eq!(text_of(&ed, 0), "joe@wed");
    }

    /// `a-bksp` takes the date back and the cursor to the word, which becomes
    /// its date again when the cursor leaves it: a word that stands for a
    /// date is not left as it was typed.
    #[test]
    fn a_date_is_taken_back_as_a_change_of_its_own() {
        let mut ed = typed_on_monday("call @wed ");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("call @261209", 13));
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("call @wed", 9));
        type_text(&mut ed, " now ");
        assert_eq!(text_of(&ed, 0), "call @261209 now");
        // Behind a character that is in the text, and behind a key that
        // took the cursor away.
        let mut ed = typed_on_monday("call @wed.");
        keys(&mut ed, "a-bksp");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("call @wed.", 9));
        keys(&mut ed, "right");
        assert_eq!(text_of(&ed, 0), "call @261209.");
        let mut ed = typed_on_monday("call @wed");
        keys(&mut ed, "home a-bksp");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("call @wed", 9));
        keys(&mut ed, "down");
        assert_eq!(text_of(&ed, 0), "call @261209");
        // The word can be changed there before the cursor leaves it.
        let mut ed = typed_on_monday("call @wed ");
        keys(&mut ed, "a-bksp bksp bksp bksp");
        assert_eq!(text_of(&ed, 0), "call @");
        type_text(&mut ed, "fri ");
        assert_eq!(text_of(&ed, 0), "call @261211");
        // It can be put back, as any change.
        let mut ed = typed_on_monday("call @wed ");
        keys(&mut ed, "a-bksp as-bksp");
        assert_eq!(text_of(&ed, 0), "call @261209");
        // A word that is no date is typed as any text is: one change.
        let mut ed = typed_on_monday("at @walmart buy milk");
        assert_eq!(ed.history.count(), 1);
        keys(&mut ed, "a-bksp");
        assert_eq!(text_of(&ed, 0), "");
        // The undo itself makes no date, and neither does putting back:
        // the word that either leaves is a date at the next key.
        let mut ed = typed_on_monday("@wed");
        keys(&mut ed, "a-bksp");
        assert_eq!(text_of(&ed, 0), "");
        keys(&mut ed, "as-bksp");
        assert_eq!(text_of(&ed, 0), "@wed");
        keys(&mut ed, "space");
        assert_eq!(text_of(&ed, 0), "@261209");
    }

    /// A date that was taken back and is made again, by the cursor leaving
    /// its word, is the change that was to be put back: the changes that
    /// were taken back before it can still be put back, and the dot goes
    /// where they come to what was saved.
    #[test]
    fn a_date_made_again_leaves_the_rest_to_put_back() {
        let mut ed = typed_on_monday("call @wed about it");
        assert_eq!(text_of(&ed, 0), "call @261209 about it");
        ed.set_changed(false); // saved
        keys(&mut ed, "a-bksp a-bksp");
        assert_eq!((text_of(&ed, 0).as_str(), ed.changed), ("call @wed", true));
        keys(&mut ed, "home");
        assert_eq!(
            (
                text_of(&ed, 0).as_str(),
                ed.changed,
                ed.history.has_undone()
            ),
            ("call @261209", true, true)
        );
        keys(&mut ed, "as-bksp");
        assert_eq!(
            (text_of(&ed, 0).as_str(), ed.changed),
            ("call @261209 about it", false)
        );
        // Another change in its place leaves nothing to put back.
        let mut ed = typed_on_monday("call @wed about it");
        keys(&mut ed, "a-bksp a-bksp bksp");
        type_text(&mut ed, "d ");
        assert_eq!(text_of(&ed, 0), "call @261209");
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::NothingToRedo]);
    }

    /// What stays as it is: a word that is no date, one that the cursor was
    /// never at, one inside a word, one in a note, and any word in an editor
    /// that was given no clock.
    #[test]
    fn what_does_not_become_a_date() {
        for text in [
            "@walmart ",
            "@wedx ",
            "@wed- ",
            "@wed@ ",
            "@wed_ ",
            "joe@wed ",
            "@ wed ",
            "@13/1 ",
            "@yesterday ",
            "wed 12/9 ",
        ] {
            assert_eq!(
                text_of(&typed_on_monday(text), 0),
                text.trim_end(),
                "{text}"
            );
        }
        // A word goes on with the text right behind it.
        let mut ed = typed_on_monday("x");
        keys(&mut ed, "home");
        type_text(&mut ed, "@wed");
        keys(&mut ed, "end");
        assert_eq!(text_of(&ed, 0), "@wedx");
        // The cursor was never at the word of a paste, or of the file.
        let mut ed = typed_on_monday("");
        ed.paste("@wed and").unwrap();
        type_text(&mut ed, " ");
        keys(&mut ed, "home end");
        assert_eq!(text_of(&ed, 0), "@wed and");
        // A note's text has no tags.
        let mut ed = typed_on_monday("");
        keys(&mut ed, "f9");
        type_text(&mut ed, "@wed and ");
        keys(&mut ed, "esc");
        assert_eq!(ed.lines[0].note.as_deref(), Some(&b"@wed and"[..]));
        // Without a clock nothing is a date, and `a-x` does nothing.
        let mut ed = Editor::new();
        type_text(&mut ed, "@wed ");
        assert_eq!(keys(&mut ed, "a-x"), [Outcome::Done]);
        assert_eq!((text_of(&ed, 0).as_str(), ed.history.count()), ("@wed", 1));
    }

    /// A headline without room for the date keeps the word, and says so once.
    #[test]
    fn a_date_that_does_not_fit() {
        let mut ed = dotted(&[&format!("{} @wed", "x".repeat(MAX_HEADLINE_CHARS - 7))]);
        keys(&mut ed, "end");
        assert_eq!(ed.lines[0].text.len(), MAX_HEADLINE_CHARS - 2);
        type_text(&mut ed, " ");
        assert_eq!(ed.lines[0].text.len(), MAX_HEADLINE_CHARS - 2);
        assert!(text_of(&ed, 0).ends_with(" @wed"));
        assert!(ed.date_unfit() && !ed.date_unfit());
        // A date that is shorter than its word fits a full headline.
        let mut ed = dotted(&[&format!(
            "{} @12/09/2026",
            "x".repeat(MAX_HEADLINE_CHARS - 12)
        )]);
        keys(&mut ed, "end");
        assert_eq!(ed.lines[0].text.len(), MAX_HEADLINE_CHARS);
        keys(&mut ed, "home");
        assert!(text_of(&ed, 0).ends_with(" @261209") && !ed.date_unfit());
    }

    /// `a-x` marks the cursor's headline done with today's date, and takes
    /// the mark away from one that has it.
    #[test]
    fn a_x_marks_done_and_not_done() {
        let mut ed = typed_on_monday("call the bank");
        keys(&mut ed, "home right");
        ed.set_changed(false);
        assert_eq!(keys(&mut ed, "a-x"), [Outcome::Done]);
        assert_eq!(
            (text_of(&ed, 0).as_str(), ed.pos()),
            ("call the bank @!261207", 1)
        );
        assert!(ed.changed);
        assert_eq!(keys(&mut ed, "a-x"), [Outcome::Done]);
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("call the bank", 1));
        // It is a change like any.
        keys(&mut ed, "a-bksp");
        assert_eq!(text_of(&ed, 0), "call the bank @!261207");
        // A headline without text, and one that is full.
        let mut ed = typed_on_monday("");
        keys(&mut ed, "a-x");
        assert_eq!(text_of(&ed, 0), "@!261207");
        let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS - 8)]);
        keys(&mut ed, "end");
        assert_eq!(keys(&mut ed, "a-x"), [Outcome::Full]);
        assert_eq!(ed.lines[0].text.len(), MAX_HEADLINE_CHARS - 8);
        keys(&mut ed, "bksp");
        assert_eq!(keys(&mut ed, "a-x"), [Outcome::Done]);
        assert_eq!(ed.lines[0].text.len(), MAX_HEADLINE_CHARS);
        // A mark typed by hand counts, wherever it is, with a date or
        // without. The cursor stays on its character.
        let mut ed = typed_on_monday("pay @!261201 the rent");
        keys(&mut ed, "a-x");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("pay the rent", 12));
        let mut ed = typed_on_monday("@! pay the rent @!261130");
        keys(&mut ed, "home c-f c-f");
        assert_eq!(ed.pos(), 7);
        keys(&mut ed, "a-x");
        assert_eq!((text_of(&ed, 0).as_str(), ed.pos()), ("pay the rent", 4));
    }

    /// A row has the columns of its URLs and local paths, with trailing
    /// punctuation and quotes outside them and only the window's part shown.
    #[test]
    fn a_row_has_the_columns_of_its_urls() {
        let text = r#"see "https://a.example/x", file:///tmp/a.b (https://b.example/y) and /tmp/z. ~/notes/a."#;
        let mut ed = typed_on_monday(text);
        ed.set_size(3, 120);
        let start = ed.text_col(0);
        let cols = |url: &str| {
            let at = text.find(url).unwrap();
            start + at..start + at + url.len()
        };
        assert_eq!(
            ed.window()[0].urls,
            [
                cols("https://a.example/x"),
                cols("file:///tmp/a.b"),
                cols("https://b.example/y"),
                cols("/tmp/z"),
                cols("~/notes/a"),
            ]
        );
        let ed = typed_on_monday("no links here, only text.");
        assert!(ed.window()[0].urls.is_empty());

        // A long headline in a narrow window: off-screen URLs are dropped and
        // one that is partly on screen keeps its visible columns.
        let text = "/first https://a.example/abcdefghijklmnopqrstuvwxyz x";
        let mut ed = typed_on_monday(text);
        ed.set_size(3, 30);
        assert_eq!(ed.window()[0].urls, [0..26]);
        let text = "ok https://a.example/abcdefghijklmnopqrstuvwxyz";
        let mut ed = typed_on_monday(text);
        ed.set_size(3, 30);
        keys(&mut ed, "home");
        let start = ed.text_col(0);
        assert_eq!(ed.window()[0].urls, [start + 3..30]);
        let mut ed = typed_on_monday("aaa bbb ccc ddd eee fff ggg https://far.example/x");
        ed.set_size(3, 30);
        keys(&mut ed, "home");
        assert!(ed.window()[0].urls.is_empty());
    }

    /// The shared clipping rule keeps the visible part of a raw span, drops
    /// empty and wholly off-screen spans, and saturates at the window edges.
    #[test]
    fn window_span_clips_to_the_visible_columns() {
        assert_eq!(window_span(5..5, 0, 10), None);
        assert_eq!(window_span(2..4, 5, 10), None);
        assert_eq!(window_span(20..25, 5, 10), None);
        assert_eq!(window_span(4..5, 5, 10), None);
        assert_eq!(window_span(15..16, 5, 10), None);
        assert_eq!(window_span(5..5, 5, 0), None);
        assert_eq!(window_span(0..0, 5, 10), None);
        // Adjacent to a boundary still keeps the span.
        assert_eq!(window_span(5..8, 5, 10), Some(0..3));
        assert_eq!(window_span(14..15, 5, 10), Some(9..10));
        // Inside, partly cut on one side, and spanning the whole window.
        assert_eq!(window_span(6..8, 5, 10), Some(1..3));
        assert_eq!(window_span(2..7, 5, 10), Some(0..2));
        assert_eq!(window_span(12..20, 5, 10), Some(7..10));
        assert_eq!(window_span(2..20, 5, 10), Some(0..10));
        // Arithmetic saturates when left + cols would overflow.
        assert_eq!(window_span(0..5, usize::MAX, 10), None);
        assert_eq!(window_span(0..usize::MAX, usize::MAX, 10), None);
        assert_eq!(
            window_span(usize::MAX - 1..usize::MAX, usize::MAX - 2, 10),
            Some(1..2)
        );
        assert_eq!(
            window_span(0..usize::MAX, 0, usize::MAX),
            Some(0..usize::MAX)
        );
        assert_eq!(window_span(10..20, 5, usize::MAX), Some(5..15));
    }

    /// A row has the columns of its tags, and a word inside a tag is the
    /// tag's.
    #[test]
    fn a_row_has_the_columns_of_its_tags() {
        let ed = typed_on_monday("see OtL @bh @BH @bhx @261209");
        let start = ed.text_col(0);
        let row = &ed.window()[0];
        let cols = |from: usize, to: usize| start + from..start + to;
        let known = |cols| (cols, tag::Show::Known);
        assert_eq!(
            row.tags,
            [known(cols(8, 11)), known(cols(12, 15)), known(cols(21, 28))]
        );
        assert_eq!(
            (&row.links[..], &row.unmade[..]),
            (&[][..], &[cols(4, 7)][..])
        );
        // Only what the window shows of them.
        let mut ed = typed_on_monday("a tag far to the right, beyond the window's edge @spring");
        ed.set_size(5, 14);
        keys(&mut ed, "home");
        assert_eq!(ed.window()[0].tags, []);
    }

    /// An outline with tags, on Monday, December 7, 2026, at noon: a dot for
    /// each level.
    fn tagged() -> Editor {
        const LINES: [&str; 11] = [
            "Bank",
            ".call back @261207 @bh",
            "..ask about the fee",
            ".send the form @261209",
            "House",
            ".fix the gate @261130",
            ".pay the plumber @!261207",
            ".order seeds @spring",
            "Errands @261207",
            ".buy milk",
            ".call the bank @261215",
        ];
        dotted(&LINES)
    }

    /// An outline of these headlines, a dot for each level, on Monday,
    /// December 7, 2026, at noon.
    fn dotted(lines: &[&str]) -> Editor {
        let heads = lines.iter().map(|line| {
            let level = line.bytes().take_while(|&b| b == b'.').count();
            let mut h = Headline::empty(level, false);
            h.text = line.as_bytes()[level..].to_vec();
            h
        });
        let mut ed = Editor::with(heads.collect());
        ed.set_clock(monday_noon());
        ed
    }

    #[test]
    fn the_closed_triangle_counts_only_direct_children_of_an_unfinished_parent() {
        let mut ed = dotted(&[
            "Parent",
            ".One @!",
            "..Unfinished",
            ".Two @!261207",
            "Other",
            ".Child",
        ]);
        assert!(!ed.window()[0].dim_triangle);
        keys(&mut ed, "c-kp-");
        assert!(ed.window()[0].dim_triangle);
        keys(&mut ed, "a-x");
        assert!(!ed.window()[0].dim_triangle);
        keys(&mut ed, "a-bksp");
        assert!(ed.window()[0].dim_triangle);
        keys(&mut ed, "c-kp+ down down down a-x c-pgup c-kp-");
        assert!(!ed.window()[0].dim_triangle);

        for lines in [&["Leaf"][..], &["Parent", ".One @!bad", ".Two @!"]] {
            let mut ed = dotted(lines);
            keys(&mut ed, "c-kp-");
            assert!(!ed.window()[0].dim_triangle);
        }
    }

    #[test]
    fn move_under_root_keeps_the_closed_branch_and_undo_restores_it() {
        let mut lines = dotted(&[
            "Inbox",
            ".Book",
            "..Train",
            "...Ticket",
            ".Pack",
            "Trips",
            ".Old",
            "Other",
        ])
        .lines;
        lines[1].note = Some(b"note".to_vec());
        lines[1].open = false;
        lines[2].marked = true;
        lines[3].note = Some(b"details".to_vec());
        lines[5].open = false;
        lines[7].marked = true;
        for follow in [false, true] {
            let mut ed = Editor::with(lines.clone());
            ed.import_clipboard("keep").unwrap();
            keys(&mut ed, "down right right");
            let before = ed.to_otl().unwrap();
            assert_eq!(ed.move_under_root(5, follow), Some(3));
            assert_eq!(sound(&ed), Ok(()));
            assert_eq!(ed.history.count(), 1);
            assert_eq!(place(&ed), if follow { (4, None, 2) } else { (1, None, 0) });
            assert_eq!(ed.lines[2].open, follow);
            assert_eq!(ed.lines[4..7], lines[1..4]);
            assert_eq!(ed.lines[7], lines[7]);
            assert_eq!(ed.lines[1], lines[4]);
            assert_eq!(ed.lines[3], lines[6]);
            assert_eq!(ed.text_clipboard, [b"keep"]);
            let after = ed.to_otl().unwrap();
            let reopened = Editor::from_otl(&after).unwrap();
            assert_eq!(shape(&reopened), shape(&ed));
            assert!(reopened.lines[5].marked && reopened.lines[7].marked);
            assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
            assert_eq!(ed.to_otl().unwrap(), before);
            assert_eq!(place(&ed), (1, None, 2));
            assert!(!ed.changed());
            keys(&mut ed, "as-bksp");
            assert_eq!(ed.to_otl().unwrap(), after);
            assert_eq!(sound(&ed), Ok(()));
        }
    }

    #[test]
    fn move_under_root_can_relevel_in_place_and_stay_at_the_end() {
        let mut ed = dotted(&["A", ".B", "..C", "...D"]);
        keys(&mut ed, "down down");
        assert_eq!(ed.move_under_root(0, false), Some(2));
        assert_eq!(shape(&ed), ["A", ".B", ".C", "..D"]);
        assert_eq!(ed.text(), b"B");
        keys(&mut ed, "down");
        assert_eq!(ed.move_under_root(0, true), Some(0));
        assert_eq!(ed.history.count(), 1);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["A", ".B", "..C", "...D"]);
        let mut ed = dotted(&["A", ".B", "C", ".D", "E", ".F"]);
        keys(&mut ed, "down down down down");
        assert_eq!(ed.move_under_root(0, false), Some(2));
        assert_eq!(shape(&ed), ["A", ".B", ".E", "..F", "C", ".D"]);
        assert_eq!(ed.text(), b"D");
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn typing_the_same_text_as_a_replacement_keeps_the_remaining_redo() {
        let mut ed = dotted(&["a"]);
        keys(&mut ed, "c-q a a enter a b enter a end c");
        assert_eq!(ed.text(), b"abc");
        keys(&mut ed, "a-bksp a-bksp end b as-bksp");
        assert_eq!(ed.text(), b"abc");
    }

    #[test]
    fn repeating_a_saved_move_by_hand_keeps_a_temporary_mark_temporary() {
        let mut ed = dotted(&["A", "B"]);
        assert_eq!(ed.move_under_root(1, false), Some(1));
        ed.set_changed(false);
        keys(&mut ed, "a-bksp c-k l");
        assert_eq!(ed.move_under_root(1, false), Some(1));
        assert!(ed.lines[1].marked && !ed.changed());
    }

    #[test]
    fn a_hidden_block_copy_cannot_move_the_cursor_after_an_unrelated_question() {
        let mut ed = dotted(&["Parent", ".Child"]);
        keys(&mut ed, "down c-k l up c-kp- c-k c");
        assert!(ed.notice().is_none() && !ed.changed());
        keys(&mut ed, "c-y y");
        assert_eq!(shape(&ed), [""]);
        sound(&ed).unwrap();
    }

    #[test]
    fn leaving_a_filter_for_a_link_keeps_the_window_on_visible_rows() {
        let mut ed = dotted(&["Parent", ".@261207 WikiWord", "Next", "WikiWord"]);
        keys(&mut ed, "c-kp-");
        assert_eq!(ed.filter(Filter::Today), Outcome::Done);
        assert!(ed.go_to_headline(3));
        assert!(!ed.lines[0].open);
        sound(&ed).unwrap();
        keys(&mut ed, "a-left a-right");
        sound(&ed).unwrap();
    }

    #[test]
    fn deleting_one_of_two_identical_siblings_preserves_each_notes_undo() {
        let mut lines = dotted(&["Twin", "Twin"]).lines;
        lines[0].note = Some(b"a".to_vec());
        lines[1].note = Some(b"ab".to_vec());
        let mut ed = Editor::with(lines);
        keys(&mut ed, "f9 end b esc c-y y a-bksp f9");
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!(note_text(&ed, 0), "a");
        keys(&mut ed, "esc down f9");
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::NothingToUndo]);
        assert_eq!(note_text(&ed, 1), "ab");
    }

    #[test]
    fn a_jump_follows_the_surviving_twin_across_deletion_and_undo() {
        let mut ed = dotted(&["see WikiWord", "see WikiWord", "WikiWord"]);
        keys(&mut ed, "down end");
        assert!(ed.go_to_headline(2));
        keys(&mut ed, "c-pgup c-y");
        assert_eq!(ed.jumps.back.last().map(|stop| stop.head), Some(0));
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.jumps.back.last().map(|stop| stop.head), Some(1));
        keys(&mut ed, "as-bksp a-left");
        assert_eq!((ed.cur, ed.pos()), (0, 12));
    }

    #[test]
    fn redo_restores_a_new_first_headline_to_its_original_part() {
        let mut ed = dotted(&["A", "B", "Outside"]);
        keys(&mut ed, "c-k l down c-k l c-k [ home enter");
        assert_eq!(in_sight(&ed), ["A", "", "B+"]);
        for _ in 0..2 {
            keys(&mut ed, "a-bksp as-bksp");
            assert_eq!(ed.hoists[0].part_at(1), ed.hoists[0].part_at(2));
        }
        assert_eq!(keys(&mut ed, "c-up"), [Outcome::Done]);
        assert_eq!(in_sight(&ed), ["A", "B+", ""]);
    }

    #[test]
    fn redo_before_a_single_hoisted_headline_stays_inside_the_hoist() {
        for filter in [false, true] {
            let mut ed = dotted(&["A", "B @261207", "Outside"]);
            keys(&mut ed, "down");
            if filter {
                assert_eq!(ed.filter(Filter::Today), Outcome::Done);
            } else {
                keys(&mut ed, "a-[");
            }
            keys(&mut ed, "home enter");
            let before = in_sight(&ed);
            assert_eq!(before.len(), 2);
            keys(&mut ed, "a-bksp as-bksp");
            assert_eq!(in_sight(&ed), before);
            assert_eq!(ed.hoisted_by(), filter.then_some(Filter::Today));
            sound(&ed).unwrap();
        }
    }

    #[test]
    fn recovery_outside_an_empty_part_leaves_the_hoist() {
        let old = dotted(&["A", "Q", ".B", "R", "Z"]);
        let mut ed = dotted(&["A", "Q", ".B", "Z"]);
        let lost = crate::lost::taken_away(&old.lines, &ed.lines, "then");
        keys(&mut ed, "c-k l down down c-k l c-k [ c-y");
        assert_eq!(in_sight(&ed), ["A"]);
        assert_eq!(ed.bring_back(&lost[0]), Some(Back::After(b"Q".to_vec())));
        assert!(ed.hoisted().is_none());
        assert_eq!(shape(&ed), ["A", "Q", "R", "Z"]);
        sound(&ed).unwrap();
    }

    #[test]
    fn hoisting_away_from_an_imported_long_headline_limits_the_new_column() {
        let mut ed = dotted(&["short", &"x".repeat(MAX_HEADLINE_CHARS + 1)]);
        keys(&mut ed, "c-k l down end");
        assert_eq!(ed.pos(), MAX_HEADLINE_CHARS + 1);
        keys(&mut ed, "c-k [");
        assert_eq!(ed.pos(), MAX_HEADLINE_CHARS);
        assert_eq!(ed.text(), b"short");
        assert!(ed.cursor_col() < ed.cols);
    }

    #[test]
    fn imported_headlines_allow_dates_without_growth_and_clamp_after_shrinking() {
        let mut ed = dotted(&[&format!("{} @sunday", "x".repeat(MAX_HEADLINE_CHARS - 7))]);
        assert_eq!(ed.text().len(), MAX_HEADLINE_CHARS + 1);
        keys(&mut ed, "end c-4");
        assert!(!ed.date_unfit());
        assert!(ed.text().ends_with(b" @261213"));

        let mut ed = dotted(&[&format!("{} y", "x".repeat(MAX_HEADLINE_CHARS))]);
        keys(&mut ed, "end bksp");
        assert_eq!(ed.text().len(), MAX_HEADLINE_CHARS);
        assert_eq!(ed.pos(), MAX_HEADLINE_CHARS);
        sound(&ed).unwrap();
    }

    #[test]
    fn moving_to_another_note_clamps_the_headline_window_before_drawing() {
        let mut heads = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS + 100), "next"]).lines;
        for head in &mut heads {
            head.note = Some(b"content".to_vec());
        }
        let mut ed = Editor::with(heads);
        keys(&mut ed, "end f9 c-q z esc");
        assert_eq!(ed.text(), b"next");
        assert_eq!(ed.pos(), MAX_HEADLINE_CHARS);
        assert!(ed.cursor_col() < ed.cols);
    }

    #[test]
    fn reversing_a_selection_can_trim_an_imported_long_headline() {
        let mut ed = dotted(&[&format!(" {}", "x".repeat(MAX_HEADLINE_CHARS))]);
        keys(&mut ed, "f10 end c-s");
        assert_eq!(ed.text(), &[b'x'; MAX_HEADLINE_CHARS]);
        assert_eq!(ed.pos(), MAX_HEADLINE_CHARS);
        sound(&ed).unwrap();
    }

    #[test]
    fn a_jump_back_restores_siblings_added_within_one_part() {
        for from_first in [false, true] {
            let mut ed = dotted(&["A", "WikiWord"]);
            keys(&mut ed, "a-[ end enter text:see space text:WikiWord");
            if from_first {
                keys(&mut ed, "up");
            }
            assert!(ed.go_to_headline(2));
            keys(&mut ed, "a-left");
            assert_eq!(in_sight(&ed), ["A", "see WikiWord"]);
            assert!(matches!(ed.hoisted(), Some(Hoisted::Headline(_))));
            assert_eq!(ed.cur, usize::from(!from_first));
            if from_first {
                keys(&mut ed, "down");
            }
            assert_eq!(keys(&mut ed, "c-up"), [Outcome::Done]);
            assert_eq!(in_sight(&ed), ["see WikiWord", "A"]);
            sound(&ed).unwrap();
        }
    }

    #[test]
    fn a_repeat_insertion_cannot_replay_changes_to_a_different_headline() {
        let mut ed = dotted(&["A", "WikiWord"]);
        keys(&mut ed, "end enter x a-bksp a-bksp enter");
        assert!(ed.go_to_headline(2));
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::NothingToRedo]);
        assert_eq!(keys(&mut ed, "a-left"), [Outcome::Done]);
        assert_eq!(ed.cur, 1);
        sound(&ed).unwrap();
    }

    #[test]
    fn recovery_prefers_the_nearest_matching_parent_and_sibling() {
        for original in [
            &["P", ".A", ".A", ".C", "Z"][..],
            &["P", ".A", "P", ".A", ".C", "Z"],
            &["P", "P", ".C", "Z"],
            &["", ".C", "Z"],
            &["P", ".", ".C", "Z"],
        ] {
            let old = dotted(original);
            let mut now = original.to_vec();
            now.remove(now.len() - 2);
            let mut ed = dotted(&now);
            let lost = crate::lost::taken_away(&old.lines, &ed.lines, "then");
            assert!(ed.bring_back(&lost[0]).is_some(), "{original:?}");
            assert_eq!(shape(&ed), original, "{original:?}");
            sound(&ed).unwrap();
        }
    }

    #[test]
    fn undo_restores_a_part_after_its_original_root_was_removed() {
        let mut ed = dotted(&["A", "B", "Outside"]);
        keys(
            &mut ed,
            "c-k l down c-k l c-k [ end enter x up c-y c-y a-bksp",
        );
        assert_eq!(in_sight(&ed), ["A", "x"]);
        assert_eq!(keys(&mut ed, "c-up"), [Outcome::AcrossParts]);
    }

    #[test]
    fn different_transfers_of_identical_headlines_do_not_share_redo() {
        let mut ed = dotted(&["Twin", "Twin", "Twin"]);
        keys(
            &mut ed,
            "c-k l c-pgdn c-k v c-pgup x a-bksp a-bksp c-pgup down c-k l c-pgdn c-k v",
        );
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::NothingToRedo]);
        sound(&ed).unwrap();
    }

    #[test]
    fn undoing_a_transfer_keeps_the_previous_position_on_the_right_headline() {
        let mut ed = dotted(&["A", "B", "C"]);
        keys(&mut ed, "c-k l down down c-k v a-bksp c-q p");
        assert_eq!(ed.text(), b"B");
    }

    #[test]
    fn a_transfer_of_identical_twins_can_move_a_saved_mark() {
        let mut ed = dotted(&["Twin", "Twin"]);
        keys(&mut ed, "f7");
        ed.set_changed(false);
        keys(&mut ed, "down c-k v");
        assert!(ed.changed() && ed.lines[1].marked);
        keys(&mut ed, "a-bksp");
        assert!(!ed.changed() && ed.lines[0].marked);
        keys(&mut ed, "as-bksp");
        assert!(ed.changed() && ed.lines[1].marked);
    }

    #[test]
    fn recovery_ranks_the_parents_of_the_actual_surviving_candidates() {
        let mut old = dotted(&["P", ".X", "P", ".Item"]);
        old.lines[3].note = Some(b"lost".to_vec());
        let new = dotted(&["P", ".X", "P", ".Item"]);
        let lost = crate::lost::taken_away(&old.lines, &new.lines, "then");
        let mut ed = dotted(&["Q", ".Item", "P", ".X", "P", ".Item"]);
        assert_eq!(ed.bring_back(&lost[0]), Some(Back::After(b"Item".to_vec())));
        assert_eq!(ed.cur, 6);
        assert_eq!(ed.lines[6].note_bytes(), b"lost");
    }

    #[test]
    fn recovery_prefers_the_surviving_notes_parent_after_later_insertions() {
        let mut old = dotted(&["P", ".Item", "Q", ".Item"]);
        old.lines[3].note = Some(b"lost".to_vec());
        let new = dotted(&["P", ".Item", "Q", ".Item"]);
        let lost = crate::lost::taken_away(&old.lines, &new.lines, "then");
        let mut ed = dotted(&["first", "second", "P", ".Item", "Q", ".Item"]);
        assert_eq!(ed.bring_back(&lost[0]), Some(Back::After(b"Item".to_vec())));
        assert_eq!(ed.cur, 6);
    }

    #[test]
    fn undo_restores_a_deleted_part_even_when_the_preceding_part_is_adjacent() {
        let mut ed = dotted(&["A", "B", "Outside"]);
        keys(&mut ed, "c-k l down c-k l c-k [ c-y");
        assert_eq!(in_sight(&ed), ["A"]);
        for _ in 0..2 {
            keys(&mut ed, "a-bksp");
            assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
            assert_eq!(keys(&mut ed, "c-up"), [Outcome::AcrossParts]);
            keys(&mut ed, "as-bksp");
            assert_eq!(in_sight(&ed), ["A"]);
            sound(&ed).unwrap();
        }
    }

    #[test]
    fn deleting_the_other_twin_does_not_replay_edits_on_its_sibling() {
        let mut ed = dotted(&["Twin", "Twin"]);
        keys(&mut ed, "c-k l c-y x a-bksp a-bksp");
        assert_eq!(ed.lines.len(), 2);
        assert!(ed.lines[0].marked && !ed.lines[1].marked);
        keys(&mut ed, "c-pgdn c-y");
        assert!(ed.lines[0].marked);
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::NothingToRedo]);
    }

    #[test]
    fn moving_identical_siblings_inside_a_hoist_tracks_marks_and_jumps() {
        for (start, command, end) in [(2, "c-down", 4), (4, "c-up", 2)] {
            let mut ed = dotted(&[
                "Gap", "Root", ".Twin", "..Child", ".Twin", "..Child", "Tail",
            ]);
            ed.go_to_headline(start);
            ed.go_to_headline(1);
            keys(&mut ed, "a-[");
            ed.go_to(start - 1);
            keys(&mut ed, "c-k l");
            keys(&mut ed, command);
            assert_eq!(ed.jumps.back.last().unwrap().head, end);
            assert!(ed.headlines()[end].marked);
            assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
            assert_eq!(ed.jumps.back.last().unwrap().head, start);
            assert!(ed.headlines()[start].marked);
            keys(&mut ed, "as-bksp a-left");
            assert_eq!(ed.whole(ed.cur), end);
            assert!(ed.current().unwrap().marked);
            assert_eq!(sound(&ed), Ok(()));
        }
    }

    #[test]
    fn move_under_root_tracks_identical_siblings_by_position() {
        let mut lines = dotted(&["A", ".Twin", ".Twin", ".Twin"]).lines;
        lines[1].marked = true;
        let mut ed = Editor::with(lines);
        keys(&mut ed, "down");
        assert!(ed.go_to_headline(0));
        keys(&mut ed, "down");
        assert_eq!(ed.move_under_root(0, false), Some(1));
        assert!(ed.lines[3].marked);
        assert_eq!(ed.jumps.back.last().unwrap().head, 3);
        ed.set_changed(false);
        keys(&mut ed, "a-bksp");
        assert!(ed.lines[1].marked && ed.changed());
        assert_eq!(ed.jumps.back.last().unwrap().head, 1);
        keys(&mut ed, "as-bksp a-left");
        assert_eq!(ed.cur, 3);
        assert!(ed.lines[3].marked && !ed.changed());
    }

    #[test]
    fn move_under_root_undo_preserves_later_marks_and_folds() {
        let mut ed = dotted(&["A", "Gap", ".Kid", "B"]);
        keys(&mut ed, "c-k l");
        assert_eq!(ed.move_under_root(3, false), Some(1));
        keys(&mut ed, "c-kp- c-k l a-bksp");
        assert_eq!(shape(&ed), ["A", "Gap+", ".Kid", "B"]);
        assert!(ed.lines[..3].iter().all(|h| h.marked));
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp");
        assert_eq!(shape(&ed), ["Gap+", ".Kid", "B", ".A"]);
        assert!(ed.lines[..2].iter().all(|h| h.marked));
        assert!(ed.lines[3].marked);
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn move_under_root_undo_leaves_a_hoist_that_cuts_through_twins() {
        let mut ed = dotted(&["R", ".Twin", ".Twin"]);
        keys(&mut ed, "down c-k l");
        assert_eq!(ed.move_under_root(0, false), Some(1));
        keys(&mut ed, "a-[ a-bksp");
        assert!(ed.hoists.is_empty());
        assert!(ed.current().unwrap().marked && !ed.changed());
    }

    #[test]
    fn a_level_change_that_would_wrap_cannot_be_saved_or_exported() {
        let mut lines: Vec<_> = (0..=32768)
            .map(|level| Headline::empty(level, false))
            .collect();
        lines.push(Headline::empty(0, false));
        let mut ed = Editor::with(lines);
        let original = ed.to_otl().unwrap();
        let tree = crate::format::build_tree(&parse_otl(&original, "cp437").unwrap().recs);
        assert!(crate::format::serialize_tree_to_otl(&tree, "cp437").unwrap() == original);
        ed.go_to(32768);
        keys(&mut ed, "a-enter");
        assert!(ed.to_otl().is_err());
        assert!(ed.portion_otl().is_err());
        keys(&mut ed, "a-bksp");
        assert_eq!(
            Editor::from_otl(&ed.to_otl().unwrap())
                .unwrap()
                .lines
                .last()
                .unwrap()
                .level,
            0
        );
    }

    #[test]
    fn move_under_root_rejects_a_level_delta_that_cannot_be_saved() {
        let mut lines: Vec<_> = (0..=32768)
            .map(|level| Headline::empty(level, false))
            .collect();
        lines.extend([Headline::empty(0, false), Headline::empty(0, false)]);
        let mut ed = Editor::with(lines);
        assert_eq!(ed.move_under_root(32769, false), None);
        assert!(!ed.changed());
        assert_eq!(ed.history.count(), 0);
    }

    #[test]
    fn move_under_root_requires_an_available_destination_and_the_whole_outline() {
        for mut ed in [Editor::new(), dotted(&["A", ".B"])] {
            assert_eq!(keys(&mut ed, "a-m"), [Outcome::NoMoveRoot]);
            assert!(!ed.changed());
        }
        let mut ed = dotted(&["A @261207", ".B", "B"]);
        for root in [0, 1, 3] {
            assert_eq!(ed.move_under_root(root, true), None);
        }
        keys(&mut ed, "a-[");
        assert_eq!(keys(&mut ed, "a-m"), [Outcome::MoveInHoist]);
        assert_eq!(ed.move_under_root(1, true), None);
        keys(&mut ed, "a-]");
        ed.filter(Filter::Today);
        assert_eq!(keys(&mut ed, "a-m"), [Outcome::MoveInHoist]);
        keys(&mut ed, "a-] f9");
        assert!(!matches!(
            keys(&mut ed, "a-m")[0],
            Outcome::ChooseRoot { .. }
        ));
        assert_eq!(ed.move_under_root(2, true), None);
        keys(&mut ed, "esc");
        ed.read_only = true;
        assert_eq!(keys(&mut ed, "a-m"), [Outcome::ReadOnly]);
        assert_eq!(ed.move_under_root(2, true), None);
        assert!(!ed.changed());
    }

    #[test]
    fn replace_all_in_separate_notes_preserves_the_active_note_and_undo() {
        let mut lines = dotted(&["Parent", ".A", ".Gap", ".B", "Tail"]).lines;
        lines[1].note = Some(b"cat one".to_vec());
        lines[2].note = Some(b"cat outside".to_vec());
        lines[3].note = Some(b"cat two".to_vec());
        let mut ed = Editor::with(lines);
        keys(&mut ed, "down c-k l down down c-k l c-k [");
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(under(&ed).as_deref(), Some("Parent"));
        keys(&mut ed, "c-pgup c-q a text:cat enter text:dog enter");
        assert_eq!(ed.notice(), Some(Notice::Replace));
        assert_eq!(place(&ed), (0, Some(0), 0));
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(2)]);
        assert!(ed.replacing.is_none() && ed.notice().is_none());
        assert_eq!(place(&ed), (1, Some(0), 3));
        assert_eq!(ed.note().unwrap().bytes().unwrap(), b"dog two");
        assert_eq!(sound(&ed), Ok(()));
        keys(&mut ed, "esc");
        assert_eq!(ed.history.count(), 1);
        assert_eq!(note_text(&ed, 1), "dog one");
        assert_eq!(note_text(&ed, 2), "cat outside");
        assert_eq!(note_text(&ed, 3), "dog two");
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(note_text(&ed, 1), "cat one");
        assert_eq!(note_text(&ed, 3), "cat two");
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp");
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(note_text(&ed, 1), "dog one");
        assert_eq!(note_text(&ed, 3), "dog two");
        keys(&mut ed, "f9 a-bksp");
        assert_eq!(ed.note().unwrap().bytes().unwrap(), b"cat two");
        assert_eq!(note_text(&ed, 1), "dog one");
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn replace_all_in_a_hidden_note_keeps_prior_note_undo_and_resumes_at_the_last_hit() {
        let mut lines = dotted(&["Parent", ".Child", "Tail cat"]).lines;
        lines[1].note = Some(b"cat".to_vec());
        let mut ed = Editor::with(lines);
        keys(&mut ed, "down f9 text:Z esc up c-kp-");
        assert_eq!(ed.window().len(), 2);
        keys(&mut ed, "c-q a text:cat enter text:dog enter a");
        assert_eq!(place(&ed), (2, None, 8));
        let found = keys(&mut ed, "f10 text:dog f3");
        assert_eq!(found.last(), Some(&forward_find("dog", false)));
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.cur, 1);
        assert_eq!(note_text(&ed, 1), "Zcat");
        keys(&mut ed, "f9 a-bksp");
        assert_eq!(note_text(&ed, 1), "cat");
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn replace_all_restores_text_columns_when_parts_have_different_indents() {
        let mut ed = dotted(&["Parent", ".One cat", "gap", "Two", ".three", "..Four cat"]);
        keys(&mut ed, "down c-k l c-pgdn c-k l c-k [");
        keys(&mut ed, "c-q a text:cat enter text:dogs enter");
        assert_eq!(place(&ed), (0, None, 4));
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(2)]);
        assert_eq!(place(&ed), (1, None, 9));
        keys(&mut ed, "a-bksp");
        assert_eq!(place(&ed), (0, None, 4));
        keys(&mut ed, "as-bksp");
        assert_eq!(place(&ed), (1, None, 9));
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn find_reveals_closed_descendants_in_both_directions_within_the_hoist() {
        let mut ed = dotted(&[
            "outside", "Parent", ".Branch", "..Sienna", ".End", "outside",
        ]);
        keys(&mut ed, "down a-[ down c-kp- down c-k l c-pgup");
        assert_eq!(ed.window().len(), 3);
        keys(&mut ed, "f10 text:sienna f3");
        assert_eq!(place(&ed), (2, None, 0));
        assert_eq!(ed.window().len(), 4);
        keys(&mut ed, "up c-kp- down f4");
        assert_eq!(place(&ed), (2, None, 0));
        assert_eq!(ed.window().len(), 4);
        for step in keys(&mut ed, "f10 text:outside f3 f4").iter().rev().take(2) {
            assert!(matches!(step, Outcome::Find { found: false, .. }));
        }
        assert!(!ed.changed());
    }

    #[test]
    fn replace_all_searches_closed_branches_in_a_nested_filter_and_undo_stays_there() {
        let mut ed = dotted(&[
            "red",
            "Parent",
            ".A @261207",
            "..red",
            ".red gap",
            ".B red @261207",
            "red",
        ]);
        keys(&mut ed, "down a-[ down c-kp-");
        assert_eq!(ed.filter(Filter::Today), Outcome::Done);
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        keys(&mut ed, "c-pgdn c-q a text:red enter text:blue enter");
        assert_eq!(place(&ed), (1, None, 0));
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(2)]);
        let expected = [
            "red",
            "Parent",
            ".A @261207",
            "..blue",
            ".red gap",
            ".B blue @261207",
            "red",
        ];
        assert_eq!(shape(&ed), expected);
        assert_eq!(
            shape(&Editor::from_otl(&ed.to_otl().unwrap()).unwrap()),
            expected
        );
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.hoisted_by(), Some(Filter::Today));
        assert_eq!(in_sight(&ed), ["A @261207", ".red", "B red @261207"]);
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp");
        assert_eq!(ed.hoisted_by(), Some(Filter::Today));
        assert_eq!(shape(&ed), expected);
        keys(&mut ed, "a-]");
        assert_eq!(in_sight(&ed)[0], "Parent");
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn undo_restores_the_edited_headlines_own_mark() {
        let mut ed = dotted(&["Title"]);
        keys(&mut ed, "x f7");
        assert!(ed.lines[0].marked);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["Title"]);
        assert!(!ed.lines[0].marked);
    }

    #[test]
    fn undo_and_redo_preserve_the_gap_between_deleted_headlines() {
        let mut ed = dotted(&["A", "Gap", ".Kid", "B", "Outside"]);
        keys(
            &mut ed,
            "c-k l down down down c-k l c-k y c-pgup c-kp- c-k l",
        );
        assert_eq!(shape(&ed), ["Gap+", ".Kid", "Outside"]);
        assert!(ed.lines[0].marked);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["A", "Gap+", ".Kid", "B", "Outside"]);
        assert!(ed.lines[1].marked);
        keys(&mut ed, "as-bksp");
        assert_eq!(shape(&ed), ["Gap+", ".Kid", "Outside"]);
        assert!(ed.lines[0].marked);
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn undo_of_a_title_change_keeps_the_unchanged_notes_redo() {
        let mut ed = dotted(&["Title"]);
        keys(&mut ed, "x f9 a a-bksp esc a-bksp");
        assert_eq!(shape(&ed), ["Title"]);
        keys(&mut ed, "f9 as-bksp esc");
        assert_eq!(ed.lines[0].note_bytes(), b"a");
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn replace_undo_leaves_the_unmatched_parent_it_opened_alone() {
        let mut ed = dotted(&["x", "Parent", ".x", "x"]);
        keys(
            &mut ed,
            "down c-kp- c-pgup c-q a x enter y enter a c-pgup down f7",
        );
        assert!(ed.lines[1].marked && ed.lines[1].open);
        for (key, value) in [("a-bksp", "x"), ("as-bksp", "y")] {
            keys(&mut ed, key);
            assert_eq!(shape(&ed), [value, "Parent", &format!(".{value}"), value]);
            assert!(ed.lines[1].marked);
            assert_eq!(sound(&ed), Ok(()));
        }
    }

    #[test]
    fn undo_and_redo_preserve_later_folds_and_marks_between_replaced_parts() {
        let mut ed = dotted(&["red", "gap", ".red", "red"]);
        keys(
            &mut ed,
            "c-k l c-pgdn c-k l c-k [ c-q a text:red enter text:blue enter a",
        );
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        keys(&mut ed, "a-] c-pgup down c-kp- c-k l");
        for (key, expected) in [("a-bksp", "red"), ("as-bksp", "blue")] {
            keys(&mut ed, key);
            assert_eq!(shape(&ed), [expected, "gap+", ".red", expected]);
            assert!(ed.lines[1].marked);
            assert!(!ed.lines[1].open);
            assert_eq!(sound(&ed), Ok(()));
        }
    }

    #[test]
    fn undo_leaves_a_new_hoist_that_excludes_a_replaced_headline_in_the_middle() {
        let mut ed = dotted(&["one red", "two red", "three red"]);
        keys(&mut ed, "c-q a text:red enter text:blue enter a");
        keys(&mut ed, "c-pgup c-k l down down c-k l c-k [");
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.hoisted(), None);
        assert_eq!(shape(&ed), ["one red", "two red", "three red"]);
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn replace_all_keeps_completed_changes_as_one_step_when_a_later_part_is_full() {
        let full = "x".repeat(MAX_HEADLINE_CHARS);
        let mut ed = dotted(&["x", "gap x", "x", &full, "x"]);
        keys(&mut ed, "c-k l down down c-k l down c-k l c-k [");
        keys(&mut ed, "c-q a x enter y y enter");
        assert_eq!(keys(&mut ed, "a"), [Outcome::ReplaceFull]);
        assert_eq!(ed.cur, 2);
        assert_eq!(shape(&ed), ["yy", "gap x", "yy", &full, "x"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(3)));
        assert_eq!(shape(&ed), ["x", "gap x", "x", &full, "x"]);
        assert!(!ed.changed());
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn find_and_replace_do_not_match_across_parts() {
        for term in ["text:tomcat", "text:tom space text:cat"] {
            let mut ed = dotted(&["a tom", "gap", "cat b"]);
            keys(&mut ed, "c-k l down down c-k l c-k [ c-pgup");
            let outcomes = keys(&mut ed, &format!("f10 {term} f3"));
            assert!(matches!(
                outcomes.last(),
                Some(Outcome::Find { found: false, .. })
            ));
            keys(&mut ed, &format!("c-q a {term} enter x enter"));
            assert_eq!(ed.notice(), Some(NOT_FOUND));
            assert!(!ed.changed());
        }
    }

    #[test]
    fn switching_between_notes_starts_a_new_outline_undo_step() {
        for switch in ["c-q z", "f3"] {
            let mut lines = dotted(&["A", "B"]).lines;
            for h in &mut lines {
                h.note = Some(b"cat".to_vec());
            }
            let mut ed = Editor::with(lines);
            keys(&mut ed, "f10 text:cat f3 home text:x end");
            keys(&mut ed, switch);
            assert_eq!((ed.cur, ed.note.is_some()), (1, true), "{switch}");
            keys(&mut ed, "home text:y esc a-bksp");
            assert_eq!(ed.cur, 1, "{switch}");
            assert_eq!(note_text(&ed, 0), "xcat");
            assert_eq!(note_text(&ed, 1), "cat");
            keys(&mut ed, "a-bksp");
            assert_eq!(ed.cur, 0);
            assert_eq!(note_text(&ed, 0), "cat");
        }
    }

    /// How the tags of the window's rows show, row by row.
    fn shown_tags(ed: &Editor) -> Vec<Vec<tag::Show>> {
        let shows = |row: Row| row.tags.into_iter().map(|(_, show)| show).collect();
        ed.window().into_iter().map(shows).collect()
    }

    fn under(ed: &Editor) -> Option<String> {
        ed.part_under().map(text_of_h)
    }

    fn text_of_h(h: &Headline) -> String {
        String::from_utf8_lossy(&h.text).into_owned()
    }

    /// A deadline (`@<`) and the date that says "not before" (`@>`): the
    /// word typed behind the sign becomes its date and keeps the sign.
    #[test]
    fn a_typed_word_behind_a_sign_becomes_its_date() {
        let ed = typed_on_monday("pay @<wed, start @>12/9 ");
        assert_eq!(text_of(&ed, 0), "pay @<261209, start @>261209");
        let mut ed = typed_on_monday("(@<tomorrow");
        keys(&mut ed, "enter");
        assert_eq!(text_of(&ed, 0), "(@<261208");
        // `bksp` is still at work on the word, the sign too.
        let mut ed = typed_on_monday("@>");
        keys(&mut ed, "bksp");
        type_text(&mut ed, "<fri ");
        assert_eq!(text_of(&ed, 0), "@<261211");
        // `a-bksp` takes the date back, and the word has its sign.
        let mut ed = typed_on_monday("pay @<fri ");
        assert_eq!(text_of(&ed, 0), "pay @<261211");
        keys(&mut ed, "a-bksp");
        assert_eq!(text_of(&ed, 0), "pay @<fri");
        // The sign is one, right behind the `@`; elsewhere it ends the word.
        for (typed, is) in [
            ("@<<wed ", "@<<wed"),
            ("@><wed ", "@><wed"),
            ("@< wed ", "@< wed"),
            ("@w<ed ", "@w<ed"),
            ("@<spring ", "@<spring"),
            ("@<walmart ", "@<walmart"),
            ("@<261209 ", "@<261209"),
            ("@wed<", "@261209<"),
            ("a@<wed ", "a@<wed"),
        ] {
            assert_eq!(text_of(&typed_on_monday(typed), 0), is, "{typed}");
        }
    }

    /// The headlines that the filters find by a deadline and by a date that
    /// says "not before", and how those tags show in a view.
    #[test]
    fn the_filters_find_a_deadline_s_headline() {
        use tag::Show::{Holds, Known};
        let lines = [
            "Taxes",
            ".file the return @<261209",
            ".pay the bill @<261207",
            ".gather the papers @>261208 @<261215",
            ".send the form @<261207_1500",
            "Garden",
            ".order seeds @>261201",
            ".plant them @>270301",
            ".mow @<261201 @!261207",
        ];
        let found = |filter: Filter, clock: Clock| -> Vec<String> {
            let mut ed = dotted(&lines);
            ed.set_clock(clock);
            if ed.filter(filter) != Outcome::Done {
                return Vec::new();
            }
            let top = ed.lines.iter().filter(|h| h.level == 0);
            top.map(|h| text_of_h(h).split(" @").next().unwrap().to_string())
                .collect()
        };
        let noon = monday_noon();
        let open = ["file the return", "send the form", "order seeds"];
        assert_eq!(found(Filter::Now, noon), open);
        assert_eq!(found(Filter::Today, noon), open);
        assert_eq!(
            found(Filter::Week, noon),
            [
                "file the return",
                "gather the papers",
                "send the form",
                "order seeds"
            ]
        );
        assert_eq!(found(Filter::Overdue, noon), ["pay the bill"]);
        assert_eq!(found(Filter::DoneThisWeek, noon), ["mow"]);
        // At 3 pm the deadline of that time has passed.
        let three = Clock {
            utc: noon.utc + 3 * 3600,
            ahead: 0,
        };
        assert_eq!(
            found(Filter::Now, three),
            ["file the return", "order seeds"]
        );
        assert_eq!(found(Filter::Today, three), open);
        assert_eq!(
            found(Filter::Overdue, three),
            ["pay the bill", "send the form"]
        );
        // Outside a view the tags are ones that otled knows, and in a view
        // they show what the filter makes of them.
        let mut ed = dotted(&lines);
        ed.set_clock(noon);
        assert_eq!(shown_tags(&ed)[1], [Known]);
        assert_eq!(shown_tags(&ed)[3], [Known, Known]);
        assert_eq!(ed.filter(Filter::Week), Outcome::Done);
        assert_eq!(
            shown_tags(&ed),
            [vec![Holds], vec![Holds, Holds], vec![Holds], vec![Holds]]
        );
        // The deadline of 3 pm turns as the clock does, the filter not run
        // again.
        ed.set_clock(three);
        assert_eq!(ed.filter(Filter::Now), Outcome::Done);
        ed.set_clock(noon);
        assert_eq!(in_sight(&ed).len(), 2);
        keys(&mut ed, "a-]");
        assert_eq!(ed.filter(Filter::Overdue), Outcome::Done);
        assert_eq!(shown_tags(&ed), [vec![Holds]]);
    }

    /// What there is to say of the tag that the cursor is on, for the status
    /// line: of a tag in the headline's text, on any of its characters.
    #[test]
    fn the_tag_at_the_cursor_has_something_to_say() {
        let said = |ed: &Editor| ed.tag_at_cursor();
        let mut ed = typed_on_monday("pay @<261211 now @bh");
        // Behind the text, and on a character that is no tag's.
        assert_eq!(said(&ed), None);
        keys(&mut ed, "home");
        assert_eq!(said(&ed), None);
        // On each character of the tag, the `@` and the last digit too.
        let deadline = Some("deadline Fri Dec 11: 4d away".to_string());
        for pos in 0..ed.text().len() {
            ed.set_pos(pos);
            let on = (4..12).contains(&pos);
            let hours = (17..20).contains(&pos);
            let is = said(&ed);
            assert_eq!(is == deadline, on, "{pos}");
            assert_eq!(is.is_some(), on || hours, "{pos}");
        }
        // By the clock that the program gave last.
        ed.set_pos(4);
        ed.set_clock(Clock {
            utc: monday_noon().utc + 4 * 86_400,
            ahead: 0,
        });
        let late = "deadline Fri Dec 11: overdue since today";
        assert_eq!(said(&ed).as_deref(), Some(late));
        // A done headline's deadline is not overdue.
        keys(&mut ed, "a-x");
        assert_eq!(text_of(&ed, 0), "pay @<261211 now @bh @!261211");
        assert_eq!(said(&ed).as_deref(), Some("deadline Fri Dec 11: today"));
        keys(&mut ed, "end left");
        assert_eq!(said(&ed).as_deref(), Some("done Fri Dec 11: today"));
        // Nothing while a note's window is open, and nothing without a clock.
        ed.set_pos(4);
        keys(&mut ed, "f9");
        type_text(&mut ed, "@261211");
        keys(&mut ed, "left");
        assert_eq!(said(&ed), None);
        keys(&mut ed, "esc");
        assert!(said(&ed).is_some());
        let mut ed = Editor::new();
        type_text(&mut ed, "@261211");
        keys(&mut ed, "left");
        assert_eq!(said(&ed), None);
    }

    /// A filter hoists the headlines that it finds, each with all that is
    /// under it, as `c-k [` hoists the block's: nothing is marked, and the
    /// outline is what it was.
    #[test]
    fn a_filter_s_view_has_the_headlines_that_it_finds() {
        use tag::Show::{Fails, Holds, Known};
        let mut ed = tagged();
        let whole = shape(&ed);
        // Outside a view a tag shows as one that otled knows.
        assert_eq!(shown_tags(&ed)[1], [Known, Known]);
        assert_eq!((ed.hoisted_by(), ed.last_filter()), (None, None));

        assert_eq!(ed.filter(Filter::Today), Outcome::Done);
        assert_eq!(
            in_sight(&ed),
            [
                "call back @261207 @bh",
                ".ask about the fee",
                "Errands @261207",
                ".buy milk",
                ".call the bank @261215"
            ]
        );
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        let today = Some(Filter::Today);
        assert_eq!((ed.hoisted_by(), ed.last_filter()), (today, today));
        assert_eq!((shape(&ed), ed.changed), (whole.clone(), false));
        assert!(ed.headlines().iter().all(|h| !h.marked) && !ed.block_shown);
        // The cursor is on the first found, and the status line can say
        // what that part is under: the other is from the top level.
        assert_eq!((ed.cur, under(&ed)), (0, Some("Bank".to_string())));
        keys(&mut ed, "down down");
        assert_eq!((ed.cur, under(&ed)), (2, None));
        // In the view a tag shows what the filter makes of it.
        let shown = [vec![Holds, Holds], vec![], vec![Holds], vec![], vec![Fails]];
        assert_eq!(shown_tags(&ed), shown);
        // And that at every key: the next day, without the filter run again.
        ed.set_clock(Clock {
            utc: monday_noon().utc + 86_400,
            ahead: 0,
        });
        assert_eq!(shown_tags(&ed)[0], [Fails, Holds]);
        ed.set_clock(monday_noon());
        // `a-]` leaves it as it leaves any hoist.
        assert_eq!(keys(&mut ed, "a-]"), [Outcome::Done]);
        assert_eq!((ed.hoisted(), ed.cur, shape(&ed)), (None, 8, whole));
        assert_eq!(ed.last_filter(), today);

        // Each filter finds its own.
        let mut found = Vec::new();
        for filter in Filter::ALL {
            let mut ed = tagged();
            assert_eq!(ed.filter(filter), Outcome::Done);
            let top = ed.lines.iter().filter(|h| h.level == 0);
            found.push(top.map(text_of_h).collect::<Vec<_>>());
        }
        let (call, errands) = ("call back @261207 @bh", "Errands @261207");
        assert_eq!(
            found,
            [
                vec![call, errands],
                vec![call, errands],
                vec![call, "send the form @261209", errands],
                vec!["fix the gate @261130"],
                vec!["pay the plumber @!261207"],
            ]
        );
        // Overdue asks the dates and the done marks, and no other tag.
        let mut ed = tagged();
        keys(&mut ed, "down");
        type_text(&mut ed, "@261130 ");
        ed.filter(Filter::Overdue);
        assert_eq!(text_of(&ed, 0), "@261130 call back @261207 @bh");
        assert_eq!(shown_tags(&ed)[..2], [vec![Holds, Fails], vec![]]);
        // And Done this week the done marks alone.
        let mut ed = tagged();
        keys(&mut ed, "down down down down down down end");
        type_text(&mut ed, " @261130 @! @bh");
        ed.filter(Filter::DoneThisWeek);
        assert_eq!(shown_tags(&ed), [vec![Holds, Fails]]);
    }

    /// A filter looks in closed headlines too. A headline that it finds
    /// there is in sight in its view, and stays hidden in the outline unless
    /// the cursor is on it when the view is left.
    #[test]
    fn a_filter_looks_in_closed_headlines() {
        let mut ed = tagged();
        keys(&mut ed, "c-kp-");
        assert!(!ed.lines[0].open);
        let whole = shape(&ed);
        ed.filter(Filter::Today);
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!((ed.cur, under(&ed)), (0, Some("Bank".to_string())));
        assert_eq!(sound(&ed), Ok(()));
        // Left from the other part, the outline is as it was.
        keys(&mut ed, "down down a-]");
        assert_eq!((ed.cur, shape(&ed)), (8, whole));
        assert_eq!(sound(&ed), Ok(()));
        // Left from the headline that was hidden, what hid it is open.
        ed.filter(Filter::Today);
        keys(&mut ed, "up up a-]");
        assert_eq!((ed.cur, ed.lines[0].open), (1, true));
        assert_eq!(sound(&ed), Ok(()));
        // A headline found under one that is found is in that one's part.
        let mut ed = tagged();
        keys(&mut ed, "c-pgdn end");
        type_text(&mut ed, " @261207");
        ed.filter(Filter::Today);
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(in_sight(&ed)[4], ".call the bank @261215 @261207");
    }

    /// A filter that finds nothing makes no view. `a-r` runs the view's
    /// filter again, and the new view takes the old one's place, as any
    /// filter's does that is run from inside a view.
    #[test]
    fn a_filter_again_and_one_that_finds_nothing() {
        use tag::Show::{Fails, Holds};
        let mut ed = tagged();
        assert_eq!(keys(&mut ed, "a-r"), [Outcome::NoFilter]);
        assert_eq!(keys(&mut ed, "a-f"), [Outcome::Filters]);
        // On Saturday nothing is for now: business hours are over.
        ed.set_clock(Clock {
            utc: monday_noon().utc + 5 * 86_400,
            ahead: 0,
        });
        assert_eq!(ed.filter(Filter::Now), Outcome::NothingFor(Filter::Now));
        assert_eq!((ed.hoisted(), ed.cur), (None, 0));
        ed.set_clock(monday_noon());

        // Marked done, a headline stays in the view, its done tag in red,
        // until the filter runs again.
        ed.filter(Filter::Today);
        keys(&mut ed, "a-x");
        assert_eq!(text_of(&ed, 0), "call back @261207 @bh @!261207");
        assert_eq!(shown_tags(&ed)[0], [Holds, Holds, Fails]);
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(keys(&mut ed, "a-r"), [Outcome::Done]);
        assert_eq!(
            in_sight(&ed),
            ["Errands @261207", ".buy milk", ".call the bank @261215"]
        );
        // One view took the other's place: one `a-]` leaves.
        assert_eq!(
            (ed.hoists.len(), ed.hoisted()),
            (1, Some(Hoisted::Parts(1)))
        );
        assert_eq!(ed.cur, 0);
        // With the last one done there is nothing for today, and no view:
        // the cursor is on its headline in the outline.
        keys(&mut ed, "a-x");
        assert_eq!(keys(&mut ed, "a-r"), [Outcome::NothingFor(Filter::Today)]);
        assert_eq!((ed.hoisted(), ed.cur), (None, 8));
        assert_eq!(sound(&ed), Ok(()));
        // Outside a view `a-r` runs the filter that ran last.
        keys(&mut ed, "a-x");
        assert_eq!(keys(&mut ed, "a-r"), [Outcome::Done]);
        assert_eq!(ed.hoisted_by(), Some(Filter::Today));
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(1)));

        // Another filter from inside the view takes its place too, and the
        // window that `a-]` gives back is the one from before the first.
        let mut ed = tagged();
        ed.set_size(4, 40);
        keys(&mut ed, "c-pgdn");
        let top = ed.top;
        assert!(top > 0);
        ed.filter(Filter::Today);
        ed.filter(Filter::Week);
        assert_eq!((ed.hoists.len(), ed.hoisted_by()), (1, Some(Filter::Week)));
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(3)));
        // The cursor stayed on its headline, which is in a part of the new
        // view too.
        assert_eq!(text_of(&ed, ed.cur), "call the bank @261215");
        keys(&mut ed, "a-]");
        assert_eq!((ed.hoisted(), ed.cur, ed.top), (None, 10, top));
    }

    /// A filter looks at what is in sight: inside a hoist, at the hoisted
    /// headlines alone. Its view is a hoist inside that one.
    #[test]
    fn a_filter_inside_a_hoist() {
        let mut ed = tagged();
        keys(&mut ed, "down down down down a-[");
        assert!(matches!(ed.hoisted(), Some(Hoisted::Headline(h)) if h.text == b"House"));
        assert_eq!(ed.filter(Filter::Today), Outcome::NothingFor(Filter::Today));
        assert_eq!(ed.hoists.len(), 1);
        assert_eq!(ed.filter(Filter::Overdue), Outcome::Done);
        assert_eq!(in_sight(&ed), ["fix the gate @261130"]);
        assert_eq!(
            (ed.hoists.len(), ed.hoisted()),
            (2, Some(Hoisted::Parts(1)))
        );
        assert_eq!(under(&ed), Some("House".to_string()));
        // A headline hoisted inside the view is still in the view: the tags
        // have the filter's colors, and `a-r` filters what is hoisted.
        keys(&mut ed, "a-enter");
        type_text(&mut ed, "buy hinges @261201");
        keys(&mut ed, "a-[");
        assert_eq!((ed.hoists.len(), ed.hoisted_by()), (3, None));
        assert_eq!(shown_tags(&ed), [vec![tag::Show::Holds]]);
        assert_eq!(keys(&mut ed, "a-r"), [Outcome::Done]);
        assert_eq!(
            (ed.hoists.len(), ed.hoisted_by()),
            (4, Some(Filter::Overdue))
        );
        assert_eq!(sound(&ed), Ok(()));
        keys(&mut ed, "a-] a-] a-] a-]");
        assert_eq!(ed.hoisted(), None);
        assert_eq!(
            shape(&ed)[5..7],
            [".fix the gate @261130", "..buy hinges @261201"]
        );
    }

    /// A filter's view stays a filter's view when a change is taken back in
    /// it, and when the cursor comes back to a place in it.
    #[test]
    fn a_filter_s_view_after_an_undo_and_on_the_way_back() {
        let mut ed = tagged();
        ed.filter(Filter::Today);
        keys(&mut ed, "down end");
        type_text(&mut ed, " twice");
        assert_eq!(text_of(&ed, 1), "ask about the fee twice");
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!(text_of(&ed, 1), "ask about the fee");
        assert_eq!(ed.hoisted_by(), Some(Filter::Today));
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::Done]);
        assert_eq!(text_of(&ed, 1), "ask about the fee twice");
        assert_eq!(ed.hoisted_by(), Some(Filter::Today));

        // To a headline outside the view, and back: both parts are there
        // again, the one in the closed headline too, which stays closed.
        let mut ed = tagged();
        keys(&mut ed, "c-kp-");
        ed.filter(Filter::Today);
        keys(&mut ed, "down down");
        assert_eq!(text_of(&ed, ed.cur), "Errands @261207");
        assert!(ed.go_to_headline(4));
        assert_eq!((ed.hoisted(), ed.cur), (None, 4));
        assert_eq!(keys(&mut ed, "a-left"), [Outcome::Done]);
        assert_eq!(ed.hoisted_by(), Some(Filter::Today));
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(text_of(&ed, ed.cur), "Errands @261207");
        assert!(!ed.headlines()[0].open);
        assert_eq!(sound(&ed), Ok(()));
        // And forward again, out of the view.
        assert_eq!(keys(&mut ed, "a-right"), [Outcome::Done]);
        assert_eq!((ed.hoisted(), ed.cur), (None, 4));
    }

    /// Where otled departs from SKPlus at the most a headline can hold
    /// (about_skplus/otled_differences.md); the cases are in DIFFERENT_ON_PURPOSE.
    #[test]
    fn at_the_limit() {
        // A full headline takes none, at its start as at its end.
        for at in ["home", "end"] {
            let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS)]);
            keys(&mut ed, at);
            assert_eq!(keys(&mut ed, "text:a"), [Outcome::Full], "{at}");
            assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);
        }

        // A headline with one place free takes one more at its start or its end.
        for (at, starts, ends) in [
            ("home", b"ax".as_slice(), b"xx".as_slice()),
            ("end", b"xx".as_slice(), b"xa".as_slice()),
        ] {
            let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS - 1)]);
            keys(&mut ed, at);
            assert_eq!(
                keys(&mut ed, "text:ab"),
                [Outcome::Done, Outcome::Full],
                "{at}"
            );
            assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);
            assert!(ed.headlines()[0].text.starts_with(starts), "{at}");
            assert!(ed.headlines()[0].text.ends_with(ends), "{at}");
        }

        // At the end of a full headline nothing more is shown, where SKPlus shows
        // the last character it refused.
        let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS)]);
        let outcomes = keys(&mut ed, "end text:abcdef");
        assert_eq!(outcomes[0], Outcome::Done);
        assert!(outcomes[1..].iter().all(|o| *o == Outcome::Full));
        assert_eq!(outcomes.len(), 7);
        assert!(ed.window()[0].text.ends_with("xx"));

        // The same at the farthest place the cursor goes in a short headline.
        let mut ed = dotted(&["short"]);
        ed.set_pos(MAX_HEADLINE_CHARS);
        ed.set_changed(false);
        assert_eq!(keys(&mut ed, "text:Z"), [Outcome::Full]);
        assert_eq!(ed.headlines()[0].text, b"short");
        assert!(!ed.changed());
    }

    /// Headlines above SKPlus's 254 characters work like any other, up to the
    /// file format's field limit.
    #[test]
    fn headlines_grow_to_the_format_limit() {
        // Typing and pasting above 254, and the exact limit round-trips.
        let mut ed = Editor::new();
        keys(&mut ed, "text:abc");
        assert_eq!(ed.paste(&"x".repeat(300)), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text.len(), 303);
        keys(&mut ed, "text:z");
        assert_eq!(ed.headlines()[0].text.len(), 304);

        let max = "x".repeat(MAX_HEADLINE_CHARS);
        let mut ed = Editor::new();
        assert_eq!(ed.paste(&max), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);
        assert_eq!(keys(&mut ed, "text:a"), [Outcome::Full]);
        let data = ed.to_otl().unwrap();
        let back = Editor::from_otl(&data).unwrap();
        assert_eq!(back.headlines()[0].text, max.as_bytes());

        // A replacement, a date and a done mark may not grow past the limit.
        let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS)]);
        keys(&mut ed, "c-q a text:xx enter text:yyy enter");
        assert_eq!(keys(&mut ed, "a"), [Outcome::ReplaceFull]);
        keys(&mut ed, "esc");
        ed.set_clock(monday_noon());
        keys(&mut ed, "end");
        assert_eq!(ed.date("20261205_1146 Sat "), Outcome::Full);
        assert_eq!(keys(&mut ed, "a-x"), [Outcome::Full]);

        // A done mark still fits up to the limit.
        let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS - 9)]);
        keys(&mut ed, "end");
        assert_eq!(keys(&mut ed, "a-x"), [Outcome::Done]);
        assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);

        // Joins above SKPlus's limit succeed, up to the limit, whether the
        // second headline has hidden children or not.
        let half = MAX_HEADLINE_CHARS / 2;
        let mut ed = dotted(&[&"x".repeat(half), &"y".repeat(300)]);
        keys(&mut ed, "end c-del");
        assert_eq!(ed.headlines().len(), 1);
        assert_eq!(ed.headlines()[0].text.len(), half + 300);
        let mut ed = dotted(&[&"x".repeat(half), &"y".repeat(300), ".child"]);
        keys(&mut ed, "end c-del");
        assert_eq!(shape(&ed).len(), 2);
        assert_eq!(shape(&ed)[0].len(), half + 300);
        assert_eq!(shape(&ed)[1], ".child");

        // The same when the second headline joins the one above.
        let mut ed = dotted(&[&"x".repeat(300), &"y".repeat(300)]);
        keys(&mut ed, "down home bksp");
        assert_eq!(ed.headlines().len(), 1);
        assert_eq!(ed.headlines()[0].text.len(), 600);

        // A join whose combined text exceeds the limit is refused.
        let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS - 2), "yyy"]);
        keys(&mut ed, "end c-del");
        assert_eq!(ed.headlines().len(), 2);
        let mut ed = dotted(&["a", &"y".repeat(MAX_HEADLINE_CHARS)]);
        ed.lines[0].text = b"xx".to_vec();
        keys(&mut ed, "down home bksp");
        assert_eq!(ed.headlines().len(), 2);

        // Both-noted headlines still do not join.
        let mut ed = dotted(&["a", "b"]);
        ed.lines[0].note = Some(b"one".to_vec());
        ed.lines[1].note = Some(b"two".to_vec());
        keys(&mut ed, "end c-del");
        assert_eq!(ed.headlines().len(), 2);

        // A WikiWord headline may be made up to the limit, no more.
        let mut ed = Editor::new();
        assert_eq!(
            ed.make_headline(&"x".repeat(MAX_HEADLINE_CHARS)),
            Outcome::Done
        );
        assert_eq!(
            ed.headlines().last().unwrap().text.len(),
            MAX_HEADLINE_CHARS
        );
        assert_eq!(
            ed.make_headline(&"x".repeat(MAX_HEADLINE_CHARS + 1)),
            Outcome::Full
        );
    }

    #[test]
    fn joins_check_the_post_trim_length_at_the_limit() {
        for backward in [false, true] {
            let join = |ed: &mut Editor| {
                if backward {
                    keys(ed, "down home bksp");
                } else {
                    keys(ed, "end c-del");
                }
            };

            // Exactly at the limit succeeds; one more refuses.
            let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS - 1), "y"]);
            join(&mut ed);
            assert_eq!(ed.headlines().len(), 1, "{backward}");
            assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);

            let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS - 1), "yy"]);
            join(&mut ed);
            assert_eq!(ed.headlines().len(), 2, "{backward}");
            assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS - 1);

            // Trailing spaces are trimmed before the limit is checked.
            let mut ed = dotted(&[&"x".repeat(MAX_HEADLINE_CHARS - 1), "y "]);
            join(&mut ed);
            assert_eq!(ed.headlines().len(), 1, "{backward}");
            assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);

            // The same when the second headline is all spaces.
            let full = "x".repeat(MAX_HEADLINE_CHARS);
            let mut ed = dotted(&[&full, "   "]);
            join(&mut ed);
            assert_eq!(ed.headlines().len(), 1, "{backward}");
            assert_eq!(ed.headlines()[0].text, full.as_bytes());

            // Trimming still leaves one character too many: refused.
            let mut ed = dotted(&[&full, "y "]);
            join(&mut ed);
            assert_eq!(ed.headlines().len(), 2, "{backward}");
        }

        // A cursor beyond a short headline's end fills the gap before the
        // second headline, and trailing spaces in that one still trim.
        let mut ed = dotted(&["x", "y "]);
        ed.set_pos(MAX_HEADLINE_CHARS - 1);
        keys(&mut ed, "c-del");
        assert_eq!(ed.headlines().len(), 1);
        assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);
        assert!(ed.headlines()[0].text.ends_with(b"y"));

        let mut ed = dotted(&["x", "y"]);
        ed.set_pos(MAX_HEADLINE_CHARS);
        keys(&mut ed, "c-del");
        assert_eq!(ed.headlines().len(), 2);
    }

    #[test]
    fn argument_replacement_stops_at_the_headline_limit() {
        let head = format!("{}abcde", "x".repeat(MAX_HEADLINE_CHARS - 5));
        let select_bcd = |ed: &mut Editor| {
            ed.set_pos(MAX_HEADLINE_CHARS - 4);
            keys(ed, "f10 right right right");
        };

        // Insert replaces the selection at the limit and keeps the tail.
        let mut ed = dotted(&[&head]);
        ed.import_clipboard("XYZ").unwrap();
        select_bcd(&mut ed);
        assert_eq!(keys(&mut ed, "ins"), [Outcome::PastedText]);
        assert_eq!(ed.text().len(), MAX_HEADLINE_CHARS);
        assert!(ed.text().ends_with(b"aXYZe"));
        assert_eq!(ed.argument_form(), Form::NoArg);

        // One character more is refused, leaving the headline and selection.
        let mut ed = dotted(&[&head]);
        ed.import_clipboard("WXYZ").unwrap();
        select_bcd(&mut ed);
        assert_eq!(keys(&mut ed, "ins"), [Outcome::Full]);
        assert_eq!(ed.text(), head.as_bytes());
        assert_eq!(ed.argument_form(), Form::BoxArg);
        assert_eq!(ed.text_clipboard, [b"WXYZ".to_vec()]);

        // Reviewed insertion takes the same boundary.
        let mut ed = dotted(&[&head]);
        ed.import_clipboard("abc?q=1").unwrap();
        select_bcd(&mut ed);
        assert_eq!(ed.insert_reviewed(&[3..7]), Outcome::PastedText);
        assert_eq!(ed.text().len(), MAX_HEADLINE_CHARS);
        assert!(ed.text().ends_with(b"aabce"));

        let mut ed = dotted(&[&head]);
        ed.import_clipboard("abcd?q=1").unwrap();
        select_bcd(&mut ed);
        assert_eq!(ed.insert_reviewed(&[4..8]), Outcome::Full);
        assert_eq!(ed.text(), head.as_bytes());

        // Cut deletes a selection at the limit, copies only the selection,
        // and keeps the tail.
        let mut ed = dotted(&[&head]);
        select_bcd(&mut ed);
        assert_eq!(keys(&mut ed, "kp-").last(), Some(&Outcome::CutText));
        assert_eq!(ed.text().len(), MAX_HEADLINE_CHARS - 3);
        assert_eq!(
            ed.text(),
            format!("{}ae", "x".repeat(MAX_HEADLINE_CHARS - 5)).as_bytes()
        );
        assert_eq!(ed.text_clipboard, [b"bcd".to_vec()]);
    }

    #[test]
    fn prompt_fields_keep_the_skplus_limit() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:a c-q a");
        keys(&mut ed, &format!("text:{}", "q".repeat(300)));
        assert!(
            matches!(ed.prompt(), Some(Prompt::Replace { text, with: None }) if text.text.len() == 254)
        );
        keys(&mut ed, "esc c-k w");
        assert_eq!(ed.paste_columns(), Some(0..254));
        assert_eq!(ed.paste(&"b".repeat(300)), Err(NotPasted::FieldFull(254)));
        keys(&mut ed, &format!("text:{}", "b".repeat(300)));
        assert!(matches!(ed.prompt(), Some(Prompt::Write { name, .. }) if name.text.len() == 254));
    }

    /// Sideways the window is back at the outline's left edge as soon as the
    /// cursor's column shows there. SKPlus's stays away: after `home` here it
    /// shows "p one" for "top one" (about_skplus/otled_differences.md).
    #[test]
    fn the_window_comes_back() {
        let mut ed = editor("wide-end-home");
        keys(&mut ed, "down down end");
        assert_eq!(ed.window()[0].text, "");
        keys(&mut ed, "home");
        assert_eq!(ed.window()[0].text, "   top one");
        assert_eq!((ed.cursor_row(), ed.cursor_col()), (2, TEXT_COL + 4));
        // Going left a column at a time, it stays until the cursor's column shows
        // in a window that has not moved: the last column but one.
        keys(&mut ed, "end");
        while ed.window()[0].text.is_empty() {
            keys(&mut ed, "left");
        }
        assert_eq!(ed.window()[0].text, "   top one");
        assert_eq!(ed.cursor_col(), SKPLUS_COLS - 2);
        // And one column to the right moves it by one again.
        keys(&mut ed, "right");
        assert_eq!(ed.window()[0].text, "  top one");
        assert_eq!(ed.cursor_col(), SKPLUS_COLS - 2);
    }

    #[test]
    fn typed_characters_become_code_page_437() {
        assert_eq!(cp437_byte('a'), Some(b'a'));
        assert_eq!(cp437_byte('~'), Some(b'~'));
        assert_eq!(cp437_byte('é'), Some(0x82));
        assert_eq!(cp437_byte('█'), Some(0xdb));
        assert_eq!(cp437_byte('►'), Some(0x10));
        // What a paste brings in place of the plain marks.
        assert_eq!(cp437_byte('’'), Some(b'\''));
        assert_eq!(cp437_byte('“'), Some(b'"'));
        assert_eq!(cp437_byte('—'), Some(b'-'));
        // Not in the code page: refused, and the headline is as it was.
        assert_eq!(cp437_byte('€'), None);
        assert_eq!(cp437_byte('\t'), None);
        let mut ed = editor("type-insert");
        assert_eq!(
            keys(&mut ed, "text:é€"),
            [Outcome::Done, Outcome::NoSuchChar('€')]
        );
        assert!(ed.headlines()[0].text.starts_with(&[0x82, b'a', b'l']));
        assert!(ed.window()[0].text.starts_with("  ▌éalpha"));
        // Every character the screen can show can be typed, and comes back the same.
        for b in 0x10..=0xffu8 {
            assert_eq!(cp437_byte(screen_char(b)), Some(b), "{b:02x}");
        }
    }

    #[test]
    fn keypad_characters_can_be_typed() {
        let mut ed = editor("type-insert");
        keys(&mut ed, "kp7 kp/ kp.");
        assert!(ed.headlines()[0].text.starts_with(b"7/.alpha"));
    }

    #[test]
    fn retired_insert_keys_leave_the_outline_alone() {
        let mut ed = editor("tab-mid");
        keys(&mut ed, "down right right right");
        let before = (ed.to_otl().unwrap(), ed.cursor_place());
        for command in ["c-i", "c-q u", "c-q c-u"] {
            assert!(
                matches!(keys(&mut ed, command).last(), Some(Outcome::Unknown(_))),
                "{command}"
            );
            assert_eq!((ed.to_otl().unwrap(), ed.cursor_place()), before);
            assert!(!ed.changed());
            assert!(ed.prefix().is_none());
        }
    }

    #[test]
    fn lasttext_is_editable_and_independent_of_directional_find() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:one space text:one home f10 text:one f3");
        assert_eq!(ed.pos(), 4);
        keys(
            &mut ed,
            "a-d home del right text:xy left bksp end text:z esc a-d",
        );
        assert_eq!(ed.argument_field().unwrap().text, b"nyez");
        keys(&mut ed, "esc f4");
        assert_eq!(ed.pos(), 0);
        keys(&mut ed, "f10 right right a-d");
        assert_eq!(ed.argument_field().unwrap().text, b"on");
        keys(&mut ed, "esc kp-center a-d");
        assert_eq!(ed.argument_count(), 2);
        assert_eq!(ed.argument_field().unwrap().text, b"on");
        assert_eq!(keys(&mut ed, "f10"), [Outcome::BadArgument]);
        keys(&mut ed, "esc home f10 f10 right right a-d");
        assert_eq!(ed.argument_count(), 2);
        assert_eq!(ed.argument_field().unwrap().text, b"on");
        keys(&mut ed, "esc f10 f10 f10");
        assert_eq!(keys(&mut ed, "f3"), [Outcome::BadArgument]);
        ed.paste("ignored").unwrap();
        assert_eq!(keys(&mut ed, "f2"), [Outcome::Save]);
        keys(&mut ed, "f10");
        let long = "x".repeat(300);
        type_text(&mut ed, &long);
        assert_eq!(keys(&mut ed, "f2"), [Outcome::OpenTarget(Some(long))]);
    }

    #[test]
    fn ctrl_arrows_move_and_select_words_in_headlines_and_notes() {
        let mut ed = dotted(&["Parent", ".one two three"]);
        keys(&mut ed, "down home");
        for in_note in [false, true] {
            if in_note {
                keys(&mut ed, "f9 text:one space text:two space text:three home");
            }
            keys(&mut ed, "c-right");
            assert_eq!(ed.cursor_place().at, 4);
            keys(&mut ed, "c-left");
            assert_eq!(ed.cursor_place().at, 0);
            keys(&mut ed, "f10 c-right c-right c-left");
            assert_eq!(keys(&mut ed, "c-c"), [Outcome::Export("one ".into())]);
            keys(&mut ed, "end f10 c-left");
            assert_eq!(keys(&mut ed, "c-c"), [Outcome::Export("three".into())]);
            assert_eq!(ed.current().unwrap().level, 1);
        }
    }

    #[test]
    fn arg_motion_uses_the_original_anchor_in_both_directions() {
        fn line(ed: &Editor) -> &[u8] {
            ed.note().map_or_else(|| ed.text(), |note| &note.lines()[0])
        }
        for view in ["", "f9"] {
            let mut ed = Editor::new();
            keys(&mut ed, view);
            ed.paste("one two three").unwrap();
            keys(&mut ed, "home c-f f10 end");
            let selection = |ed: &Editor| {
                let r = ed.argument_selection().unwrap();
                r.start.at..r.end.at
            };
            assert_eq!(selection(&ed), 4..13);
            keys(&mut ed, "c-a");
            assert_eq!(selection(&ed), 4..8);
            keys(&mut ed, "home");
            assert_eq!(selection(&ed), 0..4);
            keys(&mut ed, "c-f");
            assert_eq!(ed.argument_form(), Form::NullArg);
            assert_eq!(keys(&mut ed, "del"), [Outcome::NeedSelection]);
            keys(&mut ed, "right end left");
            assert_eq!(selection(&ed), 4..12);
            assert_eq!(keys(&mut ed, "c-c"), [Outcome::Export("two thre".into())]);
            keys(&mut ed, "end f10 home del");
            assert_eq!(ed.argument_form(), Form::NoArg);
            assert!(line(&ed).is_empty());
            keys(&mut ed, "a-bksp");
            assert_eq!(line(&ed), b"one two three");
        }
    }

    #[test]
    fn arg_end_delete_keeps_the_branch_and_the_clipboard() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:Parent f9 n esc a-enter text:kid c-pgup right right",
        );
        ed.set_changed(false);
        ed.import_clipboard("keep").unwrap();
        keys(&mut ed, "kp-center end");
        assert_eq!(keys(&mut ed, "down"), [Outcome::BadArgument]);
        assert_eq!(keys(&mut ed, "del"), [Outcome::Done]);
        assert_eq!(shape(&ed), ["Pa[n]", ".kid"]);
        assert_eq!(ed.cursor_place(), Place::text(0, 2));
        assert_eq!(ed.text_clipboard, [b"keep"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["Parent[n]", ".kid"]);
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp");
        assert_eq!(shape(&ed), ["Pa[n]", ".kid"]);
    }

    #[test]
    fn arg_end_delete_in_a_note_trims_exposed_spaces_and_keeps_the_cursor_column() {
        let mut ed = Editor::new();
        keys(&mut ed, "f9");
        ed.paste("one two\nnext").unwrap();
        keys(&mut ed, "c-pgup c-f f10 end del");
        assert_eq!(note_of(&ed).unwrap(), "one\r\nnext");
        assert_eq!(ed.note().unwrap().line_and_col(), (1, 5));
        assert!(!ed.argument_active());
        // With no suffix, Delete must not join the next line.
        assert_eq!(keys(&mut ed, "f10 end del")[2], Outcome::NeedSelection);
        assert_eq!(note_of(&ed).unwrap(), "one\r\nnext");
        keys(&mut ed, "esc a-bksp");
        assert_eq!(note_of(&ed).unwrap(), "one two\r\nnext");
        keys(&mut ed, "as-bksp esc");
        let saved = Editor::from_otl(&ed.to_otl().unwrap()).unwrap();
        assert_eq!(note_of(&saved).unwrap(), "one\r\nnext");
    }

    #[test]
    fn cutting_the_last_word_of_a_note_copies_only_the_selection() {
        let mut ed = Editor::new();
        keys(&mut ed, "f9 text:one space space text:two f10 c-a");
        assert_eq!(keys(&mut ed, "kp-"), [Outcome::CutText]);
        assert_eq!(note_of(&ed).unwrap(), "one");
        assert_eq!(ed.text_clipboard, [b"two"]);
        // The cursor stayed at the cut, so Insert restores the gap too.
        keys(&mut ed, "ins");
        assert_eq!(note_of(&ed).unwrap(), "one  two");
    }

    #[test]
    fn arg_moves_across_note_lines_and_deletes_the_stream_as_one_edit() {
        let mut ed = Editor::new();
        keys(&mut ed, "f9");
        ed.paste("abc\ndef\nghi").unwrap();
        keys(&mut ed, "c-pgup right f10 down end");
        assert_eq!(ed.note_selection(), [(0, 1..4), (1, 0..3)]);
        keys(&mut ed, "c-pgdn");
        assert_eq!(ed.note_selection(), [(0, 1..4), (1, 0..4), (2, 0..3)]);
        keys(&mut ed, "up home right del");
        assert_eq!(note_of(&ed).unwrap(), "aef\r\nghi");
        assert_eq!(ed.note().unwrap().place(), (0, 1));
        assert_eq!(ed.argument_form(), Form::NoArg);
        keys(&mut ed, "a-bksp");
        assert_eq!(note_of(&ed).unwrap(), "abc\r\ndef\r\nghi");
        keys(&mut ed, "c-pgdn f10 c-pgup del");
        assert!(ed.note().unwrap().bytes().is_none());
        keys(&mut ed, "a-bksp");
        assert_eq!(note_of(&ed).unwrap(), "abc\r\ndef\r\nghi");
    }

    #[test]
    fn vertical_arg_motion_keeps_the_column_across_short_note_lines() {
        for (motion, back) in [("down", "up"), ("pgdn", "pgup"), ("c-end", "c-home")] {
            let mut ed = Editor::new();
            ed.set_size(4, 40);
            keys(&mut ed, "f9");
            ed.paste("abc\n\nx\n\ndef").unwrap();
            keys(&mut ed, "c-pgup right right f10");
            keys(&mut ed, motion);
            assert_eq!(ed.argument_form(), Form::StreamArg);
            assert_eq!(ed.note().unwrap().line_and_col().1, 3);
            keys(&mut ed, back);
            assert_eq!(ed.argument_form(), Form::NullArg, "{motion} {back}");
            assert_eq!(keys(&mut ed, "del"), [Outcome::NeedSelection]);
            assert_eq!(note_of(&ed).unwrap(), "abc\r\n\r\nx\r\n\r\ndef");
        }
    }

    #[test]
    fn reviewed_insert_without_clipboard_text_leaves_the_note_alone() {
        let mut ed = Editor::new();
        keys(&mut ed, "f9 text:abc f10 home");
        let query = 1..3;
        assert_eq!(ed.insert_reviewed(&[query]), Outcome::EmptyClipboard);
        assert_eq!(ed.argument_form(), Form::BoxArg);
        assert_eq!(note_of(&ed).unwrap(), "abc");
    }

    #[test]
    fn the_extra_character_saved_by_skplus_can_be_reached_deleted_and_restored() {
        let data = legacy_to_new(include_bytes!(
            "../testdata/cases/type-limit-insert/out.OTL"
        ))
        .unwrap();
        let mut ed = Editor::from_otl(&data).unwrap();
        let len = ed.text().len();
        assert_eq!(len, 255);
        keys(&mut ed, "end left right");
        assert_eq!(ed.pos(), len);
        keys(&mut ed, "bksp a-bksp");
        assert_eq!((ed.text().len(), ed.pos()), (len, len));
        // This headline is now within the new limit and can still grow.
        assert_eq!(keys(&mut ed, "text:x"), [Outcome::Done]);
        assert_eq!((ed.text().len(), ed.pos()), (len + 1, len + 1));
        keys(&mut ed, "bksp");
        assert_eq!(ed.text().len(), len);
        keys(&mut ed, "f10 left del");
        assert_eq!(ed.text().len(), len - 1);
    }

    #[test]
    fn arg_end_reaches_the_end_of_an_imported_note_line() {
        let mut ed = Editor::new();
        let long = vec![b'x'; 300];
        ed.lines[0].note = Some(long.clone());
        keys(&mut ed, "f9 f10 end esc f10 left del");
        assert_eq!(ed.note().unwrap().place(), (0, long.len() - 1));
        assert_eq!(ed.note().unwrap().lines()[0], long[1..]);
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.note().unwrap().lines()[0], long);
    }

    #[test]
    fn deleting_across_a_note_boundary_can_shorten_an_imported_long_line() {
        for (long_first, delete) in [(true, "del"), (false, "kp-")] {
            let long = "x".repeat(260);
            let input = if long_first {
                format!("{long}\r\ny")
            } else {
                format!("y\r\n{long}")
            };
            let mut lines = dotted(&["Title"]).lines;
            lines[0].note = Some(input.as_bytes().to_vec());
            let mut ed = Editor::with(lines);
            if long_first {
                keys(&mut ed, "f9 end left f10 c-pgdn");
            } else {
                keys(&mut ed, "f9 f10 down right");
            }
            let expected = if long_first {
                Outcome::Done
            } else {
                Outcome::CutText
            };
            assert_eq!(keys(&mut ed, delete), [expected]);
            assert_eq!(ed.note().unwrap().lines(), &[vec![b'x'; 259]]);
            if !long_first {
                assert_eq!(ed.text_clipboard, [b"y".to_vec(), b"x".to_vec()]);
            }
            keys(&mut ed, "a-bksp");
            assert_eq!(ed.note().unwrap().bytes().unwrap(), input.as_bytes());
        }
    }

    #[test]
    fn selection_delete_joins_long_note_lines_and_refuses_read_only() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:abc");
        let long = vec![b'x'; 300];
        ed.lines[0].note = Some([long.clone(), b"\r\ny".to_vec()].concat());
        keys(&mut ed, "f9 end f10 right");
        let before = ed.to_otl().unwrap();
        assert_eq!(keys(&mut ed, "del"), [Outcome::Done]);
        let mut joined = long;
        joined.push(b'y');
        assert_eq!(ed.note().unwrap().lines(), &[joined]);
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.to_otl().unwrap(), before);
        let mut viewer = Editor::open(Some(&before), true).unwrap();
        for view in ["", "f9"] {
            keys(&mut viewer, view);
            keys(&mut viewer, "home f10 end");
            assert_eq!(keys(&mut viewer, "del"), [Outcome::ReadOnly]);
            assert_eq!(viewer.argument_form(), Form::BoxArg);
            keys(&mut viewer, "esc");
            assert!(!viewer.changed());
        }
    }

    #[test]
    fn cutting_and_exchanging_text_is_atomic() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:abc home f10 right right");
        assert_eq!(keys(&mut ed, "kp-"), [Outcome::CutText]);
        assert_eq!(ed.text(), b"c");
        keys(&mut ed, "a-bksp f10 text:xy left ins");
        assert_eq!(ed.text(), b"abc");
        assert_eq!(ed.argument_field().unwrap().text, b"xaby");
        keys(
            &mut ed,
            "esc f9 text:abc enter text:def c-pgup right f10 right right right right",
        );
        assert_eq!(keys(&mut ed, "as-x"), [Outcome::CutText]);
        assert_eq!(note_of(&ed).unwrap(), "aef");
        keys(&mut ed, "ins");
        assert_eq!(note_of(&ed).unwrap(), "abc\r\ndef");
        keys(&mut ed, "a-bksp a-bksp");
        assert_eq!(note_of(&ed).unwrap(), "abc\r\ndef");
        keys(&mut ed, "c-pgup f10");
        assert_eq!(keys(&mut ed, "ins"), [Outcome::MultilineField]);
        ed.paste("hi\nthere").unwrap();
        assert_eq!(ed.argument_field().unwrap().text, b"hi");
        keys(&mut ed, "esc");
        assert_eq!(keys(&mut ed, "c-c"), [Outcome::Export("bc\nd".into())]);
        ed.import_clipboard("hi\nthere").unwrap();
        keys(&mut ed, "ins");
        assert_eq!(note_of(&ed).unwrap(), "hi\r\nthereabc\r\ndef");
        let mut view = Editor::open(Some(&ed.to_otl().unwrap()), true).unwrap();
        keys(&mut view, "f10 right");
        assert_eq!(
            keys(&mut view, "kp- as-x"),
            [Outcome::ReadOnly, Outcome::ReadOnly]
        );
        assert_eq!(keys(&mut view, "c-c"), [Outcome::Export("a".into())]);
        assert!(!view.changed());
    }

    #[test]
    fn keypad_cut_and_copy_need_a_selection_after_empty_arg() {
        for view in ["", "f9"] {
            let mut ed = Editor::new();
            keys(&mut ed, view);
            keys(&mut ed, "text:abc home f10");
            for key in ["kp+", "kp-", "as-c", "as-x"] {
                assert_eq!(keys(&mut ed, key), [Outcome::NeedSelection], "{key}");
                assert_eq!(ed.argument_form(), Form::NullArg);
            }
            keys(&mut ed, "x kp- kp+");
            assert_eq!(ed.argument_field().unwrap().text, b"x-+");
            keys(&mut ed, "esc f10 right");
            assert_eq!(keys(&mut ed, "c-x"), [Outcome::BadArgument]);
            assert_eq!(keys(&mut ed, "as-x"), [Outcome::CutText]);
            assert_eq!(keys(&mut ed, "c-c"), [Outcome::Export("a".into())]);
        }
    }

    #[test]
    fn arg_copies_only_the_selected_text_and_insert_undoes_in_one_step() {
        let mut ed = Editor::new();
        ed.paste("alpha one").unwrap();
        ed.set_changed(false);
        keys(&mut ed, "home kp-center right right right right right");
        assert_eq!(ed.window()[0].selected, Some(TEXT_COL..TEXT_COL + 5));
        assert_eq!(keys(&mut ed, "kp+"), [Outcome::CopiedText]);
        assert!(!ed.changed());
        assert_eq!(keys(&mut ed, "end ins")[1], Outcome::PastedText);
        assert_eq!(ed.text(), b"alpha onealpha");
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.text(), b"alpha one");
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp");
        assert_eq!(ed.text(), b"alpha onealpha");
    }

    #[test]
    fn arg_selects_across_note_lines_and_insert_can_replace_the_selection() {
        let mut ed = Editor::new();
        keys(&mut ed, "f9");
        ed.paste("abc\ndef\nghi").unwrap();
        ed.note.as_mut().unwrap().go_to(0, 1);
        keys(&mut ed, "f10 right right right right");
        assert_eq!(ed.note_selection(), [(0, 1..4), (1, 0..1)]);
        assert_eq!(keys(&mut ed, "f3"), [Outcome::MultilineSearch]);
        assert_eq!(keys(&mut ed, "as-c"), [Outcome::CopiedText]);
        ed.note.as_mut().unwrap().go_to(2, 2);
        assert_eq!(keys(&mut ed, "f10 left ins")[2], Outcome::PastedText);
        assert_eq!(
            ed.note().unwrap().lines(),
            [
                b"abc".to_vec(),
                b"def".to_vec(),
                b"gbc".to_vec(),
                b"di".to_vec()
            ]
        );
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.note().unwrap().lines(), [b"abc", b"def", b"ghi"]);
        assert_eq!(keys(&mut ed, "esc ins")[1], Outcome::MultilineInHeadline);
        assert!(ed.text().is_empty());
    }

    #[test]
    fn directional_find_reverses_headlines_and_notes_and_accepts_literal_text() {
        let mut ed = Editor::new();
        ed.paste("at a?").unwrap();
        keys(&mut ed, "f9");
        ed.paste("ab first\nA? second").unwrap();
        keys(&mut ed, "esc end enter");
        ed.paste("last a?").unwrap();
        keys(&mut ed, "end f10 text:a? f4");
        assert_eq!(ed.cursor_place(), Place::text(1, 5));
        keys(&mut ed, "f4");
        assert_eq!(
            ed.cursor_place(),
            Place {
                head: 0,
                note: Some(1),
                at: 0
            }
        );
        keys(&mut ed, "f4");
        assert_eq!(ed.cursor_place(), Place::text(0, 3));
        keys(&mut ed, "f3");
        assert_eq!(
            ed.cursor_place(),
            Place {
                head: 0,
                note: Some(1),
                at: 0
            }
        );
        keys(&mut ed, "esc f3");
        assert_eq!(ed.cursor_place(), Place::text(1, 5));
        assert_eq!(keys(&mut ed, "f3"), [forward_find("a?", false)]);
        keys(&mut ed, "f4");
        assert_eq!(ed.note().unwrap().place(), (1, 0));
    }

    #[test]
    fn directional_find_uses_word_and_selection_and_cannot_replace() {
        let mut ed = Editor::new();
        ed.paste("one one two two").unwrap();
        keys(&mut ed, "home right right f10 f3");
        assert_eq!(ed.pos(), 4);
        keys(&mut ed, "end f10 left left left f4");
        assert_eq!(ed.pos(), 8);
        assert!(!ed.argument_active());
        keys(&mut ed, "home c-q a text:one enter text:X enter esc f3");
        assert_eq!(ed.pos(), 8);
        assert_eq!(ed.text(), b"one one two two");
        assert!(ed.notice().is_none());
        assert_eq!(ed.search.replace_text, b"one");
    }

    #[test]
    fn search_respects_word_boundaries_dates_and_the_end_of_a_note() {
        let mut ed = Editor::new();
        ed.paste("cat scat").unwrap();
        ed.search.options.whole_words = true;
        keys(&mut ed, "c-q a text:cat enter text:dog enter a");
        assert_eq!(ed.text(), b"dog scat");
        let mut ed = Editor::new();
        ed.set_clock(monday_noon());
        keys(
            &mut ed,
            "text:next home enter c-pgup text:@wed f10 text:next f3",
        );
        assert_eq!(ed.cur, 1);
        assert_eq!(ed.lines[0].text, b"@261209");
        keys(&mut ed, "f9 text:uniq esc f10 text:uniq f3 esc");
        assert_eq!(
            keys(&mut ed, "f3 f3"),
            [forward_find("uniq", false), forward_find("uniq", false)]
        );
        assert!(ed.note.is_none());
    }

    #[test]
    fn ctrl_s_swaps_or_reverses_one_line_as_one_edit() {
        for (input, expected) in [
            ("café", "éfac"),
            ("one_1, two", "two, one_1"),
            ("a-b + cc", "cc + b-a"),
            ("one two three four", "ruof eerht owt eno"),
        ] {
            let mut ed = Editor::new();
            ed.paste(input).unwrap();
            ed.import_clipboard("saved").unwrap();
            let before = ed.text().to_vec();
            keys(&mut ed, "f10");
            keys(&mut ed, &"left ".repeat(before.len()));
            assert_eq!(keys(&mut ed, "c-s"), [Outcome::Done]);
            assert_eq!(ed.text(), line_bytes(expected, 0).unwrap());
            assert!(!ed.argument_active());
            assert_eq!(ed.text_clipboard, [b"saved"]);
            keys(&mut ed, "a-bksp");
            assert_eq!(ed.text(), before);
        }

        let mut ed = Editor::new();
        keys(&mut ed, "text:abcd home right c-s");
        assert_eq!(ed.text(), b"acbd");
        assert_eq!(ed.pos(), 1);
        keys(&mut ed, "a-bksp end left c-s");
        assert_eq!(ed.text(), b"abcd");
        keys(&mut ed, "f9 text:abcd home c-s");
        assert_eq!(ed.note().unwrap().lines()[0], b"bacd");
        assert_eq!(ed.note().unwrap().place(), (0, 0));
        keys(&mut ed, "a-bksp home kp-center right right right c-s");
        assert_eq!(ed.note().unwrap().lines()[0], b"cbad");
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.note().unwrap().lines()[0], b"abcd");
    }

    #[test]
    fn reversing_beyond_the_normal_note_margin_keeps_the_cursor() {
        let mut ed = Editor::new();
        let mut long = vec![b'x'; 300];
        long.extend(b"ab");
        ed.lines[0].note = Some(long.clone());
        keys(&mut ed, "f9 f10 text:ab f3 c-s");
        assert_eq!(ed.note().unwrap().place(), (0, 300));
        assert!(ed.note().unwrap().lines()[0].ends_with(b"ba"));
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.note().unwrap().lines()[0], long);
        keys(&mut ed, "as-bksp");
        assert_eq!(ed.note().unwrap().place(), (0, 300));
    }

    #[test]
    fn url_insert_follows_normal_insert_rules() {
        let mut ed = Editor::new();
        ed.set_clock(monday_noon());
        keys(&mut ed, "text:@wed");
        let url = "https://a.example";
        ed.import_clipboard(url).unwrap();
        assert_eq!(keys(&mut ed, "ins"), [Outcome::PastedText]);
        assert_eq!(ed.text(), b"@wedhttps://a.example");
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.text(), b"@wed");
        assert!(ed.lines[0].note.is_none());

        // An open note that is full refuses the paste and changes nothing.
        let mut ed = Editor::new();
        ed.lines[0].note = Some(vec![b'x'; MAX_NOTE_BYTES]);
        keys(&mut ed, "f9");
        let before = ed.to_otl().unwrap();
        assert_eq!(ed.paste(url), Err(NotPasted::NoteFull));
        assert_eq!(ed.to_otl().unwrap(), before);
    }

    #[test]
    fn ctrl_s_rejects_bad_arguments_and_keeps_edits_out_of_a_viewer() {
        let mut ed = Editor::new();
        ed.set_clock(monday_noon());
        keys(&mut ed, "text:@wed");
        assert_eq!(keys(&mut ed, "kp-center c-s")[1], Outcome::BadArgument);
        assert!(ed.argument_active());
        assert_eq!(ed.text(), b"@wed");
        keys(&mut ed, "esc");
        for prefix in ["f10 x", "f10 x bksp", "f10 f10", "f10 f10 f10"] {
            keys(&mut ed, prefix);
            assert_eq!(keys(&mut ed, "c-s"), [Outcome::BadArgument]);
            keys(&mut ed, "esc");
        }
        keys(&mut ed, "f9 text:ab enter text:cd f10 left left left");
        assert_eq!(keys(&mut ed, "c-s"), [Outcome::MultilineReverse]);
        assert!(ed.argument_active());
        keys(&mut ed, "esc");
        ed.read_only = true;
        for view in ["home", "esc home"] {
            keys(&mut ed, view);
            assert_eq!(keys(&mut ed, "c-s"), [Outcome::ReadOnly]);
            assert_eq!(keys(&mut ed, "f10 right right c-s")[3], Outcome::ReadOnly);
            keys(&mut ed, "esc");
        }
        assert_eq!(ed.text(), b"@261209");
        assert_eq!(ed.lines[0].note.as_deref(), Some(&b"ab\r\ncd"[..]));
    }

    #[test]
    fn selection_captures_a_date_before_leaving_it() {
        for key in ["f3", "esc", "kp+"] {
            let mut ed = Editor::new();
            ed.set_clock(monday_noon());
            keys(
                &mut ed,
                "text:foo@wed home enter c-pgup text:@wed f10 left left left left",
            );
            assert_eq!(ed.text(), b"@wed");
            keys(&mut ed, key);
            assert_eq!(ed.lines[0].text, b"@261209", "{key}");
            if key == "f3" {
                assert_eq!(ed.cur, 1);
            } else if key == "kp+" {
                assert_eq!(ed.text_clipboard, [b"@wed"]);
            }
        }
    }

    #[test]
    fn document_edits_cancel_the_previous_note_continuation() {
        let mut ed = Editor::new();
        ed.paste("Z abc").unwrap();
        keys(&mut ed, "f9 x esc home f10 x f3 esc");
        assert!(ed.search.resume.is_some());
        ed.import_clipboard(&"z".repeat(MAX_HEADLINE_CHARS + 1))
            .unwrap();
        keys(&mut ed, "ins");
        assert!(ed.search.resume.is_some());
        assert!(ed.paste(&"Q".repeat(MAX_HEADLINE_CHARS + 1)).is_err());
        assert!(ed.search.resume.is_some());
        ed.paste("Q").unwrap();
        keys(&mut ed, "f10 text:abc f3");
        assert_eq!(ed.cursor_place(), Place::text(0, 3));
    }

    #[test]
    fn divergent_visits_restore_their_own_undo_position() {
        let mut ed = Editor::new();
        keys(&mut ed, "f9 a b esc");
        ed.set_changed(false);
        keys(&mut ed, "f9 end c esc f9 a-bksp end d esc");
        let note = |ed: &Editor| ed.current().unwrap().note.clone().unwrap();
        assert_eq!(note(&ed), b"abd");
        keys(&mut ed, "a-bksp");
        assert_eq!(note(&ed), b"abc");
        keys(&mut ed, "as-bksp f9");
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::NothingToRedo]);
        keys(&mut ed, "a-bksp");
        assert_eq!(note(&ed), b"ab");
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp");
        assert_eq!(note(&ed), b"abd");
    }

    #[test]
    fn closing_an_edited_note_sets_a_fresh_continuation() {
        let mut ed = Editor::new();
        ed.paste("Z abc").unwrap();
        keys(
            &mut ed,
            "f9 x space text:abc esc home f10 x f3 Q esc f10 text:abc f3",
        );
        assert_eq!(ed.note().unwrap().place(), (0, 3));
    }

    #[test]
    fn empty_parts_cannot_disappear_in_a_join() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "A enter text:gap enter c-k l up up c-k l c-k [ end",
        );
        assert_eq!(ed.lines.len(), 2);
        assert_eq!(keys(&mut ed, "c-k y").last(), Some(&Outcome::AcrossParts));
        for (motion, join) in [("end", "c-del"), ("down home", "bksp")] {
            keys(&mut ed, motion);
            let before = ed.cursor_place();
            assert_eq!(keys(&mut ed, join), [Outcome::AcrossParts]);
            assert_eq!(ed.cursor_place(), before);
            assert_eq!(ed.lines.len(), 2);
        }
        keys(&mut ed, "a-]");
        assert_eq!(ed.lines.len(), 3);
    }

    #[test]
    fn backward_word_deletion_stays_on_the_same_line() {
        let mut ed = Editor::new();
        keys(&mut ed, "A enter text:abc.def c-bksp");
        assert_eq!(ed.text(), b"abc.");
        keys(&mut ed, "home c-bksp");
        assert_eq!(ed.cur, 1);
        keys(&mut ed, "f9 x enter text:abc.def c-bksp");
        assert_eq!(ed.note().unwrap().place(), (1, 4));
        keys(&mut ed, "home c-bksp");
        assert_eq!(ed.note().unwrap().place(), (1, 0));
        keys(&mut ed, "c-del");
        assert_eq!(ed.note().unwrap().bytes().unwrap(), b"x\r\n.");
    }

    #[test]
    fn directional_find_resumes_at_the_exact_cursor_after_closing_a_note() {
        let mut ed = Editor::new();
        ed.paste("x heading").unwrap();
        keys(&mut ed, "f9 text:xx esc end f10 x f3");
        assert_eq!(ed.note().unwrap().place(), (0, 0));
        keys(&mut ed, "esc f3");
        assert_eq!(ed.note().unwrap().place(), (0, 1));
        keys(&mut ed, "f4 esc f4");
        assert!(ed.note().is_none());
        assert_eq!(ed.cursor_place(), Place::text(0, 0));
    }

    #[test]
    fn find_skips_matches_inside_hidden_link_urls() {
        let mut ed = Editor::new();
        ed.lines[0].text = b"two [label] https://a.example/two".to_vec();
        keys(&mut ed, "end f10 text:two f4");
        assert_eq!(ed.cursor_place(), Place::text(0, 0));
        assert_eq!(
            keys(&mut ed, "f4"),
            [Outcome::Find {
                direction: Direction::Backward,
                text: "two".into(),
                regex: false,
                found: false,
            }]
        );
        // Forward too: from before the link to the visible word after it.
        let mut ed = Editor::new();
        ed.lines[0].text = b"[label] https://a.example/two two".to_vec();
        keys(&mut ed, "home f10 text:two f3");
        assert_eq!(
            ed.cursor_place(),
            Place::text(0, ed.lines[0].text.len() - 3)
        );
        // In a note as well.
        let mut ed = Editor::new();
        ed.lines[0].note = Some(b"two [label] https://a.example/two".to_vec());
        keys(&mut ed, "f9 end f10 text:two f4");
        assert_eq!(ed.note().unwrap().place(), (0, 0));
        // Revealed links can be searched in, and left again.
        let mut ed = Editor::new();
        ed.lines[0].text = b"two [label] https://a.example/two".to_vec();
        keys(&mut ed, "a-v end f10 text:two f4");
        assert_eq!(ed.cursor_place(), Place::text(0, 30));
        keys(&mut ed, "f4");
        assert_eq!(ed.cursor_place(), Place::text(0, 0));
    }

    #[test]
    fn doubled_arg_saves_a_regex_for_find_in_both_directions() {
        let mut ed = Editor::new();
        ed.paste("é AC a?").unwrap();
        keys(&mut ed, "f9 text:ad esc end enter");
        ed.paste("last ab").unwrap();
        keys(&mut ed, "end f10 kp-center text:a[b-d] f4");
        assert_eq!(ed.cursor_place(), Place::text(1, 5));
        keys(&mut ed, "f4");
        assert_eq!(ed.note().unwrap().place(), (0, 0));
        keys(&mut ed, "f4");
        assert_eq!(ed.cursor_place(), Place::text(0, 2));
        keys(&mut ed, "f3 esc f3");
        assert_eq!(ed.cursor_place(), Place::text(1, 5));

        // A repeated regex sees changes to the search options.
        ed.search.options.ignore_case = false;
        keys(&mut ed, "f4");
        assert_eq!(ed.note().unwrap().place(), (0, 0));
        assert_eq!(
            keys(&mut ed, "f4"),
            [Outcome::Find {
                direction: Direction::Backward,
                text: "a[b-d]".into(),
                regex: true,
                found: false,
            }]
        );

        // An invalid pattern leaves its Arg available for correction and
        // preserves the last valid search when the user cancels the Arg.
        keys(&mut ed, "f10 f10 text:[");
        assert!(matches!(keys(&mut ed, "f3")[0], Outcome::InvalidRegex(_)));
        assert_eq!(ed.argument_field().unwrap().text, b"[");
        keys(&mut ed, "esc f3");
        assert_eq!(ed.cursor_place(), Place::text(1, 5));

        keys(&mut ed, "f10 text:a? f4");
        assert_eq!(ed.cursor_place(), Place::text(0, 5));
    }

    #[test]
    fn internal_paste_leaves_an_overfull_note_or_a_read_only_outline_alone() {
        let mut ed = Editor::new();
        ed.paste("source").unwrap();
        keys(&mut ed, "home f10 right kp+");
        ed.lines[0].note = Some(vec![b'x'; MAX_NOTE_BYTES]);
        keys(&mut ed, "f9");
        assert_eq!(keys(&mut ed, "ins"), [Outcome::NoteFull]);
        assert_eq!(ed.note().unwrap().lines()[0], [b'x'; MAX_NOTE_BYTES]);
        keys(&mut ed, "esc");
        ed.read_only = true;
        assert_eq!(
            keys(&mut ed, "home f10 right kp+ ins"),
            [
                Outcome::Done,
                Outcome::Done,
                Outcome::Done,
                Outcome::CopiedText,
                Outcome::ReadOnly,
            ]
        );
        assert_eq!(ed.text(), b"source");
    }

    #[test]
    fn imported_long_note_lines_are_searchable_and_can_grow_past_248() {
        let mut ed = Editor::new();
        ed.paste("source").unwrap();
        keys(&mut ed, "home f10 right kp+");
        let first = 300;
        let second = 400;
        let mut note = vec![b'x'; first];
        note.extend_from_slice(b"t t\r\n");
        note.extend(std::iter::repeat_n(b'y', second));
        note.extend_from_slice(b"\r\nshort");
        ed.lines[0].note = Some(note);
        keys(&mut ed, "f9 f10 t f3");
        assert_eq!(ed.note().unwrap().place(), (0, first));
        keys(&mut ed, "f3");
        assert_eq!(ed.note().unwrap().place(), (0, first + 2));
        keys(&mut ed, "f4");
        assert_eq!(ed.note().unwrap().place(), (0, first));
        ed.note.as_mut().unwrap().go_to(1, 0);
        assert_eq!(keys(&mut ed, "ins"), [Outcome::PastedText]);
        assert_eq!(ed.note().unwrap().lines()[1].len(), second + 1);
        assert_eq!(&ed.note().unwrap().lines()[1][..1], b"s");
        ed.note.as_mut().unwrap().go_to(2, 20);
        assert_eq!(ed.note().unwrap().line_and_col(), (3, 21));
    }

    #[test]
    fn assignments_only_capture_keys_in_the_requested_context() {
        let mut ed = Editor::new();
        ed.rebind(View::Outline, Command::Exit, &[Form::NoArg], "c-p e")
            .unwrap();
        ed.rebind(View::Outline, Command::Copy, &[Form::BoxArg], "x")
            .unwrap();
        keys(&mut ed, "f10 x");
        assert_eq!(ed.argument_field().unwrap().text, b"x");
        keys(&mut ed, "esc a f10 left x");
        assert_eq!(ed.text_clipboard, [b"a"]);
        keys(&mut ed, "f9 c-p x");
        assert_eq!(ed.note().unwrap().bytes().as_deref(), Some(&b"x"[..]));
        keys(&mut ed, "esc");
        assert_eq!(keys(&mut ed, "c-p e"), [Outcome::Prefix, Outcome::Leave]);
    }

    #[test]
    fn extra_escape_preserves_the_current_typing_run() {
        let mut ed = Editor::new();
        keys(&mut ed, "a esc b a-bksp");
        assert_eq!(ed.text(), b"");
    }

    #[test]
    fn aliases_can_be_reassigned_by_view_and_argument_form() {
        let mut ed = Editor::new();
        ed.rebind(
            View::Outline,
            Command::Reverse,
            &[Form::BoxArg],
            "F6, c-p r",
        )
        .unwrap();
        ed.rebind(View::Outline, Command::Exit, &[Form::NoArg], "F6")
            .unwrap();
        keys(&mut ed, "text:abc home f10 right right");
        assert_eq!(keys(&mut ed, "c-s"), [Outcome::BadArgument]);
        assert_eq!(keys(&mut ed, "f6"), [Outcome::Done]);
        assert_eq!(ed.text(), b"bac");
        keys(&mut ed, "home f10 right right c-p c-r");
        assert_eq!(ed.text(), b"abc");
        keys(&mut ed, "home c-s");
        assert_eq!(ed.text(), b"bac");
        assert_eq!(keys(&mut ed, "f6"), [Outcome::Leave]);
        keys(&mut ed, "f9 text:abc home f10 right right c-s");
        assert_eq!(ed.note().unwrap().bytes().as_deref(), Some(&b"bac"[..]));
        assert_eq!(keys(&mut ed, "c-4"), [Outcome::Leave]);
        ed.switch_to(Editor::new());
        assert_eq!(keys(&mut ed, "f6"), [Outcome::Leave]);
        assert!(matches!(keys(&mut ed, "c-4")[0], Outcome::Unknown(_)));
        assert_eq!(keys(&mut Editor::new(), "c-4"), [Outcome::Leave]);
    }

    #[test]
    fn remapped_commands_keep_date_and_note_undo_rules() {
        let mut ed = Editor::new();
        ed.set_clock(monday_noon());
        ed.rebind(
            View::Outline,
            Command::Arg,
            &Command::Arg.forms(View::Outline),
            "c-p a",
        )
        .unwrap();
        ed.rebind(
            View::Outline,
            Command::Copy,
            &Command::Copy.forms(View::Outline),
            "F6",
        )
        .unwrap();
        ed.rebind(View::Outline, Command::Save, &[Form::NullArg3], "F6")
            .unwrap();
        keys(&mut ed, "text:@wed c-p a left left left left F6");
        assert_eq!(ed.text_clipboard, [b"@wed"]);
        assert_eq!(ed.text(), b"@261209");
        keys(&mut ed, "a-bksp c-p a c-p a c-p a");
        assert_eq!(keys(&mut ed, "F2"), [Outcome::BadArgument]);
        assert_eq!(keys(&mut ed, "F6"), [Outcome::Save]);
        assert_eq!(ed.text(), b"@261209");
        assert!(!ed.argument_active());
        ed.rebind(View::Note, Command::Undo, &[Form::NoArg], "F6")
            .unwrap();
        keys(&mut ed, "f9");
        ed.set_changed(false);
        keys(&mut ed, "text:abc F6");
        assert!(!ed.changed());
        assert!(ed.note().unwrap().bytes().is_none());
    }

    #[test]
    fn a_remapped_command_cannot_bypass_an_argument_or_question() {
        let mut ed = Editor::new();
        ed.rebind(View::Outline, Command::Exit, &[Form::NoArg], "F6")
            .unwrap();
        keys(&mut ed, "f10 text:abc");
        assert_eq!(keys(&mut ed, "F6"), [Outcome::BadArgument]);
        assert_eq!(ed.argument_field().unwrap().text, b"abc");
        keys(&mut ed, "esc c-q a F6");
        assert!(ed.prompt().is_some());
        keys(&mut ed, "esc");
        assert_eq!(keys(&mut ed, "F6"), [Outcome::Leave]);
    }

    /// The list that `f1` shows has every key that is a command and no other,
    /// in the outline and in a note.
    #[test]
    fn the_list_of_keys_is_what_the_keys_do() {
        use std::collections::BTreeSet;
        let case =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/cases/view-close-all/in.OTL");
        let bytes = legacy_to_new(&fs::read(case).unwrap()).unwrap();
        // Every key there is: each key and character with each set of modifiers.
        let mut bases = vec![
            Base::Enter,
            Base::Tab,
            Base::Backspace,
            Base::Esc,
            Base::Insert,
            Base::KeypadCenter,
            Base::Delete,
            Base::Home,
            Base::End,
            Base::PageUp,
            Base::PageDown,
            Base::Up,
            Base::Down,
            Base::Left,
            Base::Right,
        ];
        bases.extend((1..=12).map(Base::F));
        bases.extend((' '..='~').map(Base::Char));
        bases.extend("+-*/.=,0123456789".chars().map(Base::Keypad));
        let mut all = BTreeSet::new();
        for &base in &bases {
            for mods in 0..8 {
                let key = Key::new(base, mods & 1 != 0, mods & 2 != 0, mods & 4 != 0);
                all.insert(key.to_string());
            }
        }
        let seconds: Vec<String> = ('a'..='z')
            .chain("0123456789-=[]".chars())
            .map(String::from)
            .collect();
        let size = |ed: &Editor| -> usize {
            let of = |h: &Headline| h.text.len() + h.note.as_ref().map_or(0, Vec::len);
            ed.headlines().iter().map(of).sum()
        };

        for in_note in [false, true] {
            // The cursor inside a headline's text, or inside a line of a note.
            let fresh = || {
                let mut ed = Editor::from_otl(&bytes).unwrap();
                keys(&mut ed, "down right");
                if in_note {
                    keys(&mut ed, "f9 text:one enter text:two left");
                }
                ed
            };
            let listed: BTreeSet<String> = fresh()
                .key_list()
                .iter()
                .flat_map(|group| &group.commands)
                .flat_map(|(keys, _)| keys.trim_start_matches("Arg x3 ").split(", "))
                .map(String::from)
                .collect();

            let mut commands = BTreeSet::new();
            for name in &all {
                let key = Key::parse(name).unwrap();
                let mut ed = fresh();
                let before = size(&ed);
                let plain = !key.ctrl && !key.alt && !key.shift;
                let character = plain && matches!(key.base, Base::Char(_) | Base::Keypad(_));
                match ed.key(key) {
                    Outcome::Unknown(_) => {}
                    Outcome::Prefix => {
                        for second in &seconds {
                            let mut ed = fresh();
                            ed.key(key);
                            if !matches!(ed.key(Key::parse(second).unwrap()), Outcome::Unknown(_)) {
                                commands.insert(format!("{name} {second}"));
                            }
                        }
                    }
                    // A character that was typed is no command.
                    _ if character && size(&ed) == before + 1 => {}
                    _ => {
                        commands.insert(name.clone());
                    }
                }
            }
            // Not in the list: in a note, the key that opened it, which does
            // nothing there.
            if in_note {
                commands.remove("F9");
            }
            for (key, expected) in [
                ("kp+", Outcome::CopiedText),
                ("as-c", Outcome::CopiedText),
                ("kp-", Outcome::CutText),
                ("as-x", Outcome::CutText),
            ] {
                let mut ed = fresh();
                keys(&mut ed, "f10 right");
                assert_eq!(keys(&mut ed, key), [expected], "{key}");
                commands.insert(key.to_string());
            }
            let place = if in_note {
                "in a note"
            } else {
                "in the outline"
            };
            let missing: Vec<_> = commands.difference(&listed).collect();
            let wrong: Vec<_> = listed.difference(&commands).collect();
            assert!(
                missing.is_empty(),
                "{place}, commands not in the list: {missing:?}"
            );
            assert!(
                wrong.is_empty(),
                "{place}, listed but no command: {wrong:?}"
            );
        }
    }

    /// The keys otled adds for a keyboard without a keypad do what the keypad's do.
    #[test]
    fn the_keys_without_a_keypad() {
        let case =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/cases/view-close-all/in.OTL");
        let bytes = legacy_to_new(&fs::read(case).unwrap()).unwrap();
        for (keypad, other) in [
            ("kp-", "a--"),
            ("c-kp-", "ca--"),
            ("c-kp- kp+", "ca-- a-="),
            ("c-kp- c-kp+", "ca-- ca-="),
        ] {
            let run = |keys: &str| {
                let mut ed = Editor::from_otl(&bytes).unwrap();
                for key in keys.split_whitespace() {
                    assert_eq!(ed.key(Key::parse(key).unwrap()), Outcome::Done, "{key}");
                }
                ed.to_otl().unwrap()
            };
            assert_eq!(run(keypad), run(other), "{keypad} and {other}");
            assert_ne!(run(keypad), bytes, "{keypad} changes the outline");
        }
    }

    const FILE_AND_CURSOR: &[&str] = &["file", "line and level", "rows", "bar", "cursor"];

    // SKPlus appended a dated headline. otled leaves the outline and cursor alone.
    const NO_DATE_HEADLINE: &[&str] = &[
        "key",
        "file",
        "line and level",
        "rows",
        "bar",
        "changed",
        "cursor",
    ];

    /// Recordings that otled must NOT replay the same, each for a difference listed
    /// in about_skplus/otled_differences.md, with what the replay is to differ in:
    /// that and nothing else (named as `replay` names it, in its order). They are
    /// kept as the record of what SKPlus does; `at_the_limit` and
    /// `the_window_comes_back` say what otled does instead.
    const DIFFERENT_ON_PURPOSE: &[(&str, &[&str])] = &[
        // Inserting a sibling skips the open branch, including its visible children.
        ("enter-at-end", FILE_AND_CURSOR),
        ("enter-at-end-type", FILE_AND_CURSOR),
        ("enter-keypad", FILE_AND_CURSOR),
        ("enter-past-end", FILE_AND_CURSOR),
        ("enter-twice", FILE_AND_CURSOR),
        ("enter-wordstar", FILE_AND_CURSOR),
        // Deleting at the end no longer makes a blank root or resets
        // a previous position on a surviving headline.
        ("delete-headline-last", FILE_AND_CURSOR),
        ("delete-headline-last-top", FILE_AND_CURSOR),
        ("delete-headline-closed-last-yes", FILE_AND_CURSOR),
        ("previous-delete-last", FILE_AND_CURSOR),
        ("previous-delete-last-back", FILE_AND_CURSOR),
        // The new child is a sibling of all existing children.
        ("deeper-at-end", &["file", "rows"]),
        ("deeper-closed", &["file", "rows"]),
        ("deeper-mid", &["file", "rows"]),
        // Retired outline insert commands. Each unassigned key is reported
        // once. The note's Tab command still accepts Ctrl+I.
        ("date-at-end", NO_DATE_HEADLINE),
        ("date-at-end-deep", NO_DATE_HEADLINE),
        ("date-at-end-hidden", NO_DATE_HEADLINE),
        ("date-at-end-empty", &["key"]),
        ("date-at-end-previous", &["key", "file", "rows", "changed"]),
        (
            "tab-at-start",
            &["key", "file", "rows", "changed", "cursor"],
        ),
        ("tab-mid", &["key", "file", "rows", "changed", "cursor"]),
        (
            "tab-twice",
            &["key", "key", "file", "rows", "changed", "cursor"],
        ),
        ("tab-at-end", &["key", "changed", "cursor"]),
        ("previous-kept-tab", &["key", "file", "rows", "changed"]),
        // Arg End Delete moves back from a virtual column to the actual end.
        ("col-past-end-delete-rest", &["cursor"]),
        // Dedicated movement and deletion keys leave the note's previous
        // position alone, unlike the retired SKPlus letter shortcuts.
        (
            "note-position-set-delete",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-delete-before",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-delete-rest",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-down",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-join",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-left",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-line-end",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-line-start",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-note-end",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-note-start",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-page-down",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-page-up",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-right",
            &["line and col", "rows", "cursor"],
        ),
        ("note-position-set-up", &["line and col", "rows", "cursor"]),
        (
            "note-position-set-window-end",
            &["line and col", "rows", "cursor"],
        ),
        (
            "note-position-set-window-start",
            &["line and col", "rows", "cursor"],
        ),
        // Alt with the keypad's Enter does nothing in SKPlus. Here the keypad's
        // Enter is Enter with any modifier: Insert Headline Deeper Level.
        (
            "enter-keypad-alt",
            &["file", "line and level", "rows", "bar", "cursor"],
        ),
        // SKPlus caps headlines at 254 characters and takes a 255th whose
        // loader then drops; otled grows them to the file field's limit.
        ("type-limit-insert", &["file", "rows", "cursor"]),
        ("type-limit-full-insert", &["file", "rows", "cursor"]),
        ("type-limit-append", &["file", "rows"]),
        ("char-right-260-type", &["file", "rows", "changed"]),
        ("char-right-300-left-type", &["file"]),
        ("col-farthest-up", &["cursor"]),
        ("col-farthest-up-left", &["cursor"]),
        ("col-farthest-up-left-type", &["file", "rows", "cursor"]),
        (
            "col-farthest-up-type",
            &["file", "rows", "changed", "cursor"],
        ),
        // SKPlus caps its Search Replace at 255 characters and cuts off what
        // is beyond it; otled refuses growth past the file field's limit.
        ("replace-too-long", &["file"]),
        // SKPlus uses ? as a wildcard. Search Replace here takes it literally.
        (
            "replace-wildcard",
            &["box", "file", "rows", "changed", "cursor"],
        ),
        // SKPlus's question of Search Replace takes no A and no Q: it stands.
        // Here A replaces at this place and at all after it, and Q ends the
        // command (`the_replace_question_takes_a_and_q_and_tells_its_place`).
        (
            "replace-ask-a",
            &["box", "file", "line and level", "rows", "bar", "changed"],
        ),
        ("replace-ask-q", &["box", "file"]),
        // SKPlus puts its time and date into a headline that has no room for
        // them, and cuts the headline off behind its 255th character. Here the
        // headline is within the new limit and the date goes in.
        ("date-no-room", &["file"]),
        // SKPlus's Search Replace starts at once on `enter` in its first field
        // when it has a replacement from last time; here it asks for both.
        ("replace-remembered", &["file", "rows", "cursor"]),
        // Closed branches are always searched. The extra match can also
        // change where a recorded answer or a replacement limit stops.
        ("replace-all", &["file"]),
        (
            "replace-all-ask",
            &["box", "line and level", "rows", "bar", "cursor"],
        ),
        (
            "replace-all-ask-no",
            &["box", "line and level", "rows", "bar", "cursor"],
        ),
        ("replace-all-from-middle", &["file"]),
        // SKPlus also draws what it replaced only once its box is gone.
        ("replace-all-local", &["file", "rows"]),
        ("replace-all-local-box-gone", &["file"]),
        (
            "replace-local",
            &["file", "line and level", "rows", "bar", "cursor"],
        ),
        (
            "replace-local-exact",
            &["file", "line and level", "rows", "bar", "cursor"],
        ),
        ("replace-local-previous", &["file", "rows"]),
        ("replace-whole", &["file"]),
        // Marking alone no longer restricts a search.
        ("replace-marked", &["file", "rows"]),
        // SKPlus's question takes only Y or N; here esc is a No, as at otled's own.
        (
            "delete-headline-closed-other-key",
            &["file", "rows", "cursor"],
        ),
        // SKPlus shows its dot for a changed outline after commands that changed
        // nothing; otled does not. del at the end of the text or beyond it:
        ("delete-char-at-end", &["changed"]),
        ("col-past-end-delete", &["changed"]),
        ("no-join-on-del", &["changed"]),
        ("no-join-on-del-wordstar", &["changed"]),
        // bksp beyond the end, which only moves the cursor:
        ("col-past-end-delete-before", &["changed"]),
        // a space at the end, which is not kept:
        ("trail-type", &["changed"]),
        ("trail-type-home-end", &["changed"]),
        ("trail-type-leave-and-back", &["changed"]),
        // Block Mark Start that marks what is marked already, a transfer that
        // leaves the block where it is, and a copy that finds nothing to copy,
        // the marked headlines being hidden:
        ("block-start-after-save", &["changed"]),
        ("block-transfer-after-save", &["changed"]),
        ("block-copy-hidden-mark", &["changed"]),
        // SKPlus refuses joins over 253 characters; otled joins up to the
        // file field's limit.
        ("join-before-254", &["file", "rows"]),
        ("join-before-255", &["file", "rows"]),
        ("join-before-256", &["file", "rows"]),
        ("join-before-too-long", &["file", "rows"]),
        ("join-next-254", &["file", "rows", "changed"]),
        ("join-next-255", &["file", "rows", "changed"]),
        ("join-next-256", &["file", "rows", "changed"]),
        ("join-next-too-long", &["file", "rows", "changed"]),
        // and a No at "Delete hidden headlines (Y/N)?".
        ("delete-headline-closed-no", &["changed"]),
        // and a text that Search Replace puts in the place of the same text.
        ("replace-by-the-same", &["changed"]),
        // The same in a note. Spaces typed at a line's end, which are not kept:
        ("note-close-spaces", &["changed"]),
        ("note-space-at-end", &["changed"]),
        ("note-wrap-free-cursor-space", &["changed"]),
        // `bksp` at the note's start and beyond a line's end, `del` at the
        // note's end:
        ("note-bksp-note-start", &["changed"]),
        ("note-bksp-past-end", &["changed"]),
        ("note-del-note-end", &["changed"]),
        // Imported 249-byte lines remain fully reachable, including End.
        ("note-line-249", &["line and col", "rows"]),
        // A space at the end of a line that is longer than the margin: SKPlus
        // wraps the line, and brings the cursor back to the end of the text, so
        // that the next word joins the last. In otled the space wraps nothing.
        ("note-wrap-long-word-space", &["line and col", "rows"]),
        (
            "note-wrap-long-word-space-text",
            &["file", "line and col", "rows", "cursor"],
        ),
        (
            "note-wrap-word-66-space-text",
            &["file", "line and col", "rows", "cursor"],
        ),
        (
            "note-wrap-short-then-long-word",
            &["file", "line and col", "rows", "cursor"],
        ),
        (
            "note-wrap-wide-end-space",
            &["file", "line and col", "rows", "changed", "cursor"],
        ),
        (
            "note-wrap-wide-end-space-text",
            &["file", "line and col", "rows", "cursor"],
        ),
        // SKPlus cuts a note of more than 8192 bytes to that when it opens the
        // note's window; otled shows and keeps all of it.
        (
            "note-over-8192-bytes",
            &["file", "line and col", "rows", "cursor"],
        ),
        // SKPlus's window, once it has moved sideways, stays a column or more
        // away from the outline's left edge; otled's comes back.
        ("wide-end-home", &["rows", "cursor"]),
        ("wide-end-up-home", &["rows", "cursor"]),
        ("wide-end-file-start", &["rows", "cursor"]),
        // Without a previous position, c-q p stops SKPlus: it takes no more keys,
        // f2 included, so these cases have the file as it was given. Here the
        // key does nothing.
        ("previous-after-load-no-bit", &["file"]),
        ("previous-gone-delete", &["file"]),
        ("previous-gone-delete-hidden", &["file"]),
        ("previous-gone-join", &["file"]),
        ("block-transfer-previous-gone", &["file"]),
        ("block-delete-previous-gone", &["file"]),
        (
            "previous-none-stops-skplus",
            &["file", "line and level", "rows", "bar", "cursor"],
        ),
        // SKPlus writes the marks of a block only while the block shows; otled
        // writes them either way.
        ("block-hide", &["file"]),
        ("block-hide-after-save", &["file"]),
        ("block-go-start-not-shown", &["file"]),
        ("block-copy-not-shown", &["file"]),
        ("block-transfer-not-shown", &["file"]),
        ("block-delete-not-shown", &["file"]),
        // In a marked headline's family, SKPlus leaves out the marked headlines
        // that come after an unmarked one with marked ones under it. A copy
        // lacks them, and a transfer loses them. otled takes them along.
        ("block-copy-leaves-out", &["file", "rows", "block"]),
        ("block-transfer-loses", &["file", "rows", "block"]),
    ];

    /// SKPlus's eight-row Search Options menu for the recordings. Sound
    /// alike, Open Headlines and Marked Headlines have no effect here.
    /// The third row toggles Ask Before Replace and Number of Times is
    /// on the last, where digits are typed, three at most, and `enter` takes
    /// a number that is not 0 and goes to the first row. `down` on the last
    /// row goes to the first, and `up` on the first to the last.
    #[derive(Default)]
    struct SkplusMenu {
        row: usize,
        typed: String,
    }

    impl SkplusMenu {
        fn key(&mut self, options: &mut search::Options, key: Key) {
            const ROWS: usize = 8;
            const TIMES: usize = 7;
            match key.base {
                Base::Down => (self.row, self.typed) = ((self.row + 1) % ROWS, String::new()),
                Base::Up => (self.row, self.typed) = ((self.row + ROWS - 1) % ROWS, String::new()),
                Base::Char(c @ '0'..='9') if self.row == TIMES && self.typed.len() < 3 => {
                    self.typed.push(c);
                }
                Base::Backspace if self.row == TIMES => {
                    self.typed.pop();
                }
                Base::Enter if self.row == TIMES => {
                    if let Some(times) = self.typed.parse().ok().filter(|&times| times > 0) {
                        options.times = Some(times);
                    }
                    (self.row, self.typed) = (0, String::new());
                }
                Base::Enter => {
                    let on = match self.row {
                        0 => &mut options.ignore_case,
                        1 => &mut options.global,
                        2 => &mut options.ask,
                        3 => &mut options.whole_words,
                        _ => return,
                    };
                    *on = !*on;
                }
                _ => {}
            }
        }
    }

    /// The headlines as a test reads them: a dot for each level, the text, `+`
    /// on a closed one, and the note in brackets with `/` between its lines.
    pub(super) fn shape(ed: &Editor) -> Vec<String> {
        let line = |h: &Headline| {
            let text = String::from_utf8_lossy(&h.text);
            let closed = if h.open { "" } else { "+" };
            let note = h.note.as_ref().map_or(String::new(), |note| {
                format!("[{}]", String::from_utf8_lossy(note).replace("\r\n", "/"))
            });
            format!("{}{text}{closed}{note}", ".".repeat(h.level))
        };
        ed.headlines().iter().map(line).collect()
    }

    /// The same of the headlines that are in sight while one is hoisted.
    pub(super) fn in_sight(ed: &Editor) -> Vec<String> {
        let line = |h: &Headline| {
            let closed = if h.open { "" } else { "+" };
            let text = String::from_utf8_lossy(&h.text);
            format!("{}{text}{closed}", ".".repeat(h.level))
        };
        ed.lines.iter().map(line).collect()
    }

    /// An outline for the tests of a hoist, with the cursor on its last
    /// headline.
    fn to_hoist() -> Editor {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:A a-enter text:a1 enter text:a2 enter s-tab text:B",
        );
        keys(&mut ed, "a-enter text:b1 enter text:b2 a-enter text:deep");
        keys(&mut ed, "enter s-tab s-tab text:C");
        assert_eq!(
            shape(&ed),
            ["A", ".a1", ".a2", "B", ".b1", ".b2", "..deep", "C"]
        );
        ed
    }

    #[test]
    fn enter_keeps_the_note_and_branch_together() {
        for (position, expected, cursor) in [
            ("home", vec!["", "Parent[n]", ".kid", "..leaf", "Next"], 1),
            (
                "home right right",
                vec!["Pa", "rent[n]", ".kid", "..leaf", "Next"],
                1,
            ),
            ("end", vec!["Parent[n]", ".kid", "..leaf", "", "Next"], 3),
            (
                "end right",
                vec!["Parent[n]", ".kid", "..leaf", "", "Next"],
                3,
            ),
        ] {
            let mut ed = Editor::new();
            keys(
                &mut ed,
                "text:Parent f9 n esc enter text:Next up a-enter text:kid a-enter text:leaf c-pgup",
            );
            ed.set_size(3, 30);
            keys(&mut ed, position);
            let before = shape(&ed);
            keys(&mut ed, "enter");
            assert_eq!(shape(&ed), expected, "{position}");
            assert_eq!(ed.cursor_place(), Place::text(cursor, 0));
            assert_eq!(sound(&ed), Ok(()));
            assert_eq!(
                shape(&Editor::from_otl(&ed.to_otl().unwrap()).unwrap()),
                expected
            );
            keys(&mut ed, "a-bksp");
            assert_eq!(shape(&ed), before);
            keys(&mut ed, "as-bksp");
            assert_eq!(shape(&ed), expected);
        }
    }

    #[test]
    fn a_sibling_follows_the_branch_and_a_first_child_preserves_the_others() {
        for (close, row) in [("", 5), ("c-kp-", 2)] {
            let mut ed = to_hoist();
            keys(&mut ed, "c-pgup down down down f9 n esc a-[");
            keys(&mut ed, close);
            keys(&mut ed, "end enter text:S");
            assert_eq!(ed.line_and_level(), Some((row, 1)));
            assert_eq!(shape(&ed)[4..9], [".b1", ".b2", "..deep", "S", "C"]);
            assert_eq!(sound(&ed), Ok(()));
            keys(&mut ed, "a-bksp a-bksp home");
            keys(&mut ed, close);
            keys(&mut ed, "a-enter");
            assert_eq!(ed.cursor_place(), Place::text(1, 0));
            assert_eq!(shape(&ed)[3..], ["B[n]", ".", ".b1", ".b2", "..deep", "C"]);
            keys(&mut ed, "a-bksp");
            assert_eq!(shape(&ed)[4..], [".b1", ".b2", "..deep", "C"]);
            assert_eq!(sound(&ed), Ok(()));
        }
    }

    #[test]
    fn deleting_a_split_tail_requires_consent_and_preserves_the_visible_children() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:Parent f9 n esc a-enter text:kid a-enter text:leaf c-pgup home right right enter",
        );
        let split = shape(&ed);
        ed.set_changed(false);
        for cancel in ["n", "esc"] {
            keys(&mut ed, "c-y enter c-y a-y x");
            assert_eq!(
                ed.notice(),
                Some(Notice::DeleteHeadline {
                    note: true,
                    hidden: false
                })
            );
            keys(&mut ed, cancel);
            assert_eq!(ed.notice(), None);
            assert_eq!(shape(&ed), split);
            assert!(!ed.changed());
        }
        keys(&mut ed, "c-y y");
        assert_eq!(shape(&ed), ["Pa", "kid", ".leaf"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), split);
        assert!(!ed.changed());
        // The restored note still has its own undo history.
        keys(&mut ed, "f9 a-bksp");
        assert!(ed.note().unwrap().bytes().is_none());
    }

    #[test]
    fn deleting_a_trailing_blank_removes_it_from_the_file_and_move_destinations() {
        let mut ed = dotted(&["A", "B", ".child", ""]);
        keys(&mut ed, "c-pgdn c-y");
        assert_eq!(place(&ed), (2, None, 0));
        assert_eq!(
            shape(&Editor::from_otl(&ed.to_otl().unwrap()).unwrap()),
            ["A", "B", ".child"]
        );
        assert_eq!(
            keys(&mut ed, "a-m"),
            [Outcome::ChooseRoot {
                roots: vec![(0, "A".into()), (1, "B".into())],
                follow: false,
            }]
        );
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["A", "B", ".child", ""]);
        assert_eq!(ed.cur, 3);
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp");
        assert_eq!(shape(&ed), ["A", "B", ".child"]);
        assert_eq!(ed.cur, 2);
        keys(&mut ed, "c-y c-y c-y");
        assert_eq!(shape(&ed), [""]);
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn deleting_the_last_branch_lands_on_the_previous_visible_headline() {
        let mut ed = dotted(&["A", "B", ".hidden", "C", ".child"]);
        keys(&mut ed, "down kp- down kp- c-pgup c-pgdn c-z c-z");
        assert_eq!((ed.top, ed.cur), (3, 3));
        keys(&mut ed, "c-y n");
        assert_eq!(shape(&ed), ["A", "B+", ".hidden", "C+", ".child"]);
        keys(&mut ed, "c-y y");
        assert_eq!(shape(&ed), ["A", "B+", ".hidden"]);
        assert_eq!(place(&ed), (1, None, 0));
        assert_eq!(sound(&ed), Ok(()));
        keys(&mut ed, "c-q p");
        assert_eq!(ed.cur, 0);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["A", "B+", ".hidden", "C+", ".child"]);
    }

    #[test]
    fn deleting_the_last_hoisted_part_leaves_the_gaps_alone() {
        let mut ed = parts_hoisted();
        keys(&mut ed, "kp- c-y y");
        assert_eq!(in_sight(&ed), ["a1"]);
        assert_eq!(shape(&ed), ["A", ".a1", ".a2", "B", ".b1", "C"]);
        assert_eq!(sound(&ed), Ok(()));
        keys(&mut ed, "a-bksp");
        assert_eq!(in_sight(&ed), ["a1", "b2+", ".deep"]);
        assert_eq!(sound(&ed), Ok(()));
    }

    #[test]
    fn deleting_a_noted_leaf_waits_for_consent_even_if_it_is_the_last_headline() {
        let mut ed = Editor::new();
        ed.set_clock(monday_noon());
        keys(&mut ed, "f9 n esc text:@wed");
        ed.set_changed(false);
        keys(&mut ed, "c-y esc");
        assert_eq!(shape(&ed), ["@wed[n]"]);
        assert!(!ed.changed());
        keys(&mut ed, "c-y");
        assert!(ed.notice().unwrap().is_question());
        assert_eq!(shape(&ed), ["@wed[n]"]);
        keys(&mut ed, "y");
        assert_eq!(shape(&ed), [""]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["@wed[n]"]);
    }

    /// The cursor keeps its column on the screen from headline to headline,
    /// but is never beyond the farthest place of the one it comes to: from
    /// the farthest place of a deeper headline it comes left, whatever key
    /// takes it up (the recordings `col-farthest-up` and those beside it
    /// have `up`). A character typed there is refused.
    #[test]
    fn the_cursor_is_never_beyond_a_headline_s_farthest_place() {
        for (up, to) in [("up", 1), ("pgup", 0)] {
            let mut ed = Editor::new();
            keys(&mut ed, "text:A a-enter text:b a-enter text:c");
            ed.lines[2].text = vec![b'c'; MAX_HEADLINE_CHARS];
            keys(&mut ed, "end");
            assert_eq!((ed.cur, ed.pos()), (2, MAX_HEADLINE_CHARS));
            let was = ed.col;
            keys(&mut ed, up);
            assert_eq!((ed.cur, ed.pos()), (to, MAX_HEADLINE_CHARS), "{up}");
            assert!(ed.col < was, "{up}");
            assert_eq!(keys(&mut ed, "text:Z"), [Outcome::Full], "{up}");
            sound(&ed).unwrap();
        }
        // Down again, the cursor is at the same place of the deeper headline:
        // not left of where it was on the way up.
        let mut ed = Editor::new();
        keys(&mut ed, "text:A a-enter text:b");
        ed.lines[1].text = vec![b'b'; MAX_HEADLINE_CHARS];
        keys(&mut ed, "end up down");
        assert_eq!(
            ed.pos(),
            MAX_HEADLINE_CHARS - (ed.text_col(1) - ed.text_col(0))
        );
    }

    /// A search that is repeated from inside a note's window (`f3`) and
    /// finds its place in a headline's text takes the outline's window
    /// sideways to it, as the same key does in the outline.
    #[test]
    fn a_search_repeated_from_a_note_takes_the_window_sideways() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:one space text:two space text:three space text:four",
        );
        keys(
            &mut ed,
            "space text:five space text:six enter text:zed enter text:zed",
        );
        ed.set_size(5, 14);
        // The first "zed" found, which is what `f3` then repeats.
        keys(&mut ed, "c-pgup f10 text:zed f3");
        assert_eq!((ed.cur, ed.left), (1, 0));
        // A note on the long headline, opened from the end of its text,
        // where the window is far to the right.
        keys(&mut ed, "up end f9 text:n");
        assert!(ed.note.is_some() && ed.left > 0, "left {}", ed.left);
        keys(&mut ed, "f3");
        assert!(ed.note.is_none());
        assert_eq!((ed.cur, ed.pos(), ed.left), (1, 0, 0));
        sound(&ed).unwrap();
    }

    /// The same outline with `a1` marked and `b2` with `deep` under it, and
    /// the block hoisted: two parts, with the cursor on `b2`.
    fn parts_hoisted() -> Editor {
        let mut ed = to_hoist();
        keys(&mut ed, "up up up up up up c-k l down down down down c-k l");
        assert_eq!(keys(&mut ed, "c-k ["), [Outcome::Prefix, Outcome::Done]);
        assert_eq!(
            (in_sight(&ed), ed.cur),
            (vec!["a1".to_string(), "b2".into(), ".deep".into()], 1)
        );
        ed
    }

    /// `c-k [` hoists the marked block, which SKPlus does not have: each of
    /// its headlines that is under no other one of it is in sight with all
    /// that is under it, on the top level, and nothing else. The outline is
    /// what it was, and so is the file. `a-]` leaves. The cursor stays on its
    /// headline, or goes to the first in sight if that one is in no part.
    #[test]
    fn c_k_bracket_hoists_the_block() {
        // Not without a block, and not one that is all there is.
        let mut ed = to_hoist();
        assert_eq!(keys(&mut ed, "c-k ["), [Outcome::Prefix, Outcome::NoBlock]);
        let mut ed = Editor::new();
        keys(&mut ed, "text:A enter text:B c-k l up c-k l");
        assert_eq!(
            keys(&mut ed, "c-k ["),
            [Outcome::Prefix, Outcome::BlockIsAll]
        );
        assert!(ed.hoists.is_empty());

        let whole = shape(&to_hoist());
        let mut ed = parts_hoisted();
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(shape(&ed), whole);
        // The file has the whole outline, and the cursor's headline.
        let file = Editor::from_otl(&ed.to_otl().unwrap()).unwrap();
        assert_eq!((shape(&file), file.previous), (whole.clone(), Some(5)));
        assert_eq!(keys(&mut ed, "a-]"), [Outcome::Done]);
        assert_eq!((in_sight(&ed), ed.cur, ed.hoists.len()), (whole, 5, 0));

        // What is under a marked headline is in sight with it, marked or
        // not: `f7` and `f8` on B mark B alone. One headline is a hoist as
        // `a-[` makes it.
        let mut ed = to_hoist();
        keys(&mut ed, "up up up up f7 f8 c-k [");
        assert_eq!(in_sight(&ed), ["B", ".b1", ".b2", "..deep"]);
        assert!(matches!(ed.hoisted(), Some(Hoisted::Headline(h)) if h.text == b"B"));

        // The cursor's headline is in no part: C, the outline's last.
        let mut ed = to_hoist();
        keys(&mut ed, "up up up up up up c-k l down down down down c-k l");
        keys(&mut ed, "down down c-k [");
        assert_eq!((in_sight(&ed)[0].as_str(), ed.cur), ("a1", 0));
        // A search looks in the parts alone: "C" is in none of them.
        assert_eq!(
            keys(&mut ed, "f10 text:b f3").last(),
            Some(&forward_find("b", true))
        );
        assert_eq!(ed.cur, 1);
        assert_eq!(
            keys(&mut ed, "f10 text:C f3").last(),
            Some(&forward_find("C", false))
        );
        assert_eq!(ed.cur, 1);

        // The window is where it was when `a-]` leaves.
        let mut ed = to_hoist();
        ed.set_size(4, 40);
        keys(&mut ed, "up up up up up up c-k l down down down down c-k l");
        let window = (ed.top, ed.cur);
        keys(&mut ed, "c-k [");
        assert_eq!((ed.top, ed.cur), (0, 1));
        keys(&mut ed, "a-]");
        assert_eq!((ed.top, ed.cur), window);
    }

    /// What is changed in a hoisted part is changed in the outline, at that
    /// part's place: a text, a headline made, deleted, promoted or moved.
    #[test]
    fn a_change_in_a_part_is_the_outline_s() {
        let mut ed = parts_hoisted();
        keys(&mut ed, "end text:X");
        assert_eq!(
            shape(&ed),
            ["A", ".a1", ".a2", "B", ".b1", ".b2X", "..deep", "C"]
        );

        // A headline made behind a part's last is that part's.
        let mut ed = parts_hoisted();
        keys(&mut ed, "up end enter text:n");
        assert_eq!(in_sight(&ed), ["a1", "n", "b2", ".deep"]);
        assert_eq!(
            shape(&ed),
            ["A", ".a1", ".n", ".a2", "B", ".b1", ".b2", "..deep", "C"]
        );
        // And one made before a part's first, from that part, is its first.
        let mut ed = parts_hoisted();
        keys(&mut ed, "home enter text:n");
        assert_eq!(in_sight(&ed), ["a1", "", "nb2", ".deep"]);
        assert_eq!(
            shape(&ed),
            ["A", ".a1", ".a2", "B", ".b1", ".", ".nb2", "..deep", "C"]
        );

        // A part's first headline deleted: what was under it is the part.
        let mut ed = parts_hoisted();
        keys(&mut ed, "c-y");
        assert_eq!(in_sight(&ed), ["a1", "deep"]);
        assert_eq!(shape(&ed), ["A", ".a1", ".a2", "B", ".b1", ".deep", "C"]);
        // A part's only headline deleted: the part has none. Taken back, the
        // headline is that part's again, and put back it is gone again.
        let mut ed = parts_hoisted();
        keys(&mut ed, "up c-y");
        assert_eq!(in_sight(&ed), ["b2", ".deep"]);
        assert_eq!(shape(&ed), ["A", ".a2", "B", ".b1", ".b2", "..deep", "C"]);
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(1)));
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!(in_sight(&ed), ["a1", "b2", ".deep"]);
        assert_eq!(ed.hoisted(), Some(Hoisted::Parts(2)));
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::Done]);
        assert_eq!(
            (in_sight(&ed), ed.hoists.len()),
            (vec!["b2".to_string(), ".deep".into()], 1)
        );

        // Promoted, a headline is beside its part's first, and moves above it.
        let mut ed = parts_hoisted();
        keys(&mut ed, "down s-tab");
        assert_eq!(in_sight(&ed), ["a1", "b2", "deep"]);
        keys(&mut ed, "c-up");
        assert_eq!(in_sight(&ed), ["a1", "deep", "b2"]);
        assert_eq!(
            shape(&ed),
            ["A", ".a1", ".a2", "B", ".b1", ".deep", ".b2", "C"]
        );

        // A block of one part is copied into another: `a1` alone the block,
        // and copied to after `deep`.
        let mut ed = parts_hoisted();
        keys(&mut ed, "c-k h up c-k l down down c-k c");
        assert_eq!(in_sight(&ed), ["a1", "b2", ".deep", ".a1"]);
        assert_eq!(
            shape(&ed),
            ["A", ".a1", ".a2", "B", ".b1", ".b2", "..deep", "..a1", "C"]
        );

        // A sibling inserted after the closed last part follows its descendants.
        let mut ed = parts_hoisted();
        keys(&mut ed, "kp- end enter");
        assert_eq!(ed.date("20261207_1200 Mon "), Outcome::Done);
        assert_eq!(
            shape(&ed),
            [
                "A",
                ".a1",
                ".a2",
                "B",
                ".b1",
                ".b2+",
                "..deep",
                ".20261207_1200 Mon",
                "C"
            ]
        );
    }

    #[test]
    fn a_longer_branch_cannot_move_down_across_a_hoist_boundary() {
        let mut ed = dotted(&["A", ".kid", "gap", "B"]);
        keys(&mut ed, "c-k l down down down c-k l c-k [ c-pgup");
        assert_eq!(keys(&mut ed, "c-down"), [Outcome::AcrossParts]);
    }

    /// A command that would reach from one hoisted part into another is taken
    /// back, and so is one that takes a part's first headline off the top
    /// level: nothing has changed, the cursor is where it was, and the undo
    /// has nothing of it.
    #[test]
    fn what_would_cross_from_part_to_part_is_taken_back() {
        let whole = shape(&to_hoist());
        for (moves, command, why) in [
            // `b2` with what is under it above `a1`, and `a1` below them.
            ("", "c-up", Outcome::AcrossParts),
            ("up", "c-down", Outcome::AcrossParts),
            // `b2` under `a1`.
            ("", "tab", Outcome::PartsFirst),
            // `b2` joined to `a1`, from either of the two.
            ("home", "bksp", Outcome::AcrossParts),
            ("up end", "c-del", Outcome::AcrossParts),
            // `a1` alone the block, and transferred to after `deep`.
            ("c-k h up c-k l down down", "c-k v", Outcome::AcrossParts),
            // The block deleted: all the parts at once.
            ("", "c-k y", Outcome::AcrossParts),
        ] {
            let mut ed = parts_hoisted();
            keys(&mut ed, moves);
            let changes = ed.history.count();
            let before = (in_sight(&ed), ed.cur, ed.col, ed.top, ed.changed);
            assert_eq!(keys(&mut ed, command).last(), Some(&why), "{command}");
            let after = (in_sight(&ed), ed.cur, ed.col, ed.top, ed.changed);
            assert_eq!(after, before, "{command}");
            assert_eq!(shape(&ed), whole, "{command}");
            assert_eq!(ed.history.count(), changes, "{command}");
        }
        // A headline that was promoted beside its part's first goes above
        // it, and no further.
        let mut ed = parts_hoisted();
        assert_eq!(
            keys(&mut ed, "down s-tab c-up c-up"),
            [
                Outcome::Done,
                Outcome::Done,
                Outcome::Done,
                Outcome::AcrossParts
            ]
        );
        assert_eq!(in_sight(&ed), ["a1", "deep", "b2"]);
    }

    /// Two headlines alike, one at the end of a part and one at the start of
    /// the next: the one the cursor is on is the one that goes.
    #[test]
    fn of_two_headlines_alike_the_cursor_s_goes() {
        for (motion, expected) in [("down c-k l", ["gap", "A"]), ("c-k l", ["A", "gap"])] {
            let mut ed = Editor::new();
            keys(&mut ed, "A enter text:gap enter A c-k l up up c-k l c-k [");
            keys(&mut ed, motion);
            keys(&mut ed, "c-k y a-]");
            assert_eq!(shape(&ed), expected);
        }
        let alike = || {
            let mut ed = Editor::new();
            keys(&mut ed, "text:P a-enter text:x enter s-tab text:Q");
            keys(&mut ed, "a-enter text:x enter s-tab text:R");
            assert_eq!(shape(&ed), ["P", ".x", "Q", ".x", "R"]);
            keys(&mut ed, "c-k l up c-k l up up c-k l c-k [");
            assert_eq!(
                (in_sight(&ed), ed.cur),
                (vec!["x".to_string(), "x".into(), "R".into()], 0)
            );
            ed
        };
        let mut ed = alike();
        keys(&mut ed, "c-y");
        assert_eq!(shape(&ed), ["P", "Q", ".x", "R"]);
        let mut ed = alike();
        keys(&mut ed, "down c-y");
        assert_eq!(shape(&ed), ["P", ".x", "Q", "R"]);
    }

    /// A headline of a part is hoisted further by `a-[`, and what is made
    /// there is in its part when `a-]` leaves. A change from before the block
    /// was hoisted is taken back in the whole outline. A WikiWord's way to a
    /// headline outside the parts leaves them, and `a-left` comes back into
    /// them.
    #[test]
    fn a_hoist_in_a_part_and_the_ways_out_of_the_parts() {
        let mut ed = parts_hoisted();
        keys(&mut ed, "down a-[ end enter text:n");
        assert_eq!(
            (in_sight(&ed), ed.hoists.len()),
            (vec!["deep".to_string(), "n".into()], 2)
        );
        keys(&mut ed, "a-]");
        assert_eq!(in_sight(&ed), ["a1", "b2", ".deep", ".n"]);
        assert_eq!(
            shape(&ed),
            ["A", ".a1", ".a2", "B", ".b1", ".b2", "..deep", "..n", "C"]
        );
        keys(&mut ed, "a-]");
        assert_eq!((ed.hoists.len(), ed.cur), (0, 7));

        // `a2`, which is in no part, was changed before.
        let mut ed = to_hoist();
        keys(&mut ed, "up up up up up end text:Z up c-k l");
        keys(&mut ed, "down down down down c-k l c-k [");
        assert_eq!(in_sight(&ed), ["a1", "b2", ".deep"]);
        assert_eq!(shape(&ed)[2], ".a2Z");
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!((shape(&ed), ed.hoists.len()), (shape(&to_hoist()), 0));

        let mut ed = parts_hoisted();
        keys(&mut ed, "down");
        assert!(ed.go_to_headline(7));
        assert_eq!((ed.cur, ed.hoists.len()), (7, 0));
        assert_eq!(keys(&mut ed, "a-left"), [Outcome::Done]);
        assert_eq!(in_sight(&ed), ["a1", "b2", ".deep"]);
        assert_eq!((ed.cur, ed.hoisted()), (2, Some(Hoisted::Parts(2))));
    }

    /// `c-k w` writes a part of the outline to a file of its own, which
    /// SKPlus does not do (its *Block Write to File* writes a text file): the
    /// key asks for the file's name, and `portion_otl` gives what is to be
    /// written: the block as *Block Copy* takes it, with its notes, if it
    /// shows, or else all that is in sight. The outline is not changed.
    #[test]
    fn c_k_w_writes_the_block_or_what_is_in_sight() {
        let name = |ed: &Editor| match ed.prompt() {
            Some(Prompt::Write { what, name }) => {
                assert!(!name.offered());
                Some((*what, String::from_utf8_lossy(&name.text).to_string()))
            }
            _ => None,
        };
        let written = |ed: &Editor| {
            let (otl, headlines) = ed.portion_otl().unwrap();
            let new = Editor::from_otl(&otl).unwrap();
            assert_eq!(new.lines.len(), headlines);
            assert!(new.lines.iter().all(|h| !h.marked));
            assert_eq!(sound(&new), Ok(()));
            new
        };

        // No block shows and no headline is hoisted: the whole outline, as a
        // save writes it. The name is typed, or pasted; `esc` closes the box,
        // and so does `enter` without a name.
        let mut ed = to_hoist();
        keys(&mut ed, "up up up f9 text:a text:note esc up");
        ed.set_changed(false);
        let before = (ed.to_otl().unwrap(), shape(&ed));
        assert_eq!(keys(&mut ed, "c-k w"), [Outcome::Prefix, Outcome::Done]);
        assert_eq!(name(&ed), Some((Portion::Whole, String::new())));
        assert_eq!(keys(&mut ed, "enter"), [Outcome::Done]);
        assert_eq!(name(&ed), None);
        keys(&mut ed, "c-k w space space");
        assert_eq!(keys(&mut ed, "enter"), [Outcome::Done]);
        assert_eq!(name(&ed), None);
        keys(&mut ed, "c-k w text:co bksp esc");
        assert_eq!(name(&ed), None);
        keys(&mut ed, "c-k w text:co");
        assert_eq!(ed.paste("py.OTL\nmore"), Ok(Pasted::Field));
        assert_eq!(name(&ed), Some((Portion::Whole, "copy.OTL".to_string())));
        assert_eq!(
            keys(&mut ed, "enter"),
            [Outcome::Write("copy.OTL".to_string())]
        );
        assert_eq!(name(&ed), None);
        assert_eq!(ed.portion_otl().unwrap(), (before.0.clone(), 8));
        assert_eq!(shape(&written(&ed)), before.1);

        // The program could not write: the name is asked for again, and what
        // is typed goes behind it.
        ed.ask_write("copy.OTL");
        keys(&mut ed, "2");
        assert_eq!(name(&ed), Some((Portion::Whole, "copy.OTL2".to_string())));
        keys(&mut ed, "esc");

        // A hoisted headline: it and those under it, a level up as they show,
        // with the cursor where it is.
        keys(&mut ed, "a-[ down down");
        assert_eq!(in_sight(&ed), ["B", ".b1", ".b2", "..deep"]);
        keys(&mut ed, "c-k w");
        assert_eq!(name(&ed), Some((Portion::Hoisted, String::new())));
        keys(&mut ed, "esc");
        let new = written(&ed);
        assert_eq!(shape(&new), ["B", ".b1[anote]", ".b2", "..deep"]);
        // (A file's cursor is the previous position of the outline read.)
        assert_eq!(new.previous, Some(2));
        keys(&mut ed, "a-]");

        // A block that shows: its headlines, those under no other one of it
        // on the top level, with their notes, and the cursor on the first.
        // Here it is b1 and, with what is under it, b2; then C as well.
        keys(&mut ed, "up f7 down c-k l c-k w");
        assert_eq!(name(&ed), Some((Portion::Block, String::new())));
        keys(&mut ed, "esc");
        let new = written(&ed);
        assert_eq!(shape(&new), ["b1[anote]", "b2", ".deep"]);
        assert_eq!(new.previous, Some(0));
        keys(&mut ed, "c-pgdn c-k l");
        assert_eq!(shape(&written(&ed)), ["b1[anote]", "b2", ".deep", "C"]);
        // The block is still marked, and the outline is as it was but for
        // its marks.
        assert_eq!(ed.portion(), Portion::Block);
        assert_eq!(shape(&ed), before.1);

        // In a hoist that the block is outside of, all that is in sight; and
        // once the block does not show, the whole outline again.
        keys(&mut ed, "c-pgup a-[");
        assert_eq!(ed.portion(), Portion::Hoisted);
        assert_eq!(shape(&written(&ed)), ["A", ".a1", ".a2"]);
        keys(&mut ed, "a-] c-k h");
        assert_eq!(ed.portion(), Portion::Whole);
        assert_eq!(written(&ed).lines.len(), 8);

        // In a note's window the key is not this command.
        keys(&mut ed, "f9 c-k w");
        assert!(ed.note().is_some() && ed.prompt().is_none());
    }

    /// `a-[` hoists the cursor's headline: it and those under it are all
    /// that the commands have, on the top level, until `a-]`. The file is
    /// the whole outline all the while. SKPlus has no hoist.
    #[test]
    fn a_hoisted_headline_is_the_outline_for_a_while() {
        let mut ed = to_hoist();
        assert_eq!(keys(&mut ed, "a-]"), [Outcome::NotHoisted]);
        let whole = shape(&ed);
        let changes = ed.history.count();
        ed.set_changed(false);
        keys(&mut ed, "up up up up");
        assert_eq!(keys(&mut ed, "a-["), [Outcome::Done]);
        assert_eq!(in_sight(&ed), ["B", ".b1", ".b2", "..deep"]);
        let hoisted = |ed: &Editor| match ed.hoisted() {
            Some(Hoisted::Headline(h)) => Some(h.text.clone()),
            _ => None,
        };
        assert_eq!(hoisted(&ed), Some(b"B".to_vec()));
        assert_eq!((ed.cur, ed.top), (0, 0));
        // Nothing has changed: the outline is what it was, and so is the file
        // that a save writes, with the cursor's bit on the hoisted headline.
        assert_eq!(shape(&ed), whole);
        assert!(!ed.changed() && ed.history.count() == changes);
        let back = Editor::from_otl(&ed.to_otl().unwrap()).unwrap();
        assert_eq!((shape(&back), back.previous), (whole, Some(3)));

        // The outline's start and end are the hoist's, for moving and for a
        // search, which finds nothing of what is outside.
        keys(&mut ed, "up c-pgup");
        assert_eq!(ed.cur, 0);
        keys(&mut ed, "c-pgdn");
        assert_eq!(in_sight(&ed)[ed.cur], "..deep");
        assert_eq!(
            keys(&mut ed, "c-pgup f10 text:a f3").last(),
            Some(&forward_find("a", false))
        );
        keys(&mut ed, "f10 text:deep f3");
        assert_eq!((ed.notice(), ed.cur), (None, 3));

        // What is typed and made is in the outline, and a headline made
        // beside the hoisted one shows with it.
        keys(&mut ed, "end text:! enter s-tab s-tab text:B2");
        assert_eq!(in_sight(&ed), ["B", ".b1", ".b2", "..deep!", "B2"]);
        assert!(ed.changed());

        // A headline is hoisted inside the hoist, and each is left in turn,
        // with the cursor on the headline it is on.
        keys(&mut ed, "up up home right");
        let col = ed.cursor_col();
        assert_eq!(keys(&mut ed, "a-["), [Outcome::Done]);
        assert_eq!(in_sight(&ed), ["b2", ".deep!"]);
        // The cursor is at its place in the text, which is a level further left.
        assert_eq!(ed.cursor_col(), col - 2);
        assert_eq!(keys(&mut ed, "a-["), [Outcome::NothingToHoist]);
        assert_eq!(keys(&mut ed, "a-]"), [Outcome::Done]);
        assert_eq!(in_sight(&ed), ["B", ".b1", ".b2", "..deep!", "B2"]);
        assert_eq!((ed.cur, ed.cursor_col()), (2, col));
        keys(&mut ed, "down");
        assert!(ed.hoisted().is_some());
        assert_eq!(
            keys(&mut ed, "a-] a-]"),
            [Outcome::Done, Outcome::NotHoisted]
        );
        assert_eq!(
            shape(&ed),
            ["A", ".a1", ".a2", "B", ".b1", ".b2", "..deep!", "B2", "C"]
        );
        assert_eq!((ed.cur, ed.hoisted().is_none()), (6, true));
        sound(&ed).unwrap();

        // A headline that has all of the outline under it is not hoisted.
        let mut ed = Editor::new();
        assert_eq!(keys(&mut ed, "a-["), [Outcome::NothingToHoist]);
    }

    /// `a-]` puts the window where it was when `a-[` hoisted the headline, so
    /// that hoisting a headline and leaving it again moves nothing. If the
    /// cursor has gone where that window would not show it, the window moves
    /// as little as it takes.
    #[test]
    fn leaving_a_hoist_gives_the_window_back() {
        // A window of five rows on A, a1, a2, B, b1, b2, deep, C.
        let small = || {
            let mut ed = to_hoist();
            ed.set_size(5, 40);
            keys(&mut ed, "c-pgup down down down down");
            assert_eq!((ed.cur, ed.top), (4, 1));
            ed
        };

        // There and back: the window is where it was, not on the headline.
        let mut ed = small();
        keys(&mut ed, "a-[");
        assert_eq!((in_sight(&ed), ed.cur, ed.top), (vec!["b1".into()], 0, 0));
        keys(&mut ed, "a-]");
        assert_eq!((ed.cur, ed.top), (4, 1));

        // A hoist inside a hoist: each `a-]` gives back the window of its own.
        let mut ed = small();
        keys(&mut ed, "up a-[ down");
        assert_eq!((in_sight(&ed).len(), ed.cur, ed.top), (4, 1, 0));
        keys(&mut ed, "a-[");
        assert_eq!(in_sight(&ed), ["b1"]);
        keys(&mut ed, "a-]");
        assert_eq!((in_sight(&ed).len(), ed.cur, ed.top), (4, 1, 0));
        keys(&mut ed, "a-]");
        assert_eq!((ed.cur, ed.top), (4, 1));

        // The cursor has gone further down than that window shows: the
        // window follows it, with the cursor on the row before the last.
        let mut ed = small();
        keys(&mut ed, "up a-[ c-pgdn");
        assert_eq!(in_sight(&ed)[ed.cur], "..deep");
        keys(&mut ed, "a-]");
        assert_eq!((ed.cur, ed.top), (6, 3));

        // A change taken back inside the hoist leaves and enters it, and the
        // window to come back to is still the one it was.
        let mut ed = small();
        keys(&mut ed, "up a-[ end text:! a-bksp");
        assert_eq!((ed.hoisted().is_some(), ed.text()), (true, &b"B"[..]));
        keys(&mut ed, "a-]");
        assert_eq!((ed.cur, ed.top), (3, 1));
        sound(&ed).unwrap();
    }

    /// `a-bksp` takes a change back in the hoist it was made in. A change
    /// that was made outside leaves the hoist, to show where it was made.
    #[test]
    fn a_change_is_taken_back_in_the_hoist_or_leaves_it() {
        let mut ed = to_hoist();
        // A change outside, then two inside the hoist of B.
        keys(&mut ed, "c-pgup text:X down down down a-[");
        keys(&mut ed, "down text:Y down c-y");
        assert_eq!(in_sight(&ed), ["B", ".Yb1", ".deep"]);
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!(in_sight(&ed), ["B", ".Yb1", ".b2", "..deep"]);
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!(in_sight(&ed), ["B", ".b1", ".b2", "..deep"]);
        assert_eq!((ed.cur, ed.hoisted().is_some()), (1, true));
        sound(&ed).unwrap();
        // Put back, they are in the hoist again.
        keys(&mut ed, "as-bksp as-bksp");
        assert_eq!(in_sight(&ed), ["B", ".Yb1", ".deep"]);
        keys(&mut ed, "a-bksp a-bksp");

        // The change before those was outside: the outline is whole for it.
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert!(ed.hoisted().is_none());
        assert_eq!((shape(&ed), ed.cur), (shape(&to_hoist()), 0));
        sound(&ed).unwrap();
    }

    /// A headline that a save took away comes back in the hoist if its place
    /// is under the hoisted headline, and leaves the hoist if not.
    #[test]
    fn a_headline_is_brought_back_into_the_hoist_or_outside_it() {
        use crate::lost::taken_away;
        let mut ed = to_hoist();
        let old = ed.headlines().to_vec();
        // b1 goes, and a2.
        keys(&mut ed, "up up up c-y c-pgup down down c-y");
        assert_eq!(shape(&ed), ["A", ".a1", "B", ".b2", "..deep", "C"]);
        let lost = taken_away(&old, &ed.headlines(), "then");
        let row = |text: &[u8]| lost.iter().find(|row| row.lines[0].text == text).unwrap();
        keys(&mut ed, "c-pgup down down a-[");
        assert_eq!(in_sight(&ed), ["B", ".b2", "..deep"]);

        assert!(ed.bring_back(row(b"b1")).is_some());
        assert_eq!(in_sight(&ed), ["B", ".b1", ".b2", "..deep"]);
        assert_eq!((ed.cur, ed.hoisted().is_some()), (1, true));
        sound(&ed).unwrap();

        assert!(ed.bring_back(row(b"a2")).is_some());
        assert!(ed.hoisted().is_none());
        assert_eq!((shape(&ed), ed.cur), (shape(&to_hoist()), 2));
        sound(&ed).unwrap();
    }

    /// So it is with a hoisted block: what comes back under a headline of
    /// one of its parts is in that part, and what comes back beside a part
    /// leaves the parts.
    #[test]
    fn a_headline_is_brought_back_into_a_part_or_outside_the_parts() {
        use crate::lost::taken_away;
        let mut ed = to_hoist();
        let old = ed.headlines().to_vec();
        // deep goes, and a2.
        keys(&mut ed, "up c-y c-pgup down down c-y");
        assert_eq!(shape(&ed), ["A", ".a1", "B", ".b1", ".b2", "C"]);
        let lost = taken_away(&old, &ed.headlines(), "then");
        let row = |text: &[u8]| lost.iter().find(|row| row.lines[0].text == text).unwrap();
        // a1 and b2, each a part.
        keys(&mut ed, "c-pgup down c-k l down down down c-k l c-k [");
        assert_eq!(in_sight(&ed), ["a1", "b2"]);

        assert!(ed.bring_back(row(b"deep")).is_some());
        assert_eq!(in_sight(&ed), ["a1", "b2", ".deep"]);
        assert_eq!((ed.cur, ed.hoisted()), (2, Some(Hoisted::Parts(2))));
        sound(&ed).unwrap();

        assert!(ed.bring_back(row(b"a2")).is_some());
        assert!(ed.hoisted().is_none());
        assert_eq!((shape(&ed), ed.cur), (shape(&to_hoist()), 2));
        sound(&ed).unwrap();
    }

    /// otled's own undo in the outline: `a-bksp` takes back each change to the
    /// headlines, the latest first, and `as-bksp` puts them back. SKPlus has
    /// neither; its *Delete Undo Headline* (`c-q l`) is not in otled.
    #[test]
    fn every_change_to_the_outline_is_taken_back() {
        let mut ed = Editor::new();
        assert_eq!(
            keys(&mut ed, "a-bksp as-bksp"),
            [Outcome::NothingToUndo, Outcome::NothingToRedo]
        );
        assert!(matches!(
            keys(&mut ed, "c-q l")[..],
            [Outcome::Prefix, Outcome::Unknown(_)]
        ));

        // Characters typed one after another are one change, and a key between
        // two of them parts them. The cursor goes where it was before.
        keys(&mut ed, "text:one left text:X");
        assert_eq!(shape(&ed), ["onXe"]);
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!((shape(&ed), ed.cursor_col()), (vec!["one".to_string()], 5));
        keys(&mut ed, "a-bksp");
        assert_eq!((shape(&ed), ed.cursor_col()), (vec![String::new()], 3));
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::NothingToUndo]);
        // Put back, the cursor goes where it was after the change.
        assert_eq!(
            keys(&mut ed, "as-bksp as-bksp"),
            [Outcome::Done, Outcome::Done]
        );
        assert_eq!((shape(&ed), ed.cursor_col()), (vec!["onXe".to_string()], 6));
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::NothingToRedo]);

        // A new headline, one a level down, and what was typed in each.
        keys(&mut ed, "end enter text:two a-enter text:three");
        assert_eq!(shape(&ed), ["onXe", "two", ".three"]);
        keys(&mut ed, "a-bksp a-bksp");
        assert_eq!(
            (shape(&ed), ed.cur),
            (vec!["onXe".into(), "two".to_string()], 1)
        );
        keys(&mut ed, "a-bksp a-bksp");
        assert_eq!(
            (shape(&ed), ed.cur, ed.cursor_col()),
            (vec!["onXe".to_string()], 0, 7)
        );
        keys(&mut ed, "as-bksp as-bksp as-bksp as-bksp");
        assert_eq!(shape(&ed), ["onXe", "two", ".three"]);

        // A closed headline that was deleted with what is under it comes back
        // closed, with the cursor on it.
        keys(&mut ed, "up kp- c-y y");
        assert_eq!(shape(&ed), ["onXe"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(
            (shape(&ed), ed.cur),
            (vec!["onXe".into(), "two+".into(), ".three".to_string()], 1)
        );
        // Opening, closing and marking headlines are no changes: nothing of
        // them is taken back, and what was taken back can still be put back.
        keys(&mut ed, "kp+ f7 f8 kp-");
        keys(&mut ed, "as-bksp");
        assert_eq!(shape(&ed), ["onXe"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["onXe", "two+", ".three"]);

        // A headline moved, and one a level down with what is under it.
        keys(&mut ed, "c-pgup c-down");
        assert_eq!(shape(&ed), ["two+", ".three", "onXe"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(
            (shape(&ed), ed.cur),
            (vec!["onXe".into(), "two+".into(), ".three".to_string()], 0)
        );
        keys(&mut ed, "down tab");
        assert_eq!(shape(&ed), ["onXe", ".two+", "..three"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["onXe", "two+", ".three"]);

        // For the outline, all that a visit to a note's window changed is one
        // change. In the window the note's own undo goes key by key, also in a
        // note that the outline has put back.
        keys(&mut ed, "f9 text:note enter text:more esc");
        assert_eq!(shape(&ed), ["onXe", "two+[note/more]", ".three"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["onXe", "two+", ".three"]);
        keys(&mut ed, "as-bksp f9 a-bksp esc");
        assert_eq!(shape(&ed), ["onXe", "two+[note/]", ".three"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["onXe", "two+[note/more]", ".three"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["onXe", "two+", ".three"]);

        // A change in a headline that is hidden by now: what hides it is
        // opened, and the cursor is on it.
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:top a-enter text:kid left text:! up kp- c-pgup",
        );
        assert_eq!(shape(&ed), ["top+", ".ki!d"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(
            (shape(&ed), ed.cur),
            (vec!["top".into(), ".kid".to_string()], 1)
        );
        assert_eq!(sound(&ed), Ok(()));

        // A multiline paste and a date at the cursor are each one change.
        ed.paste("first\nsecond").unwrap();
        assert_eq!(shape(&ed), ["top", ".kid[first/second]"]);
        keys(&mut ed, "end");
        assert_eq!(ed.date("20261205_1146 Sat "), Outcome::Done);
        assert_eq!(shape(&ed), ["top", ".kid20261205_1146 Sat[first/second]"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["top", ".kid[first/second]"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["top", ".kid"]);
        // A new change leaves nothing to put back.
        keys(&mut ed, "text:?");
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::NothingToRedo]);
    }

    /// In a *Search Replace* each Y is a change of its own, and A is one change
    /// for all the places it replaced, in headlines and in notes.
    #[test]
    fn a_search_replace_is_taken_back_answer_by_answer() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:ab enter text:ab_ab a-enter text:cab f9 text:ab esc c-pgup",
        );
        assert_eq!(shape(&ed), ["ab", "ab_ab", ".cab[ab]"]);
        keys(&mut ed, "c-q a text:ab enter text:Z enter y y n");
        assert_eq!(keys(&mut ed, "a"), [Outcome::Replaced(4)]);
        // The last place was in a note, whose window is open on it.
        keys(&mut ed, "esc");
        assert_eq!(shape(&ed), ["Z", "Z_ab", ".cZ[Z]"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["Z", "Z_ab", ".cab[ab]"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed), ["Z", "ab_ab", ".cab[ab]"]);
        keys(&mut ed, "a-bksp");
        assert_eq!(
            (shape(&ed), ed.cur),
            (vec!["ab".into(), "ab_ab".into(), ".cab[ab]".to_string()], 0)
        );
        keys(&mut ed, "as-bksp as-bksp as-bksp");
        assert_eq!(shape(&ed), ["Z", "Z_ab", ".cZ[Z]"]);
        assert_eq!(sound(&ed), Ok(()));
    }

    /// After `a-bksp` or `as-bksp` the dot for a changed outline is on, unless
    /// the outline is what was last saved.
    #[test]
    fn the_dot_goes_when_the_outline_is_what_was_saved() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:a a-bksp");
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp enter text:b");
        ed.set_changed(false); // saved
        keys(&mut ed, "text:c");
        assert!(ed.changed());
        keys(&mut ed, "a-bksp");
        assert!(!ed.changed());
        keys(&mut ed, "a-bksp");
        assert!(ed.changed());
        keys(&mut ed, "as-bksp");
        assert!(!ed.changed());
        keys(&mut ed, "as-bksp");
        assert!(ed.changed());
        // Saved again, a step back, and another change from there: what was
        // saved cannot be come back to.
        ed.set_changed(false);
        keys(&mut ed, "a-bksp text:d a-bksp");
        assert!(ed.changed());
        keys(&mut ed, "as-bksp a-bksp a-bksp a-bksp a-bksp");
        assert_eq!(shape(&ed), [""]);
        assert!(ed.changed());
    }

    /// Every recording of SKPlus under testdata/cases, replayed: the same keys must
    /// leave the same file and the same window.
    #[test]
    fn recorded_cases_replay() {
        let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/cases");
        let mut dirs: Vec<_> = fs::read_dir(&cases)
            .expect("testdata/cases")
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        assert!(!dirs.is_empty());
        let mut failed = Vec::new();
        let (mut typing_mode, mut skplus_undo) = (Vec::new(), Vec::new());
        let mut retired_search = Vec::new();
        for dir in &dirs {
            let name = dir.file_name().unwrap().to_string_lossy().to_string();
            let keys = fs::read_to_string(dir.join("keys.txt")).expect("keys.txt");
            // What otled does not have is not replayed.
            let (mode, undo) = (switches_typing_mode(&keys), presses_skplus_undo(&keys));
            if mode {
                typing_mode.push(name.clone());
            }
            if undo {
                skplus_undo.push(name.clone());
            }
            let retired = presses_retired_search(&keys);
            if retired {
                retired_search.push(name.clone());
            }
            if mode || undo || retired {
                continue;
            }
            let wrong = std::panic::catch_unwind(|| replay(dir))
                .unwrap_or_else(|_| vec!["panicked".to_string()]);
            let parts: Vec<&str> = wrong.iter().map(|w| w.split(':').next().unwrap()).collect();
            let on_purpose = DIFFERENT_ON_PURPOSE.iter().find(|(case, _)| *case == name);
            let want: &[&str] = on_purpose.map_or(&[], |(_, parts)| parts);
            if parts != want {
                failed.push(format!(
                    "{name}: to differ in {want:?}: {}",
                    wrong.join("; ")
                ));
            }
        }
        for (name, _) in DIFFERENT_ON_PURPOSE {
            assert!(cases.join(name).is_dir(), "{name}: no such case");
            let left_out = typing_mode
                .iter()
                .chain(&skplus_undo)
                .chain(&retired_search)
                .any(|case| case == name);
            assert!(!left_out, "{name}: not replayed, so nothing differs");
        }
        assert_eq!(typing_mode.len(), TYPING_MODE_CASES, "{typing_mode:?}");
        assert_eq!(skplus_undo.len(), SKPLUS_UNDO_CASES, "{skplus_undo:?}");
        assert_eq!(
            retired_search.len(),
            RETIRED_SEARCH_CASES,
            "{retired_search:?}"
        );
        assert!(
            failed.is_empty(),
            "{} of {} cases differ from SKPlus:\n{}",
            failed.len(),
            dirs.len(),
            failed.join("\n")
        );
    }
}
