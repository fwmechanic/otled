//! Text arguments for editor commands and the session clipboard.

use super::{
    line_bytes, screen_char, split_lines, Base, Direction, Editor, Field, FindTerm, Key, NotPasted,
    Outcome, Pasted, Place, Step,
};
use crate::command::{Command, Form};
use crate::search::{Matcher, RegexTerm};
use crate::url;
use std::ops::Range;

/// k_edit reverses the order of two or three words and their separators.
/// Anything else reverses character by character, one CP437 byte per cell.
fn reversed(text: &[u8]) -> Vec<u8> {
    let word = crate::search::in_word;
    let runs = text.chunk_by(|a, b| word(*a) == word(*b));
    if text.first().is_some_and(|b| word(*b)) && matches!(runs.clone().count(), 3 | 5) {
        runs.rev().flatten().copied().collect()
    } else {
        text.iter().rev().copied().collect()
    }
}

pub(super) struct Argument {
    anchor: Option<Place>,
    literal: Option<Field>,
    count: u8,
}

enum Replacement<'a> {
    Delete,
    Clipboard,
    Reviewed(&'a [Vec<u8>]),
}

impl Editor {
    pub fn argument_form(&self) -> Form {
        match &self.argument {
            None => Form::NoArg,
            Some(arg) if arg.count == 3 => Form::NullArg3,
            Some(arg) if arg.literal.is_some() => Form::TextArg,
            Some(_) => match self.argument_selection() {
                None => Form::NullArg,
                Some(range) if range.start.note == range.end.note => Form::BoxArg,
                Some(_) => Form::StreamArg,
            },
        }
    }

    pub(super) fn invalid_argument(command: Command, form: Form) -> Outcome {
        use Command::*;
        match (command, form) {
            (FindForward | FindBackward, Form::StreamArg) => Outcome::MultilineSearch,
            (OpenTarget | OpenOutline, Form::StreamArg) => Outcome::MultilineArgument,
            (Reverse, Form::StreamArg) => Outcome::MultilineReverse,
            (LastText, Form::StreamArg) => Outcome::MultilineField,
            (Copy | Cut | Export | DeleteChar, Form::NullArg | Form::TextArg) => {
                Outcome::NeedSelection
            }
            _ => Outcome::BadArgument,
        }
    }

    pub fn argument_active(&self) -> bool {
        self.argument.is_some()
    }

    pub fn argument_field(&self) -> Option<&Field> {
        self.argument.as_ref()?.literal.as_ref()
    }

    pub fn argument_regex(&self) -> bool {
        self.argument_count() == 2
    }

    pub fn argument_count(&self) -> u8 {
        self.argument.as_ref().map_or(0, |arg| arg.count)
    }

    pub(super) fn argument_selection(&self) -> Option<Range<Place>> {
        let argument = self.argument.as_ref()?;
        let cursor = self.argument_place()?;
        let anchor = argument.anchor?;
        (argument.literal.is_none()
            && (anchor.head, anchor.note.is_some()) == (cursor.head, cursor.note.is_some())
            && anchor != cursor)
            .then(|| anchor.min(cursor)..anchor.max(cursor))
    }

    /// The rows and columns that show the selection in the open note.
    pub fn note_selection(&self) -> Vec<(usize, Range<usize>)> {
        let Some((note, range)) = self.note.as_ref().zip(self.argument_selection()) else {
            return Vec::new();
        };
        let (Some(first), Some(last)) = (range.start.note, range.end.note) else {
            return Vec::new();
        };
        (first..=last)
            .filter_map(|row| {
                let start = if row == first { range.start.at } else { 0 };
                // Include the cell after the last character for a selected line break.
                let end = if row == last {
                    range.end.at
                } else {
                    note.lines()[row].len() + 1
                };
                note.window_cells(row, start..end)
            })
            .collect()
    }

    /// Ctrl+V. Convert the entire import before replacing the session clipboard.
    pub fn import_clipboard(&mut self, text: &str) -> Result<Pasted, NotPasted> {
        // A final line ending terminates the last line. Keep interior blanks.
        let mut lines = split_lines(text);
        if lines.last() == Some(&"") {
            lines.pop();
        }
        if lines.is_empty() || lines == [""] {
            return Ok(Pasted::Nothing);
        }
        self.text_clipboard = lines
            .into_iter()
            .map(|line| line_bytes(line, 0))
            .collect::<Result<_, _>>()?;
        Ok(Pasted::Imported)
    }

