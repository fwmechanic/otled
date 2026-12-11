//! Text arguments for editor commands and the session clipboard.

use super::{screen_char, Base, Direction, Editor, Field, FindTerm, Key, Outcome, Place, Step};
use crate::format::MAX_TEXT_CHARS;
use crate::search::{Matcher, RegexTerm};
use std::ops::Range;

pub(super) struct Argument {
    anchor: Option<Place>,
    literal: Option<Field>,
    count: u8,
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
        self.argument_count() >= 2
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

    pub(super) fn argument_key(&mut self, key: Key) -> Option<Outcome> {
        let plain = !(key.ctrl || key.alt || key.shift);
        if plain {
            match key.base {
                Base::KeypadCenter | Base::F(10) => {
                    if let Some(argument) = &mut self.argument {
                        argument.count = argument.count.saturating_add(1);
                    } else {
                        self.argument = Some(Argument {
                            anchor: self.argument_place(),
                            literal: None,
                            count: 1,
                        });
                    }
                    return Some(Outcome::Done);
                }
                Base::F(3) => return Some(self.find_direction(Direction::Forward)),
                Base::F(4) => return Some(self.find_direction(Direction::Backward)),
                Base::F(2) if self.argument_count() >= 3 => {
                    self.argument = None;
                    return Some(Outcome::Save);
                }
                Base::F(2) if self.argument_active() => return Some(self.follow_argument()),
                Base::Insert => return Some(self.insert_text()),
                _ => {}
            }
        }
        let argument = self.argument.as_mut()?;
        if key.alt && !key.ctrl && matches!(key.base, Base::Char('u' | 'U')) {
            return Some(self.follow_argument());
        }
        let copy = plain && key.base == Base::Keypad('+')
            || key.alt && key.shift && !key.ctrl && key.base == Base::Char('c');
        if copy {
            let Some(range) = self.argument_selection() else {
                return Some(Outcome::Done);
            };
            self.text_clipboard = self.selected_text(range);
            self.argument = None;
            return Some(Outcome::CopiedText);
        }
        let done = match key.base {
            Base::Esc if plain => {
                self.argument = None;
                Outcome::Done
            }
            Base::Left | Base::Right if plain && argument.literal.is_none() => {
                self.move_argument(key.base == Base::Right);
                Outcome::Done
            }
            Base::Char('v') if key.ctrl && !key.alt && !key.shift => Outcome::Paste,
            Base::Backspace if plain => match &mut argument.literal {
                Some(field) => field.key(key),
                None => Outcome::Done,
            },
            Base::Char(_) | Base::Keypad(_) if plain => {
                if self.argument_selection().is_some() {
                    return Some(Outcome::Done);
                }
                self.argument_literal().key(key)
            }
            _ => Outcome::Unknown(key),
        };
        Some(done)
    }

    pub(super) fn argument_literal(&mut self) -> &mut Field {
        self.argument
            .as_mut()
            .expect("Arg is active")
            .literal
            .get_or_insert_with(|| Field::with(Vec::new()))
    }

    fn follow_argument(&mut self) -> Outcome {
        let target = if let Some(range) = self.argument_selection() {
            let lines = self.selected_text(range);
            let [line] = lines.as_slice() else {
                return Outcome::MultilineArgument;
            };
            Some(line.iter().copied().map(screen_char).collect())
        } else if let Some(field) = self.argument_field() {
            Some(field.text.iter().copied().map(screen_char).collect())
        } else {
            self.target_at_cursor()
        };
        self.argument = None;
        target.map_or(Outcome::Url, Outcome::Follow)
    }

    /// A bare Arg names the next token from the cursor. Quotes can group a
    /// path that contains spaces. Keep punctuation in filenames and URLs.
    fn target_at_cursor(&self) -> Option<String> {
        let at = self.argument_place()?;
        let bytes = &self.argument_line(at)[at.at..];
        let tail: String = bytes.iter().copied().map(screen_char).collect();
        let tail = tail.trim_start();
        if let Some(quote @ ('\'' | '"')) = tail.chars().next() {
            if let Some((quoted, _)) = tail[1..].split_once(quote) {
                return Some(quoted.to_owned());
            }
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
            self.argument = None;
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
        self.search.resume = None;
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
        let in_word = |&byte: &u8| byte == b'_' || screen_char(byte).is_alphanumeric();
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

    fn insert_text(&mut self) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        if self.text_clipboard.is_empty() || self.current().is_none() {
            return Outcome::EmptyClipboard;
        }
        let selection = self.argument_selection();
        if let Some(note) = &mut self.note {
            let range = selection.and_then(|range| {
                Some((range.start.note?, range.start.at)..(range.end.note?, range.end.at))
            });
            let result = note.paste_text(&self.text_clipboard, range);
            match result {
                Step::LineFull => return Outcome::NoteLineFull,
                Step::NoteFull => return Outcome::NoteFull,
                _ => {}
            }
            if note.edited() {
                self.lines[self.cur].note = note.bytes();
                self.changed = true;
            }
            self.argument = None;
            return if result == Step::BeyondSkplus {
                Outcome::NoteBeyondSkplus
            } else {
                Outcome::PastedText
            };
        }
        let [part] = self.text_clipboard.as_slice() else {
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
        self.argument = None;
        Outcome::PastedText
    }
}
