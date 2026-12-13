//! Text arguments for editor commands and the session clipboard.

use super::{
    line_bytes, screen_char, split_lines, Base, Direction, Editor, Field, FindTerm, Key, NotPasted,
    Outcome, Pasted, Place, Step,
};
use crate::format::MAX_TEXT_CHARS;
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
    Cut,
    Clipboard,
    Reviewed(&'a [Vec<u8>]),
    LongUrl(Vec<u8>),
}

impl Editor {
    pub(super) fn starts_argument(key: Key) -> bool {
        matches!(key.base, Base::F(10) | Base::KeypadCenter) && !(key.alt || key.ctrl || key.shift)
    }

    pub(super) fn plain_f2(key: Key) -> bool {
        key.base == Base::F(2) && !(key.alt || key.ctrl || key.shift)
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

    pub(super) fn recalls_argument(key: Key) -> bool {
        key.alt && !key.ctrl && !key.shift && key.base == Base::Char('d')
    }

    pub(super) fn opens_outline(key: Key) -> bool {
        key.ctrl && !key.alt && !key.shift && key.base == Base::Char('o')
    }

    pub(super) fn ctrl_s(key: Key) -> bool {
        key.ctrl && !key.alt && !key.shift && key.base == Base::Char('s')
    }

    fn null_argument(&self) -> bool {
        self.argument_count() == 1
            && self.argument_field().is_none()
            && self.argument_selection().is_none()
    }

    pub(super) fn desktop_key(key: Key) -> bool {
        !key.shift
            && match key.base {
                Base::Char('c' | 'v') => key.ctrl && !key.alt,
                Base::Char('y') => key.alt && !key.ctrl,
                _ => false,
            }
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

    pub(super) fn saving_argument(&self) -> bool {
        self.argument_count() == 3
    }

    fn finish_argument(&mut self) {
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

    // The third Arg is a save prefix. Double Arg selects regex for find
    // only. A literal has its own cursor and never edits the document.
    pub(super) fn argument_key(&mut self, key: Key) -> Option<Outcome> {
        let plain = !(key.ctrl || key.alt || key.shift);
        let start = Self::starts_argument(key);
        let recall = Self::recalls_argument(key);
        if !self.argument_active()
            && !start
            && !recall
            && !Self::desktop_key(key)
            && !Self::opens_outline(key)
            && !Self::ctrl_s(key)
            && !(plain && matches!(key.base, Base::F(2..=4) | Base::Insert))
        {
            return None;
        }
        if let Some(note) = &mut self.note {
            note.end_typing();
        }
        if plain && key.base == Base::Esc {
            self.finish_argument();
            return Some(Outcome::Done);
        }
        if self.argument_count() == 3 {
            if Self::plain_f2(key) {
                self.finish_argument();
                return Some(Outcome::Save);
            }
            return Some(Outcome::BadArgument);
        }
        if start || recall {
            return Some(self.begin_argument(recall));
        }
        let ctrl = key.ctrl && !key.alt && !key.shift;
        let alt = key.alt && !key.ctrl && !key.shift;
        let done = match key.base {
            Base::Char('s') if ctrl && self.null_argument() => {
                self.finish_argument();
                Outcome::Save
            }
            Base::Char('s') if ctrl => self.reverse(),
            Base::F(3) if plain => self.find_direction(Direction::Forward),
            Base::F(4) if plain => self.find_direction(Direction::Backward),
            Base::Char('o') if ctrl && !self.argument_active() => Outcome::OpenOutline(None),
            Base::Char('o') if ctrl => self.follow_argument(true),
            Base::F(2) if plain => self.follow_argument(false),
            Base::Char('u') if alt => self.follow_argument(false),
            Base::Insert
                if plain && self.argument_active() && self.argument_selection().is_none() =>
            {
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
            Base::Insert if plain => self.insert_clipboard(),
            Base::Char('x') if ctrl => self.replace_selection(Replacement::Cut),
            Base::Char('c') if ctrl && !self.argument_active() => {
                Self::export(&self.text_clipboard)
            }
            Base::Char('c') if ctrl => self.copy_selection(true),
            Base::Char('v') if ctrl && !self.argument_active() => Outcome::Import,
            Base::Char('y')
                if alt
                    && self.argument_count() < 2
                    && self.argument_field().is_none()
                    && self.argument_selection().is_none() =>
            {
                Outcome::ClipText
            }
            Base::Char('c') if key.alt && key.shift && !key.ctrl => self.copy_selection(false),
            Base::Keypad('+') if plain && self.argument_field().is_none() => {
                self.copy_selection(false)
            }
            Base::Left | Base::Right if plain && self.argument_field().is_none() => {
                self.move_argument(key.base == Base::Right);
                Outcome::Done
            }
            _ if plain && self.argument_field().is_some() => self.edit_argument(key),
            Base::Char(_) | Base::Keypad(_) if plain && self.argument_selection().is_none() => {
                self.argument_literal().key(key, usize::MAX)
            }
            _ => Outcome::BadArgument,
        };
        Some(done)
    }

    fn begin_argument(&mut self, recall: bool) -> Outcome {
        let selection = self.argument_selection();
        if recall {
            if let Some(range) = selection {
                let parts = self.selected_text(range);
                let [line] = parts.as_slice() else {
                    return Outcome::MultilineField;
                };
                // Editing the selection keeps the anchor and the Arg count.
                *self.argument_literal() = Field::with(line.clone());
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

    fn edit_argument(&mut self, key: Key) -> Outcome {
        let field = self.argument_literal();
        match key.base {
            Base::Left => field.cursor = field.cursor.saturating_sub(1),
            Base::Right => field.cursor = (field.cursor + 1).min(field.text.len()),
            Base::Home => field.cursor = 0,
            Base::End => field.cursor = field.text.len(),
            Base::Delete => {
                if field.cursor < field.text.len() {
                    field.text.remove(field.cursor);
                }
            }
            Base::Char(_) | Base::Keypad(_) | Base::Backspace => return field.key(key, usize::MAX),
            _ => return Outcome::BadArgument,
        }
        Outcome::Done
    }

    fn copy_selection(&mut self, desktop: bool) -> Outcome {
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

    fn reverse(&mut self) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        let (start, end) = if let Some(range) = self.argument_selection() {
            if range.start.note != range.end.note {
                return Outcome::MultilineReverse;
            }
            (range.start, range.end.at)
        } else if self.argument_active() {
            return Outcome::BadArgument;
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
            if note.edited() {
                self.lines[self.cur].note = note.bytes();
                self.changed = true;
            }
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

    fn follow_argument(&mut self, outline: bool) -> Outcome {
        let target = if let Some(range) = self.argument_selection() {
            let lines = self.selected_text(range);
            let [line] = lines.as_slice() else {
                return Outcome::MultilineArgument;
            };
            Some(line.iter().copied().map(screen_char).collect())
        } else if let Some(field) = self.argument_field() {
            Some(field.text.iter().copied().map(screen_char).collect())
        } else {
            self.target_at_cursor(outline)
        };
        if outline && target.as_deref().is_none_or(|s| s.trim().is_empty()) {
            // Leave Arg active so a filename can still be typed or canceled.
            return Outcome::NoOutlineName;
        }
        self.finish_argument();
        let Some(target) = target else {
            return Outcome::Url;
        };
        let text = target.trim();
        let quoted = ['\'', '"']
            .into_iter()
            .find_map(|quote| text.strip_prefix(quote)?.strip_suffix(quote));
        let target = quoted.unwrap_or(text).to_owned();
        if outline {
            Outcome::OpenOutline(Some(target))
        } else {
            Outcome::Follow(target)
        }
    }

    /// With no explicit argument, read the target from the cursor. Quotes
    /// can group a path that contains spaces.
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
        // Only the link commands look behind the cursor for a URL.
        if outline {
            return tail.split_whitespace().next().map(str::to_owned);
        }
        self.url_at_cursor()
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

    fn move_argument(&mut self, right: bool) {
        let Some(at) = self.argument_place() else {
            return;
        };
        if let Some((note, row)) = self.note.as_mut().zip(at.note) {
            let lines = note.lines();
            let col = at.at;
            let (row, col) = match right {
                true if col < lines[row].len() => (row, col + 1),
                true if row + 1 < lines.len() => (row + 1, 0),
                false if col > 0 => (row, col - 1),
                false if row > 0 => (row - 1, lines[row - 1].len()),
                _ => (row, col),
            };
            note.go_to(row, col);
        } else {
            let pos = if right {
                (at.at + 1).min(self.text().len())
            } else {
                at.at.saturating_sub(1)
            };
            self.set_pos(pos);
            self.keep_last_column_clear();
        }
    }

    fn selected_text(&self, range: Range<Place>) -> Vec<Vec<u8>> {
        match self.note.as_ref().zip(range.start.note.zip(range.end.note)) {
            Some((note, (first, last))) => (first..=last)
                .map(|row| {
                    let line = &note.lines()[row];
                    let start = if row == first { range.start.at } else { 0 };
                    let end = if row == last {
                        range.end.at
                    } else {
                        line.len()
                    };
                    line[start..end].to_vec()
                })
                .collect(),
            None => vec![self.text()[range.start.at..range.end.at].to_vec()],
        }
    }

    fn find_direction(&mut self, direction: Direction) -> Outcome {
        if self.current().is_none() {
            return Outcome::NoSearchText;
        }
        let selected = self.argument_selection();
        let mut source = selected
            .as_ref()
            .map(|range| range.start)
            .or_else(|| self.search.resume.filter(|_| self.note.is_none()))
            .unwrap_or_else(|| self.cursor_place());
        if self.argument.is_some() {
            let text = if let Some(range) = selected {
                let parts = self.selected_text(range);
                let [part] = parts.as_slice() else {
                    return Outcome::MultilineSearch;
                };
                part.clone()
            } else if let Some(field) = self.argument_field() {
                field.text.clone()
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
        let source = if direction == Direction::Forward {
            source.next()
        } else {
            source
        };
        let options = &self.search.options;
        let found = self.find_in(source, direction, |line, at| match term {
            FindTerm::Literal(what) => Matcher { what, options }.find(line, at, direction),
            FindTerm::Regex(term) => term.find(line, at, direction),
        });
        let Some(found) = found else {
            return Outcome::NoMatch;
        };
        self.land(found);
        // Landing on a headline may have closed a note. The next find
        // starts at that headline. Esc inside a note sets up a resume.
        self.search.resume = None;
        self.keep_last_column_clear();
        Outcome::Done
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

    fn insert_clipboard(&mut self) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        if self.text_clipboard.is_empty() || self.current().is_none() {
            return Outcome::EmptyClipboard;
        }
        if self.text_clipboard.iter().any(|line| line.contains(&b'/')) {
            let text = Self::clipboard_text(&self.text_clipboard);
            if url::is_url(text.trim()) || url::pasted_queries(&text).next().is_some() {
                return Outcome::ReviewPaste(text);
            }
        }
        self.replace_selection(Replacement::Clipboard)
    }

    /// Complete Insert after query review. Preserve the selection until the
    /// edit succeeds, and leave the original session clipboard untouched.
    pub fn insert_reviewed(&mut self, text: &str, strip: &[Range<usize>]) -> Outcome {
        let url = text.trim();
        if self.note.is_some() && url::is_url(url) && url.chars().count() > super::MAX_LINE_CHARS {
            if let Ok(bytes) = line_bytes(url, 0) {
                return self.one_step(|ed| ed.replace_selection(Replacement::LongUrl(bytes)));
            }
        }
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

    fn replace_selection(&mut self, replacement: Replacement<'_>) -> Outcome {
        let selection = self.argument_selection();
        let removed = if matches!(replacement, Replacement::Cut) {
            let Some(range) = selection.clone() else {
                return Outcome::NeedSelection;
            };
            Some(self.selected_text(range))
        } else {
            None
        };
        if self.read_only {
            return Outcome::ReadOnly;
        }
        if self.current().is_none() || (removed.is_none() && self.text_clipboard.is_empty()) {
            return Outcome::EmptyClipboard;
        }
        let empty = [Vec::new()];
        let pasted = match &replacement {
            Replacement::Cut => &empty[..],
            Replacement::Clipboard => &self.text_clipboard,
            Replacement::Reviewed(lines) => *lines,
            Replacement::LongUrl(line) => std::slice::from_ref(line),
        };
        if let Some(note) = &mut self.note {
            let range = selection.and_then(|range| {
                Some((range.start.note?, range.start.at)..(range.end.note?, range.end.at))
            });
            let result = match &replacement {
                Replacement::LongUrl(line) => note.paste_long_url_over(line, range),
                _ => note.paste_text(pasted, range),
            };
            match result {
                Step::LineFull => return Outcome::NoteLineFull,
                Step::NoteFull => return Outcome::NoteFull,
                _ => {}
            }
            if note.edited() {
                self.lines[self.cur].note = note.bytes();
                self.changed = true;
            }
            self.finish_argument();
            if let Some(removed) = removed {
                self.text_clipboard = removed;
                return Outcome::CutText;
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
        if len > MAX_TEXT_CHARS {
            return Outcome::Full;
        }
        let part = part.clone();
        let behind = range.start + part.len();
        self.change(|text| {
            text.resize(text.len().max(range.end), b' ');
            text.splice(range, part);
        });
        self.set_pos(behind);
        self.keep_last_column_clear();
        // A cut or replacement edited the date itself. Its old positions
        // are invalid, and the replacement is a single undo step.
        self.argument = None;
        if let Some(removed) = removed {
            self.text_clipboard = removed;
            Outcome::CutText
        } else {
            Outcome::PastedText
        }
    }
}
