//! A note while its window is open: what SKPlus's Notepad does with the note of
//! one headline.
//!
//! Like the outline, this knows nothing of a terminal: keys come in by name and
//! the window's rows go out as text. What each key does was taken from recordings
//! of the real program (the `note-` cases under `testdata/cases/`, described in
//! `about_skplus/outliner_behavior.md`); the outline's tests replay them.

use crate::command::{Command, Input};
use crate::history::History;
use crate::outline::{cp437_byte, screen_char, window_span};
use crate::search::{Direction, Matcher};
use crate::url::{self, Url};
use crate::wiki;
use std::ops::Range;

/// SKPlus's window for a note: the size the recordings were made at.
pub const SKPLUS_NOTE_ROWS: usize = 8;
pub const SKPLUS_NOTE_COLS: usize = 48;

/// The right margin (SKPlus's "Margin 65"): a character typed beyond it wraps a
/// line that has more characters than this.
pub const MARGIN: usize = 65;

/// The most bytes a note has in the editor, CR LF between its lines counted:
/// the new `.otl` format's field limit.
pub const MAX_NOTE_BYTES: usize = crate::format::MAX_FIELD_BYTES;

/// What SKPlus's Notepad holds: of a longer note it keeps the first 8192 bytes
/// once the note's window has been opened there.
pub const SKPLUS_NOTE_BYTES: usize = 8192;

const LINE_END: &[u8] = b"\r\n";

/// What a key led to, for the outline that owns the note.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    ReadOnly,
    Done,
    /// The key would have made the note longer than it can be.
    NoteFull,
    /// The key was taken, and the note is now longer than SKPlus's Notepad holds.
    BeyondSkplus,
    /// `a-bksp` with no change to take back, `as-bksp` with none to put back.
    NothingToUndo,
    NothingToRedo,
    NoSuchChar(char),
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
    history: History<u8>,
    /// Show every link in full, or hide the URL after `[label]`.
    reveal: bool,
}

#[derive(Default)]
pub struct NoteSpans {
    pub has_links: bool,
    pub links: Vec<Vec<Range<usize>>>,
    pub wiki: Vec<Vec<Range<usize>>>,
    pub unmade: Vec<Vec<Range<usize>>>,
}

impl Note {
    /// Open a headline's note, or a new one for a headline without: the cursor at
    /// the start of its first line.
    pub(crate) fn open(text: Option<&[u8]>, rows: usize, cols: usize) -> Note {
        let lines = owned_lines(text.unwrap_or_default());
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
            reveal: false,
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
        // the note's byte limit
        self.col = col;
        self.clamp_column();
        self.follow();
    }

    fn clamp_column(&mut self) {
        let limit = self.lines[self.row].len().max(MAX_NOTE_BYTES);
        self.col = self.conceal(self.row).normalize(self.col.min(limit));
    }

    pub(crate) fn set_reveal(&mut self, reveal: bool) {
        self.reveal = reveal;
        self.clamp_column();
        self.follow();
    }

    fn conceal(&self, row: usize) -> url::Conceal {
        url::Conceal::of(&self.lines[row], self.reveal)
    }

    fn display_col(&self) -> usize {
        self.conceal(self.row).to_display(self.col)
    }

    /// Move to another line, keeping the cursor's display column.
    fn set_row(&mut self, row: usize) {
        let display = self.display_col();
        self.row = row;
        let conceal = self.conceal(self.row);
        self.col = conceal.normalize(conceal.to_source(display));
    }

    /// Reverse replaces a span of the current line without moving the cursor.
    /// The row and link under the cursor, if any.
    pub(crate) fn link_at_cursor(&self) -> Option<(usize, Url)> {
        self.urls()
            .into_iter()
            .find(|u| u.at(self.row, self.col) && u.parts.len() == 1)
            .map(|u| (self.row, u))
    }

    /// Remove a labeled link's brackets and URL, leaving its label as text.
    pub(crate) fn unlink_at_cursor(&mut self) -> bool {
        let Some((label, part)) = self.urls().into_iter().find_map(|u| {
            if !u.at(self.row, self.col) || u.parts.len() != 1 {
                return None;
            }
            Some((u.label?, u.parts[0].1.clone()))
        }) else {
            return false;
        };
        let open = label.at.1.start;
        let close = label.at.1.end - 1;
        let end = part.end;
        self.change(|note| {
            let line = &mut note.lines[note.row];
            line.drain(close..end);
            line.remove(open);
            note.col = open;
        });
        true
    }

    /// Replace the URL of a labeled link, keeping its label and cursor.
    pub(crate) fn replace_link_target(
        &mut self,
        row: usize,
        range: Range<usize>,
        with: &[u8],
    ) -> bool {
        if row >= self.lines.len() || range.end > self.lines[row].len() || with.is_empty() {
            return false;
        }
        self.change(|note| {
            note.lines[row].splice(range, with.iter().copied());
        });
        true
    }

    pub(crate) fn overwrite(&mut self, start: usize, with: &[u8]) {
        self.edited = false;
        self.history.key();
        // A search may have reached beyond the usual limit in an imported line.
        self.change(|note| {
            note.lines[note.row][start..start + with.len()].copy_from_slice(with);
        });
    }