    /// Alt+Y, like Alt+D with the desktop's first line in place of lasttext.
    /// Start the argument only after the clipboard read succeeded.
    pub fn clip_text(&mut self, line: &str) -> Result<(), NotPasted> {
        let text = line_bytes(line, 0)?;
        self.begin_argument(false);
        *self.argument_literal() = Field::with(text);
        Ok(())
    }

    pub(super) fn finish_argument(&mut self) {
        let Some(arg) = self.argument.take() else {
            return;
        };
        if let Some(field) = arg.literal {
            self.last_text = field.text;
        }
        // Selection moves the document cursor. Wait until the command has
        // captured the original text before expanding a date it left.
        if let Some(anchor) = arg.anchor.filter(|place| place.note.is_none()) {
            if let Some(word) = self
                .word_at(anchor.at)
                .filter(|w| Some(*w) != self.word_here())
            {
                self.date_step(word, Some(anchor.at));
            }
        }
    }

    pub(super) fn insert_in_argument(&mut self) -> Outcome {
        match self.text_clipboard.as_slice() {
            [] => Outcome::EmptyClipboard,
            [line] => {
                let line = line.clone();
                self.argument_literal().insert(&line);
                Outcome::Done
            }
            _ => Outcome::MultilineField,
        }
    }

    pub(super) fn export_clipboard(&self) -> Outcome {
        Self::export(&self.text_clipboard)
    }

    pub(super) fn delete_selection(&mut self, cut: bool) -> Outcome {
        let Some(range) = self.argument_selection() else {
            return Outcome::NeedSelection;
        };
        let removed = cut.then(|| self.selected_text(range));
        let outcome = self.replace_selection(Replacement::Delete);
        if outcome == Outcome::Done {
            if let Some(removed) = removed {
                self.text_clipboard = removed;
                return Outcome::CutText;
            }
        }
        outcome
    }

    pub(super) fn begin_argument(&mut self, recall: bool) -> Outcome {
        let selection = self.argument_selection();
        if recall {
            if let Some(range) = selection {
                let bytes = self.argument_line(range.start)[range.start.at..range.end.at].to_vec();
                // Editing the selection keeps the anchor and the Arg count.
                *self.argument_literal() = Field::with(bytes);
                return Outcome::Done;
            }
            if self.argument_field().is_some() {
                return Outcome::BadArgument;
            }
        }
        let count = self.argument_count() + 1;
        if count == 3 && (recall || selection.is_some() || self.argument_field().is_some()) {
            return Outcome::BadArgument;
        }
        if let Some(arg) = &mut self.argument {
            arg.count = count;
            if count == 3 {
                arg.anchor = None;
            }
            if recall {
                arg.literal = Some(Field::with(self.last_text.clone()));
            }
        } else {
            self.argument = Some(Argument {
                anchor: self.argument_place(),
                literal: recall.then(|| Field::with(self.last_text.clone())),
                count,
            });
        }
        Outcome::Done
    }

    pub(super) fn edit_argument(&mut self, key: Key) -> Outcome {
        if self.argument_field().is_none() && !matches!(key.base, Base::Char(_) | Base::Keypad(_)) {
            return Outcome::BadArgument;
        }
        match key.base {
            Base::Left
            | Base::Right
            | Base::Home
            | Base::End
            | Base::Delete
            | Base::Char(_)
            | Base::Keypad(_)
            | Base::Backspace => self.argument_literal().key(key, usize::MAX),
            _ => Outcome::BadArgument,
        }
    }

    pub(super) fn copy_selection(&mut self, desktop: bool) -> Outcome {
        let Some(range) = self.argument_selection() else {
            return Outcome::NeedSelection;
        };
        let selected = self.selected_text(range);
        self.finish_argument();
        if desktop {
            Self::export(&selected)
        } else {
            self.text_clipboard = selected;
            Outcome::CopiedText
        }
    }

    pub(super) fn reverse(&mut self) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        let (start, end) = if let Some(range) = self.argument_selection() {
            (range.start, range.end.at)
        } else {
            let Some(at) = self.argument_place() else {
                return Outcome::Done;
            };
            (at, at.at + 2)
        };
        let Some(text) = self.argument_line(start).get(start.at..end) else {
            return Outcome::Done;
        };
        let replacement = reversed(text);
        // The original selection may have included a date word. Its old
        // positions no longer describe the text that is there now.
        self.argument = None;
        if let Some(note) = &mut self.note {
            note.overwrite(start.at, &replacement);
            self.sync_open_note(false);
        } else {
            self.change(|line| line[start.at..end].copy_from_slice(&replacement));
        }
        Outcome::Done
    }

    fn export(lines: &[Vec<u8>]) -> Outcome {
        if lines.is_empty() {
            return Outcome::EmptyClipboard;
        }
        Outcome::Export(Self::clipboard_text(lines))
    }

    fn clipboard_text(lines: &[Vec<u8>]) -> String {
        lines
            .iter()
            .map(|line| line.iter().copied().map(screen_char).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn argument_literal(&mut self) -> &mut Field {
        self.argument
            .as_mut()
            .expect("Arg is active")
            .literal
            .get_or_insert_with(|| Field::with(Vec::new()))
    }

    /// BOXSTR and TEXTARG supply the same bytes. Only the selection
    /// additionally supplies a starting position for directional search.
    fn explicit_text(&self) -> Option<(Option<Place>, &[u8])> {
        if let Some(range) = self.argument_selection() {
            debug_assert_eq!(range.start.note, range.end.note);
            let line = self.argument_line(range.start);
            Some((Some(range.start), &line[range.start.at..range.end.at]))
        } else {
            self.argument_field()
                .map(|field| (None, field.text.as_slice()))
        }
    }

    pub(super) fn follow_argument(&mut self, outline: bool) -> Outcome {
        let target = match self.explicit_text() {
            Some((_, bytes)) => Some(bytes.iter().copied().map(screen_char).collect()),
            None => self.target_at_cursor(outline),
        };
        // Only bare F2 may fall back to the note's links. A missing
        // operand in Arg is still an explicit (empty) target.
        let target = target.unwrap_or_default();
        let text = target.trim();
        let quoted = ['\'', '"']
            .into_iter()
            .find_map(|quote| text.strip_prefix(quote)?.strip_suffix(quote));
        let target = quoted.unwrap_or(text).to_owned();
        if outline && target.trim().is_empty() {
            // Leave Arg active so a filename can still be typed or canceled.
            return Outcome::NoOutlineName;
        }
        self.finish_argument();
        if outline {
            Outcome::OpenOutline(Some(target))
        } else {
            Outcome::OpenTarget(Some(target))
        }
    }

    /// NOARG can look anywhere inside a filename. Its existence is checked
    /// by the application only when the command runs.
    pub fn filename_at_cursor(&self) -> Option<String> {
        let at = self.argument_place()?;
        url::filename_at(self.argument_line(at), at.at)
    }

    /// NULLEOW reads the target starting at the cursor. Quotes can group
    /// a path that contains spaces.
    fn target_at_cursor(&self, outline: bool) -> Option<String> {
        let at = self.argument_place()?;
        let bytes = &self.argument_line(at)[at.at..];
        let tail: String = bytes.iter().copied().map(screen_char).collect();
        let tail = tail.trim_start();
        if let Some(quote @ ('\'' | '"')) = tail.chars().next() {
            if let Some((quoted, _)) = tail[1..].split_once(quote) {
                return Some(quoted.to_owned());
            }
        }
        // Ctrl+O reads from the cursor, including dots and path separators.
        // F2 also recognizes a URL anywhere under the cursor in an open note.
        if outline {
            return tail.split_whitespace().next().map(str::to_owned);
        }
        self.note
            .as_ref()
            .and_then(|note| note.url_at_cursor())
            .or_else(|| {
                crate::url::urls(&[bytes.trim_ascii_start()])
                    .into_iter()
                    .find(|url| url.parts[0].1.start == 0)
                    .map(|url| url.text)
            })
            .or_else(|| tail.split_whitespace().next().map(str::to_owned))
    }

    fn argument_place(&self) -> Option<Place> {
        let headline = self.current()?;
        let mut at = self.cursor_place();
        if at.note.is_none() {
            at.at = at.at.min(headline.text.len());
        }
        Some(at)
    }

    /// Keep the anchor fixed. Only character motion differs from ordinary
    /// motion: stop at actual text and cross line breaks inside a note.
    pub(super) fn move_argument(&mut self, command: Command) -> Outcome {
        let Some(at) = self.argument_place() else {
            return Outcome::Done;
        };
        if let Some(note) = self.note.as_mut() {
            note.move_selection(command);
            return Outcome::Done;
        }
        match command {
            Command::PreviousChar => {
                let conceal = self.conceal();
                let display = conceal.to_display(at.at).saturating_sub(1);
                self.set_pos(conceal.to_source(display));
            }
            Command::NextChar => {
                let conceal = self.conceal();
                let display = conceal.to_display(at.at) + 1;
                self.set_pos(conceal.to_source(display).min(self.text().len()));
            }
            _ => return self.run(command),
        }
        Outcome::Done
    }

    fn selected_text(&self, range: Range<Place>) -> Vec<Vec<u8>> {
        match self.note.as_ref().zip(range.start.note.zip(range.end.note)) {
            Some((note, (first, last))) => {
                // A long URL uses physical breaks in a stored note. Keep it
                // as one address for query review, copying and reinsertion.
                // All other selected line breaks are literal.
                let mut continues = vec![false; last - first + 1];
                if first != last {
                    for url in note.urls() {
                        let (row, cols) = &url.parts[0];
                        if (*row, cols.start) < (first, range.start.at) {
                            continue;
                        }
                        for (row, _) in url.parts.into_iter().skip(1) {
                            if row < last || (row == last && range.end.at > 0) {
                                continues[row - first] = true;
                            }
                        }
                    }
                }
                let mut lines = Vec::new();
                for row in first..=last {
                    let line = &note.lines()[row];
                    let start = if row == first { range.start.at } else { 0 };
                    let end = if row == last {
                        range.end.at
                    } else {
                        line.len()
                    };
                    if !continues[row - first] {
                        lines.push(Vec::new());
                    }
                    lines
                        .last_mut()
                        .unwrap()
                        .extend_from_slice(&line[start..end]);
                }
                lines
            }
            None => vec![self.text()[range.start.at..range.end.at].to_vec()],
        }
    }

    /// The hidden URL of a concealed link holding a place, if any.
    fn hidden_span_at(&self, place: Place) -> Option<Range<usize>> {
        let line = match place.note {
            Some(row) => self.note.as_ref()?.lines().get(row)?,
            None => self.lines.get(place.head)?.text.as_slice(),
        };
        url::Conceal::of(line, self.reveal).hidden_around(place.at)
    }

    pub(super) fn find_direction(&mut self, direction: Direction) -> Outcome {
        if self.current().is_none() {
            return Outcome::NoSearchText;
        }
        let mut source = self
            .search
            .resume
            .filter(|_| self.note.is_none())
            .unwrap_or_else(|| self.cursor_place());
        if self.argument.is_some() {
            let text = if let Some((start, text)) = self.explicit_text() {
                if let Some(start) = start {
                    source = start;
                }
                text.to_vec()
            } else if let Some((start, word)) = self.word_for_find() {
                source = start;
                word.to_vec()
            } else {
                return Outcome::NoSearchText;
            };
            if text.is_empty() {
                return Outcome::NoSearchText;
            }
            let term = if self.argument_regex() {
                match RegexTerm::new(&text, &self.search.options) {
                    Ok(term) => FindTerm::Regex(term),
                    Err(error) => return Outcome::InvalidRegex(error.to_string()),
                }
            } else {
                FindTerm::Literal(text)
            };
            self.search.last_find = Some(term);
            self.finish_argument();
            // Capture the original term before expanding a date. A typed
            // search starts at the cursor, which the expansion may move.
            if let Some(word) = self.word_here() {
                let at_cursor = source == self.cursor_place();
                self.date_step(word, None);
                if at_cursor {
                    source = self.cursor_place();
                }
            }
        }
        if let Some(FindTerm::Regex(term)) = &mut self.search.last_find {
            if let Err(error) = term.update_options(&self.search.options) {
                return Outcome::InvalidRegex(error.to_string());
            }
        }
        let Some(term) = &self.search.last_find else {
            return Outcome::NoSearchText;
        };
        let options = &self.search.options;
        let found = loop {
            let from = if direction == Direction::Forward {
                source.next()
            } else {
                source
            };
            let found = self.find_in(from, direction, None, |line, at| match term {
                FindTerm::Literal(what) => Matcher { what, options }.find(line, at, direction),
                FindTerm::Regex(term) => term.find(line, at, direction),
            });
            match found.and_then(|place| self.hidden_span_at(place).map(|range| (place, range))) {
                Some((place, range)) => {
                    // A match in a hidden URL is not shown and cannot be
                    // left by the same search: go past the whole link.
                    source = Place {
                        at: if direction == Direction::Forward {
                            range.end.saturating_sub(1)
                        } else {
                            range.start
                        },
                        ..place
                    };
                }
                None => break found,
            }
        };
        let (text, regex) = match term {
            FindTerm::Literal(what) => (crate::format::decode_bytes(what, "cp437"), false),
            FindTerm::Regex(term) => (term.pattern().to_owned(), true),
        };
        if let Some(place) = found {
            self.land(place);
        }
        Outcome::Find {
            direction,
            text,
            regex,
            found: found.is_some(),
        }
    }

    fn word_for_find(&self) -> Option<(Place, &[u8])> {
        let at = self.argument_place()?;
        let line = self.argument_line(at);
        let in_word = |&byte: &u8| crate::search::in_word(byte);
        let left = line[..at.at]
            .iter()
            .rev()
            .take_while(|byte| in_word(byte))
            .count();
        let right = line[at.at..]
            .iter()
            .take_while(|byte| in_word(byte))
            .count();
        let start = at.at - left;
        let end = at.at + right;
        (start < end).then_some((Place { at: start, ..at }, &line[start..end]))
    }

    fn argument_line(&self, at: Place) -> &[u8] {
        match self.note.as_ref().zip(at.note) {
            Some((note, row)) => &note.lines()[row],
            None => self.text(),
        }
    }

    pub(super) fn insert_clipboard(&mut self) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        if self.text_clipboard.is_empty() || self.current().is_none() {
            return Outcome::EmptyClipboard;
        }
        if self.text_clipboard.iter().any(|line| line.contains(&b'/')) {
            let text = Self::clipboard_text(&self.text_clipboard);
            if url::pasted_queries(&text).next().is_some() {
                return Outcome::ReviewPaste(text);
            }
        }
        self.replace_selection(Replacement::Clipboard)
    }

    /// Complete Insert after query review. Preserve the selection until the
    /// edit succeeds, and leave the original session clipboard untouched.
    pub fn insert_reviewed(&mut self, strip: &[Range<usize>]) -> Outcome {
        if strip.is_empty() {
            return self.one_step(|ed| ed.replace_selection(Replacement::Clipboard));
        }
        // Review uses UTF-8 offsets in clipboard_text. Keep the actual CP437
        // bytes, including controls that display as spaces, outside the queries.
        let mut lines = self.text_clipboard.clone();
        let mut queries = strip.iter().peekable();
        let mut bytes = 0;
        for (row, line) in lines.iter_mut().enumerate() {
            line.retain(|&b| {
                let at = bytes + row; // one newline per preceding line
                bytes += screen_char(b).len_utf8();
                while queries.peek().is_some_and(|q| q.end <= at) {
                    queries.next();
                }
                queries.peek().is_none_or(|q| at < q.start)
            });
        }
        self.one_step(|ed| ed.replace_selection(Replacement::Reviewed(&lines)))
    }

    fn note_range(&self) -> Option<Range<(usize, usize)>> {
        let range = self.argument_selection()?;
        Some((range.start.note?, range.start.at)..(range.end.note?, range.end.at))
    }

    fn replace_selection(&mut self, replacement: Replacement<'_>) -> Outcome {
        let selection = self.argument_selection();
        if self.read_only {
            return Outcome::ReadOnly;
        }
        if self.current().is_none()
            || (!matches!(replacement, Replacement::Delete) && self.text_clipboard.is_empty())
        {
            return Outcome::EmptyClipboard;
        }
        let empty = [Vec::new()];
        let pasted = match &replacement {
            Replacement::Delete => &empty[..],
            Replacement::Clipboard => &self.text_clipboard,
            Replacement::Reviewed(lines) => *lines,
        };
        let range = self.note_range();
        if let Some(note) = &mut self.note {
            let result = note.paste_text(pasted, range);
            if result == Step::NoteFull {
                return Outcome::NoteFull;
            }
            self.sync_open_note(false);
            self.finish_argument();
            if matches!(replacement, Replacement::Delete) {
                return Outcome::Done;
            }
            return if result == Step::BeyondSkplus {
                Outcome::NoteBeyondSkplus
            } else {
                Outcome::PastedText
            };
        }
        let [part] = pasted else {
            return Outcome::MultilineInHeadline;
        };
        let pos = self.pos();
        let range = selection.map_or(pos..pos, |range| range.start.at..range.end.at);
        let len = self.text().len().max(range.end) - range.len() + part.len();
        if len > self.lines[self.cur].limit() {
            return Outcome::Full;
        }
        let part = part.clone();
        let behind = range.start + part.len();
        self.change(|text| {
            text.resize(text.len().max(range.end), b' ');
            text.splice(range, part);
        });
        self.set_pos(behind);
        // A cut or replacement edited the date itself. Its old positions
        // are invalid, and the replacement is a single undo step.
        self.argument = None;
        if matches!(replacement, Replacement::Delete) {
            Outcome::Done
        } else {
            Outcome::PastedText
        }
    }
}