    /// Replace one match or the rest of this note in one pass. Keep each
    /// match separately undoable. Stop at the first one that does not fit.
    pub(crate) fn replace(
        &mut self,
        start: (usize, usize),
        matcher: Matcher<'_>,
        with: &[u8],
        all: bool,
    ) -> (Step, usize) {
        self.edited = false;
        let len = matcher.what.len();
        let mut size = self.size();
        let mut offset = 0;
        let mut count = 0;
        let mut step = Step::Done;
        let mut targets = url::target_spans(&self.lines);
        'rows: for (row, line) in self.lines.iter_mut().enumerate() {
            if row >= start.0 {
                let mut from = if row == start.0 { start.1 } else { 0 };
                while let Some(col) = matcher.find(line, from, Direction::Forward) {
                    let end = col + len;
                    if targets[row]
                        .iter()
                        .any(|span| col < span.end && span.start < end)
                    {
                        from = col + 1;
                        continue;
                    }
                    let next_size = size - len + with.len();
                    if next_size > MAX_NOTE_BYTES {
                        step = Step::NoteFull;
                    }
                    if step != Step::Done {
                        (self.row, self.col) = (row, col);
                        break 'rows;
                    }
                    let to = (row, col + with.len());
                    // A deletion can join a bare CR and LF. Redo and the
                    // next search must resume on the newly created row.
                    let joined = with.is_empty()
                        && col > 0
                        && line[col - 1] == b'\r'
                        && line.get(end) == Some(&b'\n');
                    let after = if joined { (row + 1, 0) } else { to };
                    if self.history.replace(
                        line,
                        offset,
                        col..end,
                        with,
                        (self.row, self.col),
                        after,
                    ) {
                        self.edited = true;
                        self.changed = true;
                    }
                    let delta = with.len() as isize - len as isize;
                    if delta != 0 {
                        for span in &mut targets[row] {
                            if span.start >= end {
                                span.start = (span.start as isize + delta).max(0) as usize;
                                span.end = (span.end as isize + delta).max(0) as usize;
                            }
                        }
                    }
                    count += 1;
                    size = next_size;
                    (self.row, self.col) = to;
                    from = to.1;
                    if !all || joined {
                        break 'rows;
                    }
                }
            }
            offset += line.len() + LINE_END.len();
        }
        self.normalize_lines();
        self.follow();
        (step, count)
    }

    /// An edit can bring two previously separate control bytes together.
    /// Keep the open rows, stored bytes and search positions in agreement.
    fn normalize_lines(&mut self) {
        if !self.lines.iter().any(|line| find(line, LINE_END).is_some()) {
            return;
        }
        let row = self.row;
        let previous = self.previous.0;
        let mut rows = Vec::new();
        for (i, line) in self.lines.iter().enumerate() {
            let parts = lines_of(line);
            let position = |col: usize| {
                let mut start = 0;
                for (n, part) in parts.iter().enumerate() {
                    if col <= start + part.len() || n + 1 == parts.len() {
                        return (rows.len() + n, col.saturating_sub(start));
                    }
                    start += part.len() + LINE_END.len();
                }
                unreachable!()
            };
            if row == i {
                (self.row, self.col) = position(self.col);
            }
            if previous == i {
                self.previous = position(self.previous.1);
            }
            rows.extend(parts.into_iter().map(<[u8]>::to_vec));
        }
        self.lines = rows;
    }

    /// The columns of the window's row that show `cols` of line `row`: where
    /// the text is that *Search Replace* asks about.
    pub fn window_cells(&self, row: usize, cols: Range<usize>) -> Option<(usize, Range<usize>)> {
        let at = row.checked_sub(self.top).filter(|&at| at < self.rows)?;
        let cols = url::Conceal::of(&self.lines[row], self.reveal).map_range(cols)?;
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
    pub(crate) fn take_history(&mut self) -> History<u8> {
        self.history.key();
        std::mem::take(&mut self.history)
    }

    pub(crate) fn set_history(&mut self, history: History<u8>) {
        self.history = history;
    }

    pub(crate) fn history_snapshot(&self) -> History<u8> {
        let mut history = self.history.clone();
        history.key();
        history
    }

    pub(crate) fn end_typing(&mut self) {
        self.history.key();
    }

    /// The changes are this note's: the latest left the lines that are there,
    /// and so did taking back the one that can be put back.
    #[cfg(test)]
    pub(crate) fn history_fits(&self) -> bool {
        self.history.fits(&self.lines.join(LINE_END))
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
        self.display_col().saturating_sub(self.left)
    }

    /// The window's rows from the top, without trailing spaces; fewer than its
    /// height where the note ends.
    pub fn window(&self) -> Vec<String> {
        self.lines
            .iter()
            .skip(self.top)
            .take(self.rows)
            .map(|line| {
                let conceal = url::Conceal::of(line, self.reveal);
                let shown: String = conceal
                    .display()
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

    /// The URL the cursor is on, if it is on one or on its label.
    pub fn url_at_cursor(&self) -> Option<String> {
        self.urls()
            .into_iter()
            .find(|url| url.at(self.row, self.col))
            .map(|url| url.text)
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

    pub(crate) fn spans(&self, is_name: impl Fn(&[u8]) -> bool) -> NoteSpans {
        let urls = self.urls();
        let (known, unknown): (Vec<_>, Vec<_>) = wiki::outside_links(&self.lines, &urls)
            .into_iter()
            .partition(|(row, at)| is_name(&self.lines[*row][at.clone()]));
        NoteSpans {
            has_links: !urls.is_empty(),
            links: self.in_window(urls.into_iter().flat_map(|u| u.spans())),
            wiki: self.in_window(known.into_iter()),
            unmade: self.in_window(unknown.into_iter()),
        }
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
            if !(self.top..self.top + rows).contains(&row) {
                continue;
            }
            let Some(cols) = url::Conceal::of(&self.lines[row], self.reveal).map_range(cols) else {
                continue;
            };
            if let Some(cols) = window_span(cols, self.left, self.cols) {
                links[row - self.top].push(cols);
            }
        }
        links
    }

    // ---- keys ----

    /// Left and Right can select a line break. Vertical movements keep the
    /// cursor column on short lines. Only the selection endpoint is clamped
    /// to the line's text, by `place`.
    pub(crate) fn move_selection(&mut self, command: Command) {
        let (row, col) = self.place();
        match command {
            Command::NextChar if col == self.lines[row].len() && row + 1 < self.lines.len() => {
                self.go_to(row + 1, 0);
            }
            Command::PreviousChar if col == 0 && row > 0 => {
                self.go_to(row - 1, self.lines[row - 1].len());
            }
            Command::NextChar => {
                let conceal = self.conceal(row);
                let display = conceal.to_display(col) + 1;
                let pos = conceal
                    .normalize(conceal.to_source(display))
                    .min(self.lines[row].len());
                self.go_to(row, pos);
            }
            Command::PreviousChar => {
                let conceal = self.conceal(row);
                let display = conceal.to_display(col).saturating_sub(1);
                let pos = conceal.normalize(conceal.to_source(display));
                self.go_to(row, pos);
            }
            _ => {
                self.edited = false;
                self.run(command);
                self.clamp_column();
                self.follow();
            }
        }
    }

    /// Execute an already resolved edit. Shared commands stay in Editor.
    pub(crate) fn edit(&mut self, input: Input, read_only: bool) -> Step {
        use Command::*;
        self.edited = false;
        let command = match input {
            Input::Type(c) => {
                if read_only {
                    return Step::ReadOnly;
                }
                let Some(byte) = cp437_byte(c) else {
                    return Step::NoSuchChar(c);
                };
                self.history.typed();
                return self.try_change(|note| note.put(byte));
            }
            Input::Run(Undo) => return self.undo(),
            Input::Run(Redo) => return self.redo(),
            Input::Run(command) => command,
            _ => unreachable!("expected a note edit"),
        };
        if read_only
            && matches!(
                command,
                NewLine
                    | Tab
                    | DeletePreviousChar
                    | DeleteChar
                    | DeletePreviousWord
                    | DeleteWord
                    | DeleteLine
            )
        {
            return Step::ReadOnly;
        }
        // SKPlus's word, scroll and deletion commands remember the
        // previous position. Reassigning a command keeps this behavior.
        self.change(|note| {
            if matches!(
                command,
                PreviousWord
                    | NextWord
                    | ScrollUp
                    | ScrollDown
                    | DeletePreviousWord
                    | DeleteWord
                    | DeleteLine
            ) && (command != DeletePreviousWord || note.col > 0)
            {
                note.previous = (note.row, note.col);
            }
            note.run(command)
        })
    }

    /// Do what a key says. If the text comes out other than it was, the note has
    /// changed; if the note comes out longer than it can be, the key is refused
    /// and nothing has happened.
    fn change(&mut self, change: impl FnOnce(&mut Note)) -> Step {
        self.try_change(|note| {
            change(note);
            Ok(())
        })
    }

    fn try_change(&mut self, change: impl FnOnce(&mut Note) -> Result<(), Step>) -> Step {
        let before = self.clone();
        let result = change(self);
        let changed = self.lines != before.lines;
        if let Err(step) = result.and_then(|()| {
            if changed && self.size() > MAX_NOTE_BYTES.max(before.size()) {
                Err(Step::NoteFull)
            } else {
                Ok(())
            }
        }) {
            *self = before;
            return step;
        }
        if changed {
            self.changed = true;
            self.edited = true;
            self.normalize_lines();
        }
        // The cursor's farthest place, also behind a longer line from a file.
        self.clamp_column();
        self.follow();
        let beyond = before.size() <= SKPLUS_NOTE_BYTES && self.size() > SKPLUS_NOTE_BYTES;
        if changed {
            let (from, to) = ((before.row, before.col), (self.row, self.col));
            self.history.record(
                before.lines.join(LINE_END),
                from,
                &self.lines.join(LINE_END),
                to,
            );
        }
        if beyond {
            return Step::BeyondSkplus;
        }
        Step::Done
    }

    /// `a-bksp`: take back the latest change to the note. The cursor goes where
    /// it was before that change.
    fn undo(&mut self) -> Step {
        let mut bytes = self.lines.join(LINE_END);
        match self.history.take_back(&mut bytes) {
            Some(put) => self.after_put_back(put.cursor, &bytes),
            None => Step::NothingToUndo,
        }
    }

    /// `as-bksp`: make again the change that `a-bksp` took back last. The cursor
    /// goes where it was after that change.
    fn redo(&mut self) -> Step {
        let mut bytes = self.lines.join(LINE_END);
        match self.history.put_back(&mut bytes) {
            Some(put) => self.after_put_back(put.cursor, &bytes),
            None => Step::NothingToRedo,
        }
    }

    /// The note is as it was before a change, or after it again, and the
    /// cursor goes to `cursor`: that is a change of the text like any other,
    /// and `bytes` is its restored text. A previous position stays
    /// within the note.
    fn after_put_back(&mut self, cursor: (usize, usize), bytes: &[u8]) -> Step {
        let size = self.size();
        self.lines = owned_lines(bytes);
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
            Command::PreviousLine => self.set_row(self.row.saturating_sub(1)),
            Command::NextLine => self.set_row((self.row + 1).min(last)),
            Command::PreviousChar => {
                let conceal = self.conceal(self.row);
                let display = conceal.to_display(self.col).saturating_sub(1);
                self.col = conceal.normalize(conceal.to_source(display));
            }
            Command::NextChar => {
                let conceal = self.conceal(self.row);
                let display = conceal.to_display(self.col) + 1;
                self.col = conceal.normalize(conceal.to_source(display));
            }
            Command::PreviousWord => self.word_left(),
            Command::NextWord => self.word_right(),
            Command::StartOfLine => self.col = 0,
            Command::EndOfLine => self.col = len,
            // The window and the cursor both go a page; the cursor keeps its row.
            Command::PreviousScreen => {
                self.top = self.top.saturating_sub(page);
                self.set_row(self.row.saturating_sub(page));
            }
            // Going down the window may end up with the note's last line alone
            // on its first row.
            Command::NextScreen => {
                self.top = (self.top + page).min(last);
                self.set_row((self.row + page).min(last));
            }
            Command::StartOfNote => (self.row, self.col) = (0, 0),
            Command::EndOfNote => (self.row, self.col) = (last, self.lines[last].len()),
            // The window's first row, and the row before its last: the cursor
            // keeps its column.
            Command::StartOfWindow => self.set_row(self.top),
            Command::EndOfWindow => self.set_row((self.top + self.rows - 2).min(last)),
            // The window goes a line toward the note's start. The cursor stays
            // on its line, but keeps off the window's last row.
            Command::ScrollUp => {
                if self.top > 0 {
                    self.top -= 1;
                    self.set_row(self.row.min(self.top + self.rows - 2));
                }
            }
            // The window goes a line toward the note's end, until its last row
            // is empty. The cursor stays on its line, or on the first row.
            Command::ScrollDown => {
                if self.top + self.rows <= self.lines.len() {
                    self.top += 1;
                    self.set_row(self.row.max(self.top));
                }
            }
            // The two places change: the cursor goes to the previous position,
            // and where it was is the previous position then.
            Command::PreviousPosition => {
                let to = self.previous;
                self.previous = (self.row, self.col);
                (self.row, self.col) = (to.0.min(last), to.1);
            }
            Command::NewLine => self.new_line(),
            Command::Tab => self.tab(),
            Command::DeletePreviousChar => self.delete_before(),
            Command::DeleteChar => self.delete(),
            Command::DeletePreviousWord => {
                let line = self.lines[self.row].clone();
                let at = self.col.min(line.len());
                let conceal = self.conceal(self.row);
                if let Some(open) = url::urls(&[&line]).iter().find_map(|u| {
                    if u.parts.len() != 1 {
                        return None;
                    }
                    let label = u.label.as_ref()?;
                    (label.at.1.start == at || label.at.1.start + 1 == at || u.parts[0].1.end == at)
                        .then_some(label.at.1.start)
                }) {
                    self.delete_word_before_link(open);
                    return;
                }
                let from = crate::word::previous(&line, at).unwrap_or(0);
                if from < at
                    && !conceal.is_hidden(from)
                    && !conceal.is_hidden(at.saturating_sub(1))
                    && !line[from..at].contains(&b'[')
                {
                    self.delete_from(from, at);
                    self.col = from;
                }
            }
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
            _ => unreachable!("not a note edit: {command:?}"),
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
        let col = self.display_col();
        if col < self.left {
            self.left = col;
        } else if col > self.left + last_col {
            self.left = col - last_col;
        }
    }

    // ---- moving by words ----

    /// The start of the word the cursor is in or after. With no word before the
    /// cursor on its line: the end of the line above.
    fn word_left(&mut self) {
        let conceal = self.conceal(self.row);
        let display = conceal.to_display(self.col);
        if let Some(pos) = crate::word::previous(conceal.display(), display) {
            self.col = conceal.normalize(conceal.to_source(pos));
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.lines[self.row].len();
        } else {
            self.col = 0;
        }
    }

    /// The start of the next word on the line, or the line's end after its last
    /// word. From the end of a line or beyond it: the first word of the lines
    /// below, or the end of the note if they have none.
    fn word_right(&mut self) {
        let conceal = self.conceal(self.row);
        let display = conceal.to_display(self.col);
        if display < conceal.display().len() {
            let pos = crate::word::next(conceal.display(), display);
            self.col = conceal.normalize(conceal.to_source(pos));
            return;
        }
        for row in self.row + 1..self.lines.len() {
            let conceal = self.conceal(row);
            if let Some(pos) = conceal.display().iter().position(u8::is_ascii_alphanumeric) {
                (self.row, self.col) = (row, conceal.to_source(pos));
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
    fn put(&mut self, byte: u8) -> Result<(), Step> {
        let col = self.col;
        let after_link = self.conceal(self.row).hides_end(col);
        let line = &mut self.lines[self.row];
        if byte == b' ' && col >= line.len() {
            self.col += 1;
            return Ok(());
        }
        if col > line.len() {
            line.resize(col, b' ');
        }
        if after_link && byte != b' ' && col <= line.len() {
            // A letter typed just after a concealed link must not extend its
            // URL; a space separates the new text from the link.
            line.insert(col, b' ');
            line.insert(col + 1, byte);
            self.col += 2;
        } else {
            line.insert(col, byte);
            self.col += 1;
        }
        if self.col > MARGIN && self.lines[self.row].len() > MARGIN {
            self.wrap()?;
        }
        Ok(())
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
    fn wrap(&mut self) -> Result<(), Step> {
        let first = self.row;
        let mut end = first + 1;
        while end < self.lines.len() && !is_blank(&self.lines[end]) {
            end += 1;
        }
        let mut text = self.lines[first].clone();
        let cursor = self.col.min(text.len());
        for line in &self.lines[first + 1..end] {
            text.push(b' ');
            text.extend(line.iter().skip_while(|&&b| b == b' '));
        }
        let mut out = Wrapped::default();
        out.append(&text, Some(cursor), false)?;
        let (row, col) = out.place.expect("wrapped cursor");
        (self.row, self.col) = (first + row, col);
        let out = out.lines;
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
        Ok(())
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
    /// line that pasted text made longer than the margin is cut at its spaces,
    /// as `wrap` cuts a paragraph, but lines are never joined: the text keeps
    /// its own. The cursor ends behind the pasted text. If the note comes out
    /// longer than it can be, nothing is pasted.
    pub(crate) fn paste(&mut self, pasted: &[Vec<u8>]) -> Step {
        self.edited = false;
        self.history.key();
        self.try_change(|note| note.put_lines(pasted))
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
        let deleting = !range.is_empty() && matches!(pasted, [part] if part.is_empty());
        self.change(|note| {
            let mut lines = pasted.to_vec();
            let mut head = note.lines[first][..start.min(note.lines[first].len())].to_vec();
            head.resize(start, b' ');
            head.extend_from_slice(&lines[0]);
            lines[0] = head;
            let back = lines.last_mut().expect("clipboard has at least one line");
            let cursor = (first + pasted.len() - 1, back.len());
            back.extend_from_slice(&note.lines[last][end.min(note.lines[last].len())..]);
            if deleting && tail == 0 {
                // Keep the cursor at the cut, just as Delete does. A line
                // break alone does not count as deleted text.
                let gone = note.lines[first..=last].iter().flatten().skip(start);
                end_after_delete(back, gone);
            }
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

    /// Terminal text wraps at the margin. Insert preserves exact lines.
    pub(crate) fn paste_terminal(&mut self, pasted: &[Vec<u8>]) -> Step {
        self.paste(pasted)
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

    fn put_lines(&mut self, pasted: &[Vec<u8>]) -> Result<(), Step> {
        let Some(last) = pasted.len().checked_sub(1) else {
            return Ok(());
        };
        let row = self.row;
        let line = &mut self.lines[row];
        if self.col > line.len() && pasted.iter().any(|p| !p.is_empty()) {
            line.resize(self.col, b' ');
        }
        let tail = line.split_off(self.col.min(line.len()));
        let head = std::mem::take(line);
        let mut out = Wrapped::default();
        for (i, piece) in pasted.iter().enumerate() {
            let piece_tail: &[u8] = if i == last { &tail } else { &[] };
            let apart = i == 0
                && (paste_apart(piece, &head, piece_tail)
                    || !piece.is_empty() && legacy_full_link(&head));
            if apart {
                if !head.is_empty() {
                    out.push(0, &head, None)?;
                    if legacy_full_link(&head) {
                        out.push(0, &[], None)?;
                    }
                }
                out.append(piece, (i == last).then_some(piece.len()), true)?;
                if i == last && !tail.is_empty() {
                    if out.lines.last().is_some_and(|line| legacy_full_link(line)) {
                        out.push(0, &[], None)?;
                    }
                    out.push(0, &tail, None)?;
                }
            } else {
                let mut text = if i == 0 { head.clone() } else { Vec::new() };
                text.extend_from_slice(piece);
                // The cursor's place: behind the last piece.
                let mark = (i == last).then_some(text.len());
                if i == last {
                    text.extend_from_slice(&tail);
                }
                // Only a line that got pasted text is cut at the margin.
                if piece.is_empty() {
                    out.push(0, &text, mark)?;
                } else {
                    out.append(&text, mark, true)?;
                }
            }
            if i < last && out.lines.last().is_some_and(|line| legacy_full_link(line)) {
                out.push(0, &[], None)?;
            }
        }
        let (at, col) = out.place.expect("pasted cursor");
        (self.row, self.col) = (row + at, col);
        let out = out.lines;
        // A previous position on a later line moves down with its line.
        if self.previous.0 > row {
            self.previous.0 += out.len() - 1;
        }
        self.lines.splice(row..=row, out);
        self.left = 0;
        Ok(())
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
            return;
        }
        if self.col == 0 {
            if self.row > 0 {
                let line = self.lines.remove(self.row);
                self.line_out(self.row, true);
                self.row -= 1;
                self.col = self.lines[self.row].len();
                self.lines[self.row].extend(line);
            }
            return;
        }
        let pos = self.col;
        let line = self.lines[self.row].clone();
        let conceal = self.conceal(self.row);
        let links = url::urls(&[&line]);
        // Before the closing bracket with only one label character left:
        // remove the whole label syntax, leaving the URL as it was.
        if let Some(link) = links.iter().find(|u| {
            u.label
                .as_ref()
                .is_some_and(|label| label.at.1.end == pos + 1 && label.text.chars().count() == 1)
        }) {
            let start = link.label.as_ref().unwrap().at.1.start;
            let end = link.parts[0].1.start;
            self.delete_from(start, end);
            self.col = start;
            return;
        }
        // Just after `[` or after the concealed URL: keep the link, act on
        // the visible character before its label.
        if let Some(label) = links.iter().find_map(|u| {
            let label = u.label.as_ref()?;
            (u.parts.len() == 1 && (u.parts[0].1.end == pos || label.at.1.start + 1 == pos))
                .then_some(label)
        }) {
            let open = label.at.1.start;
            let mut at = open.saturating_sub(1);
            if open > 0 && line.get(at).is_some_and(u8::is_ascii_whitespace) {
                if at > 0 && !line[at - 1].is_ascii_whitespace() {
                    at -= 1;
                } else if at == 0 {
                    return;
                }
            }
            if open > 0 && !conceal.is_hidden(at) {
                self.delete_from(at, at + 1);
                self.col = pos.saturating_sub(1);
            }
            return;
        }
        let from = pos - 1;
        if conceal.is_hidden(from) {
            return;
        }
        self.delete_from(from, pos);
        self.col = from;
    }

    /// `del`. At the end of a line or beyond it the next line joins this one at
    /// the cursor, the gap filled with spaces.
    fn delete(&mut self) {
        let len = self.lines[self.row].len();
        if self.col >= len {
            self.join_next();
            return;
        }
        let pos = self.col;
        let line = self.lines[self.row].clone();
        let conceal = self.conceal(self.row);
        let links = url::urls(&[&line]);
        if let Some(link) = links.iter().find(|u| {
            u.label.as_ref().is_some_and(|label| {
                u.parts.len() == 1 && (label.at.1.start == pos || label.at.1.end - 1 == pos)
            })
        }) {
            // Before `[` or before `]`: keep the link, remove the visible
            // character after its URL.
            let end = link.parts[0].1.end;
            if end < len {
                let at = if line[end].is_ascii_whitespace()
                    && line.get(end + 1).is_some_and(|b| !b.is_ascii_whitespace())
                {
                    end + 1
                } else {
                    end
                };
                self.delete_from(at, at + 1);
            }
            return;
        }
        if let Some(link) = links.iter().find(|u| {
            u.label
                .as_ref()
                .is_some_and(|label| label.at.1.start + 1 == pos && label.text.chars().count() == 1)
        }) {
            let start = link.label.as_ref().unwrap().at.1.start;
            let end = link.parts[0].1.start;
            self.delete_from(start, end);
            self.col = start;
            return;
        }
        if conceal.is_hidden(pos) {
            return;
        }
        self.delete_from(pos, pos + 1);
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

    /// *Delete Word*. On a space: the spaces from the cursor on. On anything else: that
    /// character, the letters and digits right after it, and the spaces that
    /// follow (in a headline only one of them goes). At the end of a line or
    /// beyond it the next line joins this one.
    /// Delete the visible word after a link, keeping the space that separates
    /// it from the link's URL.
    fn delete_word_after_link(&mut self, end: usize) {
        let line = &self.lines[self.row];
        let mut start = end;
        while start < line.len() && line[start] == b' ' {
            start += 1;
        }
        if start < line.len() {
            let mut to = start + 1;
            if line[start] != b' ' {
                while to < line.len() && line[to].is_ascii_alphanumeric() {
                    to += 1;
                }
                if to < line.len() && line[to] == b' ' {
                    to += 1;
                }
            }
            self.delete_from(start, to);
        } else if end < line.len() {
            // Only trailing spaces after the link: safe to remove them.
            self.delete_from(end, line.len());
        }
    }

    /// Delete the visible word before a link without taking the whitespace
    /// that makes its label a label.
    fn delete_word_before_link(&mut self, open: usize) {
        let line = self.lines[self.row].clone();
        let mut word_end = open;
        while word_end > 0 && line[word_end - 1].is_ascii_whitespace() {
            word_end -= 1;
        }
        if word_end == 0 {
            return;
        }
        let start = crate::word::previous(&line, word_end).unwrap_or(0);
        if start >= word_end {
            return;
        }
        let removed = word_end - start;
        let cursor = self.col;
        self.delete_from(start, word_end);
        self.col = if cursor >= word_end {
            cursor - removed
        } else {
            start
        };
    }

    /// *Delete Word*. On a space: the spaces from the cursor on. On anything else: that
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
        let conceal = self.conceal(self.row);
        if let Some(end) = url::urls(&[line]).into_iter().find_map(|u| {
            if u.parts.len() != 1 {
                return None;
            }
            let label = u.label?;
            (label.at.1.start == pos || label.at.1.end - 1 == pos || u.parts[0].1.end == pos)
                .then_some(u.parts[0].1.end)
        }) {
            self.delete_word_after_link(end);
            return;
        }
        if conceal.is_hidden(pos) {
            return;
        }
        let mut end = pos + 1;
        if line[pos] != b' ' {
            while end < line.len() && line[end].is_ascii_alphanumeric() {
                end += 1;
            }
        }
        while end < line.len() && line[end] == b' ' {
            end += 1;
        }
        if conceal.is_hidden(end.saturating_sub(1)) {
            return;
        }
        self.delete_from(pos, end);
    }
}

/// Whether a pasted URL or labeled link would run into neighboring text and
/// needs a line of its own.
fn paste_apart(piece: &[u8], head: &[u8], tail: &[u8]) -> bool {
    let links = url::urls(&[piece]);
    if links.is_empty() {
        return false;
    }
    let starts = links.iter().any(|url| {
        url.parts[0].1.start == 0
            || url
                .label
                .as_ref()
                .is_some_and(|label| label.at.0 == 0 && label.at.1.start == 0)
    });
    let ends = links.iter().any(|url| {
        url.parts
            .last()
            .is_some_and(|(row, cols)| *row + 1 == 1 && cols.end == piece.len())
    });
    (!head.is_empty() && starts && !head.last().is_some_and(u8::is_ascii_whitespace))
        || (!tail.is_empty() && ends && !tail.first().is_some_and(u8::is_ascii_whitespace))
}

/// A line that looks like a piece of an old 248-byte cut URL and would be
/// joined to the line after it.
fn legacy_full_link(line: &[u8]) -> bool {
    line.len() == url::LEGACY_CUT_LINE
        && url::urls(&[line])
            .last()
            .and_then(|url| url.parts.last())
            .is_some_and(|(row, cols)| *row == 0 && cols.end == line.len())
}

fn owned_lines(text: &[u8]) -> Vec<Vec<u8>> {
    lines_of(text).into_iter().map(<[u8]>::to_vec).collect()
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

/// Collect only emitted rows. Wrapping a paste can exceed the note limit
/// even when the original bytes fit because it repeats indentation.
#[derive(Default)]
struct Wrapped {
    lines: Vec<Vec<u8>>,
    size: usize,
    place: Option<(usize, usize)>,
}
impl Wrapped {
    fn push(&mut self, indent: usize, body: &[u8], mark: Option<usize>) -> Result<(), Step> {
        let len = indent + body.len();
        self.size += len
            + if self.lines.is_empty() {
                0
            } else {
                LINE_END.len()
            };
        if self.size > MAX_NOTE_BYTES {
            return Err(Step::NoteFull);
        }
        if let Some(col) = mark {
            self.place = Some((self.lines.len(), col.min(len)));
        }
        let mut row = Vec::with_capacity(len);
        row.resize(indent, b' ');
        row.extend_from_slice(body);
        self.lines.push(row);
        Ok(())
    }

    fn append(&mut self, text: &[u8], mut mark: Option<usize>, paste: bool) -> Result<(), Step> {
        let indent = text.iter().take_while(|&&b| b == b' ').count();
        let mut body = &text[indent..];
        let width = MARGIN.saturating_sub(indent);
        while body.len() > width {
            // A labeled link stays together: no break inside `[label]` or
            // between its closing bracket and URL.
            let links = if body.contains(&b'[') {
                url::urls(&[body])
            } else {
                Vec::new()
            };
            let protected = |at: usize| {
                links.iter().any(|link| {
                    let Some(label) = &link.label else {
                        return false;
                    };
                    let (row, cols) = &label.at;
                    if *row != 0 {
                        return false;
                    }
                    if cols.contains(&at) {
                        return true;
                    }
                    link.parts.first().is_some_and(|(target_row, target)| {
                        *target_row == 0 && at >= cols.end && at < target.start
                    })
                })
            };
            let space = |&i: &usize| body[i] == b' ' && !protected(i);
            let Some(at) = (1..=width)
                .rev()
                .find(space)
                .or_else(|| (width + 1..body.len()).find(space))
            else {
                break;
            };
            let rest = &body[at..];
            let after = at + rest.iter().take_while(|&&b| b == b' ').count();
            if paste && after == body.len() {
                body = &body[..at];
                while body.last() == Some(&b' ') {
                    body = &body[..body.len() - 1];
                }
                break;
            }
            self.push(indent, &body[..at], mark.filter(|&pos| pos <= indent + at))?;
            mark = mark
                .filter(|&pos| pos > indent + at)
                .map(|pos| indent + pos.saturating_sub(indent + after));
            body = &body[after..];
        }
        self.push(indent, body, mark)
    }
}

/// A line without text ends a paragraph.
fn is_blank(line: &[u8]) -> bool {
    line.iter().all(|&b| b == b' ')
}

/// A line has lost its last characters, `gone`. If there was anything but spaces
/// among them, the spaces the line now ends in go as well; if only spaces were
/// deleted, those before them stay.
fn end_after_delete<'a>(line: &mut Vec<u8>, gone: impl IntoIterator<Item = &'a u8>) {
    if gone.into_iter().any(|&b| b != b' ') {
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
    use crate::command::{Form, Keymap, View};
    use crate::key::{Base, Key};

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
                let input = Keymap::defaults().resolve(View::Note, Form::NoArg, first.take(), key);
                note.end_typing();
                let step = match input {
                    Input::Prefix(_) => {
                        first = Some(key);
                        Step::Done
                    }
                    Input::Unknown | Input::Ignore => Step::Done,
                    _ => note.edit(input, false),
                };
                steps.push(step);
            }
        }
        steps
    }

    fn text(note: &Note) -> String {
        String::from_utf8(note.bytes().unwrap_or_default()).unwrap()
    }

    #[test]
    fn a_selection_trims_only_spaces_exposed_by_deleting_text_at_the_end() {
        for (before, range, after) in [
            ("a   ", (0, 2)..(0, 4), "a "),
            ("a  x!", (0, 3)..(0, 4), "a  !"),
            ("a  x\r\ny", (0, 3)..(1, 1), "a"),
            ("a  x\r\ny!", (0, 3)..(1, 1), "a  !"),
            ("a  \r\n", (0, 3)..(1, 0), "a  "),
        ] {
            let mut n = note(before.as_bytes());
            assert_eq!(n.paste_text(&[vec![]], Some(range)), Step::Done);
            assert_eq!(text(&n), after, "{before:?}");
            keys(&mut n, "a-bksp");
            assert_eq!(text(&n), before);
        }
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

    /// A new note line can grow past 248 characters, wrapped only at the
    /// margin, while the note keeps to its byte limit; a key that would go
    /// beyond the note is refused and changes nothing.
    #[test]
    fn what_a_note_holds() {
        // An unbroken line grows past 248 characters up to the note's limit.
        let mut line = note(b"");
        let long = "x".repeat(300);
        assert_eq!(
            keys(&mut line, &format!("text:{long}")),
            vec![Step::Done; 300]
        );
        assert_eq!(text(&line), long);
        assert_eq!(line.line_and_col(), (1, 301));
        // The cursor may stand beyond a shorter line's end, up to the note's
        // byte limit, and typing pads with spaces.
        let mut short = note(b"x");
        short.go_to(0, 10);
        assert_eq!(short.line_and_col(), (1, 11));
        keys(&mut short, "text:y");
        assert_eq!(text(&short), format!("x{}y", " ".repeat(9)));
        let mut wide = note(b"");
        wide.go_to(0, MAX_NOTE_BYTES + 5);
        assert_eq!(wide.line_and_col(), (1, MAX_NOTE_BYTES + 1));

        // A note of MAX_NOTE_BYTES - 2 bytes takes two more characters, and
        // then no more; two characters fewer make room for a new line.
        let mut big = note(&vec![b'z'; MAX_NOTE_BYTES - 2]);
        assert_eq!(keys(&mut big, "text:ab"), [Step::Done, Step::Done]);
        assert_eq!(
            keys(&mut big, "text:c enter"),
            [Step::NoteFull, Step::NoteFull]
        );
        assert_eq!(text(&big).len(), MAX_NOTE_BYTES);
        assert_eq!(big.line_and_col(), (1, 3));
        assert_eq!(
            keys(&mut big, "bksp bksp enter"),
            [Step::Done, Step::Done, Step::Done]
        );
        assert_eq!(text(&big).len(), MAX_NOTE_BYTES);
        assert_eq!(big.line_and_col(), (2, 1));
    }

    #[test]
    fn bounded_wrapping_and_rollback() {
        let mut wrapped = Wrapped::default();
        wrapped.append(&b"a ".repeat(10_000), None, true).unwrap();
        assert!(wrapped.lines.iter().map(Vec::capacity).sum::<usize>() <= 20_000);
        let mut n = note(b"keep");
        let before = n.clone();
        assert_eq!(n.paste(&[b"a ".repeat(80_000)]), Step::NoteFull);
        assert_eq!(n, before);
        assert_eq!(n.history.count(), 0);
    }

    #[test]
    fn a_legacy_full_line_stays_apart_from_a_pasted_line() {
        let full = format!("https://{}", "x".repeat(240));
        let other = "https://other.example";
        let mut n = note(b"");
        assert_eq!(
            n.paste_terminal(&[full.as_bytes().to_vec(), other.as_bytes().to_vec()]),
            Step::Done
        );
        let urls = n.urls();
        assert_eq!(
            urls.iter().map(|url| url.text.as_str()).collect::<Vec<_>>(),
            [full.as_str(), other]
        );
        // Appending to a line that is already a legacy full URL separates it.
        let mut n = note(full.as_bytes());
        keys(&mut n, "end");
        assert_eq!(n.paste_terminal(&[b"more text".to_vec()]), Step::Done);
        assert_eq!(n.urls()[0].text, full);
    }

    #[test]
    fn long_urls_stay_on_one_line_and_keep_both_neighbors() {
        for width in [248, 300, 496] {
            let link = format!("https://{}", "a".repeat(width - 8));
            let mut n = note(b"");
            assert_eq!(n.paste_terminal(&[link.as_bytes().to_vec()]), Step::Done);
            assert_eq!(n.lines, [link.as_bytes().to_vec()]);
            assert_eq!(n.urls()[0].text, link);
            assert_eq!(n.line_and_col(), (1, link.len() + 1));
            let mut end = note(b"tail");
            assert_eq!(end.paste_at_end(&pasted(&link)), (Step::Done, 1));
            assert_eq!(text(&end), format!("tail\r\n{link}"));
            assert_eq!(end.urls()[0].text, link);
        }
    }

    #[test]
    fn both_clipboards_protect_links_and_preserve_neighboring_text() {
        let short = format!("https://{}", "a".repeat(60));
        let mut n = note(b"See tail");
        assert_eq!(
            n.paste_text(&pasted(&short), Some((0, 4)..(0, 8))),
            Step::Done
        );
        assert_eq!(text(&n), format!("See {short}"));
        assert_eq!(n.urls()[0].text, short);

        let long = format!("https://{}", "a".repeat(300));
        let mut n = note(b"");
        let prose = "two ".repeat(100);
        assert_eq!(
            n.paste_terminal(&pasted(&format!("{long}\n{prose}"))),
            Step::Done
        );
        assert_eq!(n.urls()[0].text, long);
        assert_eq!(n.lines[0], long.as_bytes());
        assert!(n.lines[1..].iter().all(|l| l.len() <= MARGIN));
        assert_eq!(
            n.lines[1..]
                .iter()
                .flatten()
                .filter(|&&b| b == b'w')
                .count(),
            100
        );

        // A labeled link stays together when prose is wrapped at the margin.
        let label = format!("[{}]", "l".repeat(20));
        let url = format!("https://a.example/{}", "x".repeat(220));
        let mut n = note(b"");
        assert_eq!(
            n.paste_terminal(&pasted(&format!("{label} {url} next word"))),
            Step::Done
        );
        assert_eq!(text(&n), format!("{label} {url}\r\nnext word"));
        let links = n.urls();
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].label.as_ref().map(|l| l.text.as_str()),
            Some("l".repeat(20).as_str())
        );
        assert_eq!(links[0].text, url);
    }

    #[test]
    fn oversized_link_rollback_preserves_virtual_columns() {
        let mut n = note(b"");
        keys(&mut n, "right right right");
        let long = format!("https://{}", "a".repeat(MAX_NOTE_BYTES));
        assert_eq!(
            n.paste_terminal(&[long.as_bytes().to_vec()]),
            Step::NoteFull
        );
        assert_eq!(n.line_and_col(), (1, 4));
        assert!(!n.changed());
    }

    #[test]
    fn manually_repeating_a_replacement_preserves_later_redo() {
        for (start, to, manual, result) in
            [("x", "xy", "end y", "xyz"), ("xx", "", "home del", "zx")]
        {
            let mut n = note(start.as_bytes());
            let matcher = Matcher {
                what: b"x",
                options: &Default::default(),
            };
            assert_eq!(
                n.replace((0, 0), matcher, to.as_bytes(), false),
                (Step::Done, 1)
            );
            keys(&mut n, "z a-bksp a-bksp");
            keys(&mut n, manual);
            assert_eq!(keys(&mut n, "as-bksp"), [Step::Done]);
            assert_eq!(n.lines[0], result.as_bytes());
        }
    }

    #[test]
    fn imported_long_lines_grow_and_shrink_up_to_the_note_limit() {
        let mut split = note(&[b'q'; 300]);
        keys(&mut split, "end left enter");
        assert_eq!(split.lines[0].len(), 299);
        assert_eq!(split.lines[1], b"q");
        let mut long = note(&[b'x'; 256]);
        assert_eq!(
            long.paste_text(&pasted("z"), Some((0, 0)..(0, 2))),
            Step::Done
        );
        assert_eq!(long.lines[0].len(), 255);
        keys(&mut long, "end");
        assert_eq!(long.paste_text(&pasted("\n"), None), Step::Done);
        assert_eq!(long.lines[0].len(), 255);
        let add = "y".repeat(100);
        assert_eq!(long.paste_terminal(&[add.as_bytes().to_vec()]), Step::Done);
        assert_eq!(long.lines[1].len(), 100);
        // A line at the note's limit can shrink but not grow.
        let mut full = note(&[b'x'; MAX_NOTE_BYTES]);
        let options = Default::default();
        assert_eq!(
            full.replace(
                (0, 0),
                Matcher {
                    what: b"x",
                    options: &options,
                },
                b"xx",
                false
            ),
            (Step::NoteFull, 0)
        );
        assert_eq!(full.lines[0].len(), MAX_NOTE_BYTES);
        assert_eq!(
            full.replace(
                (0, 0),
                Matcher {
                    what: b"x",
                    options: &options,
                },
                b"",
                false
            ),
            (Step::Done, 1)
        );
        assert_eq!(full.lines[0].len(), MAX_NOTE_BYTES - 1);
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
            lines.spans(|_| false).links,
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
            wide.spans(|_| false).links,
            [vec![], vec![11usize.saturating_sub(shift)..69 - shift]]
        );
    }

    /// A pasted URL longer than a line stays on one line and is read as one;
    /// one `a-bksp` takes it back.
    #[test]
    fn a_long_url_stays_on_one_line() {
        let long = format!("https://a.example/{}", "x".repeat(500));
        let mut lines = note(b"");
        assert_eq!(
            lines.paste_terminal(&[long.as_bytes().to_vec()]),
            Step::Done
        );
        assert_eq!(lines.lines(), &[long.as_bytes().to_vec()]);
        assert_eq!(lines.urls().len(), 1);
        assert_eq!(lines.urls()[0].text, long);
        assert_eq!(lines.line_and_col(), (1, long.len() + 1));
        assert_eq!(keys(&mut lines, "a-bksp"), [Step::Done]);
        assert_eq!(text(&lines), "");

        // In the middle of a line it goes on a line of its own, so neither
        // neighbor runs into the address.
        let mut lines = note(b"before after");
        keys(&mut lines, "c-f");
        assert_eq!(
            lines.paste_terminal(&[long.as_bytes().to_vec()]),
            Step::Done
        );
        assert_eq!(text(&lines), format!("before \r\n{long}\r\nafter"));
        assert_eq!(lines.urls()[0].text, long);
        // At a line's start it goes before the line, at its end after it.
        let mut lines = note(b"text");
        assert_eq!(
            lines.paste_terminal(&[long.as_bytes().to_vec()]),
            Step::Done
        );
        assert_eq!(text(&lines), format!("{long}\r\ntext"));
        assert_eq!(lines.urls()[0].text, long);
        let mut lines = note(b"text");
        keys(&mut lines, "end");
        assert_eq!(
            lines.paste_terminal(&[long.as_bytes().to_vec()]),
            Step::Done
        );
        assert_eq!(text(&lines), format!("text\r\n{long}"));
        assert_eq!(lines.urls()[0].text, long);
    }

    #[test]
    fn a_long_labelled_link_keeps_the_label_with_its_url() {
        let url = format!("https://a.example/{}", "x".repeat(300));
        let mut lines = note(b"");
        assert_eq!(
            lines.paste_terminal(&pasted(&format!("[long] {url}"))),
            Step::Done
        );
        assert_eq!(text(&lines), format!("[long] {url}"));
        let links = lines.urls();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].text, url);
        assert_eq!(
            links[0].label.as_ref().map(|label| label.text.as_str()),
            Some("long")
        );

        let label = format!("[{}]", "l".repeat(20));
        let url = format!("https://a.example/{}", "x".repeat(220));
        let mut lines = note(b"");
        assert_eq!(
            lines.paste_terminal(&pasted(&format!("{label} {url}"))),
            Step::Done
        );
        assert_eq!(text(&lines), format!("{label} {url}"));
        let links = lines.urls();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].text, url);
        assert_eq!(
            links[0].label.as_ref().map(|label| label.text.as_str()),
            Some("l".repeat(20).as_str())
        );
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
        // More than the note holds: nothing.
        let mut big = note(&vec![b'z'; MAX_NOTE_BYTES - 2]);
        assert_eq!(big.paste_at_end(&pasted("abc")).0, Step::NoteFull);
        assert_eq!(text(&big).len(), MAX_NOTE_BYTES - 2);
        assert!(!big.changed());
        // A word past 248 characters goes in whole.
        let mut roomy = note(b"");
        assert_eq!(
            roomy.paste_at_end(&pasted(&"w".repeat(249))),
            (Step::Done, 1)
        );
        assert_eq!(text(&roomy), "w".repeat(249));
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
        const KEYS: [&str; 49] = [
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
            "down",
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
            "c-bksp",
            "c-del",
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
                }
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
                    note.col <= MAX_NOTE_BYTES,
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
                assert!(longest <= MAX_NOTE_BYTES, "a line too long after {said}");
                assert!(
                    note.size() <= MAX_NOTE_BYTES,
                    "it grew too fast after {said}"
                );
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
