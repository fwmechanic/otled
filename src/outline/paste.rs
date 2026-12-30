//! Field and document pastes, including appending to an attached note.

use super::*;

impl Editor {
    // ---- the host's clipboard ----

    /// A paste from the host's clipboard, which SKPlus does not have. It is taken
    /// whole or not at all.
    ///
    /// With a note's window open, all of it goes into the note at the cursor.
    /// In the outline, one line goes into the text of the cursor's headline at
    /// the cursor. Several lines go to the end of that headline's note, on a
    /// line of their own, for a headline is one line; but if the headline has
    /// no text yet, the first line becomes its text and the rest goes into the
    /// note. A line the headline has no room for goes into the note as well.
    /// Empty lines before and after the text are left out there.
    ///
    /// Characters are taken as typed ones are (`cp437_byte`), and a tab becomes
    /// spaces up to the next tab stop.
    pub fn paste(&mut self, text: &str) -> Result<Pasted, NotPasted> {
        self.step(|ed| ed.do_paste(text))
    }

    /// The available input columns in a bounded field. An offered
    /// value is replaced, so the full width is available.
    pub fn paste_columns(&self) -> Option<std::ops::Range<usize>> {
        let field = match self.prompt()? {
            Prompt::Replace { text, with } => with.as_ref().unwrap_or(text),
            Prompt::Write { name, .. } => name,
            Prompt::Link { field, .. } => field,
            Prompt::Options { .. } => return None,
        };
        if field.offered() {
            return Some(0..MAX_PROMPT_CHARS);
        }
        let room = MAX_PROMPT_CHARS.saturating_sub(field.text.len());
        Some(field.cursor..field.cursor + room)
    }

    /// Confirm truncation only after showing the available space. Insert
    /// only bytes belonging to the paste, leaving any suffix intact.
    pub fn paste_field(&mut self, text: &str, truncate: bool) -> Result<Pasted, NotPasted> {
        let (Some(columns), Some(line)) = (self.paste_columns(), field_line(text)) else {
            return Ok(Pasted::Nothing);
        };
        let room = columns.len();
        let bytes = line_bytes(line, columns.start)?;
        if bytes.len() > room && !truncate {
            return Err(NotPasted::FieldFull(room));
        }
        if room == 0 || bytes.is_empty() {
            return Ok(Pasted::Nothing);
        }
        let field = match &mut self.prompt {
            Some(Prompt::Replace { text, with }) => with.as_mut().unwrap_or(text),
            Some(Prompt::Write { name, .. }) => name,
            Some(Prompt::Link { field, .. }) => field,
            _ => unreachable!("a bounded field"),
        };
        field.insert(&bytes[..room.min(bytes.len())]);
        Ok(Pasted::Field)
    }

    pub(super) fn do_paste(&mut self, text: &str) -> Result<Pasted, NotPasted> {
        if self.notice.is_some() {
            return Ok(Pasted::Nothing);
        }
        // A two-key command that was half typed is forgotten.
        self.prefix = None;
        // Into the text that a box asks for goes the first line that has any.
        if self.argument_form() == Form::NullArg3 {
            return Ok(Pasted::Nothing);
        }
        if self.argument_active() {
            // Terminal paste edits the field without touching the clipboard.
            if let Some(line) = field_line(text) {
                let at = self.argument_field().map_or(0, |field| field.cursor);
                let bytes = line_bytes(line.trim_end(), at)?;
                self.argument_literal().insert(&bytes);
                return Ok(Pasted::Field);
            }
            return Ok(Pasted::Nothing);
        }
        if self.prompt.is_some() {
            return self.paste_field(text, false);
        }
        if self.read_only {
            return Err(NotPasted::ReadOnly);
        }
        let mut lines = split_lines(text);
        if let Some(note) = self.note.as_mut() {
            if text.is_empty() {
                return Ok(Pasted::Nothing);
            }
            let mut col = note.line_and_col().1 - 1;
            let mut pasted = Vec::new();
            for line in lines {
                pasted.push(line_bytes(line, col)?);
                col = 0;
            }
            let step = note.paste_terminal(&pasted);
            self.sync_open_note(false);
            return match step {
                Step::NoteFull => Err(NotPasted::NoteFull),
                step => Ok(Pasted::AtCursor {
                    beyond_skplus: step == Step::BeyondSkplus,
                }),
            };
        }
        if self.lines.is_empty() {
            return Ok(Pasted::Nothing);
        }
        let blank = |line: &str| line.trim().is_empty();
        if lines.len() > 1 {
            while lines.last().is_some_and(|line| blank(line)) {
                lines.pop();
            }
            let before = lines.iter().take_while(|line| blank(line)).count();
            lines.drain(..before);
        }
        // A line for the note.
        let into_note = |lines: &[&str]| -> Result<Vec<Vec<u8>>, NotPasted> {
            lines
                .iter()
                .map(|line| line_bytes(line.trim_end(), 0))
                .collect()
        };
        match lines[..] {
            [] | [""] => Ok(Pasted::Nothing),
            [line] => {
                let (pos, len) = (self.pos(), self.text().len());
                let pasted = line_bytes(line, pos)?;
                if pos.max(len) + pasted.len() > MAX_HEADLINE_CHARS {
                    return self.paste_into_note(&into_note(&lines)?, None, true);
                }
                self.change(|text| {
                    if pos > text.len() {
                        text.resize(pos, b' ');
                    }
                    text.splice(pos..pos, pasted.iter().copied());
                });
                self.col += pasted.len();
                Ok(Pasted::AtCursor {
                    beyond_skplus: false,
                })
            }
            [first, ref rest @ ..] if self.text().iter().all(|&b| b == b' ') => {
                let headline = line_bytes(first.trim(), 0)?;
                if headline.len() > MAX_HEADLINE_CHARS {
                    return self.paste_into_note(&into_note(&lines)?, None, true);
                }
                let before = rest.iter().take_while(|line| blank(line)).count();
                self.paste_into_note(&into_note(&rest[before..])?, Some(headline), false)
            }
            _ => self.paste_into_note(&into_note(&lines)?, None, false),
        }
    }

    /// The references no-arg F2 offers: the open note's links when its window
    /// is open; otherwise the cursor headline's links, or else its attached
    /// note's links. Exact target strings are deduplicated, keeping the first
    /// occurrence in document order.
    pub fn openable_links(&self) -> Vec<String> {
        let found = match (&self.note, self.lines.get(self.cur)) {
            (Some(_), _) => self.urls(),
            (None, Some(h)) => {
                let headline: Vec<String> = url::urls(std::slice::from_ref(&h.text))
                    .into_iter()
                    .map(|url| url.text)
                    .collect();
                if headline.is_empty() {
                    self.urls()
                } else {
                    headline
                }
            }
            (None, None) => Vec::new(),
        };
        let mut links = Vec::with_capacity(found.len());
        for link in found {
            if !links.contains(&link) {
                links.push(link);
            }
        }
        links
    }

    /// The URLs in the open note, or else in the note of the cursor's headline.
    pub fn urls(&self) -> Vec<String> {
        let found = match (&self.note, self.lines.get(self.cur)) {
            (Some(note), _) => note.urls(),
            (None, Some(h)) => h.note.as_deref().map(urls_in_note).unwrap_or_default(),
            (None, None) => Vec::new(),
        };
        found.into_iter().map(|url| url.text).collect()
    }

    /// The URL under the cursor, or under its label, in the headline or the
    /// open note.
    pub fn url_at_cursor(&self) -> Option<String> {
        if let Some(note) = &self.note {
            return note.url_at_cursor();
        }
        let line = &self.current()?.text;
        let col = self.pos();
        url::urls(&[line])
            .into_iter()
            .find(|url| url.at(0, col))
            .map(|url| url.text)
    }

    /// Pasted lines go to the end of the note of the cursor's headline, and
    /// `headline`, if there is one, becomes that headline's text.
    fn paste_into_note(
        &mut self,
        lines: &[Vec<u8>],
        headline: Option<Vec<u8>>,
        too_long: bool,
    ) -> Result<Pasted, NotPasted> {
        // The note's undo takes the paste back like any other change.
        let h = &mut self.lines[self.cur];
        let mut note = h.take_note(self.note_rows, self.note_cols);
        let (step, added) = note.paste_at_end(lines);
        h.note_history = note.take_history();
        let beyond_skplus = match step {
            Step::NoteFull => return Err(NotPasted::NoteFull),
            step => step == Step::BeyondSkplus,
        };
        h.note = note.bytes();
        self.changed = true;
        let pasted = Pasted::InNote {
            lines: added,
            headline: headline.is_some(),
            too_long,
            beyond_skplus,
        };
        if let Some(headline) = headline {
            let len = headline.len();
            self.change(|text| *text = headline);
            self.set_pos(len);
        }
        Ok(pasted)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use crate::note::MAX_NOTE_BYTES;
    /// A paste of one line goes into the headline's text at the cursor, as if
    /// typed.
    #[test]
    fn a_paste_of_one_line_goes_into_the_text() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:ac left");
        assert!(!ed.changed() || ed.headlines()[0].text == b"ac");
        assert_eq!(ed.paste("b"), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text, b"abc");
        assert!(ed.changed());
        // The cursor is behind what was pasted.
        keys(&mut ed, "text:X");
        assert_eq!(ed.headlines()[0].text, b"abXc");
        // A line break at its end does not count, nor do empty lines around it.
        assert_eq!(ed.paste("12\n"), Ok(IN_TEXT));
        assert_eq!(ed.paste("\r\n\r\n34\r\n\r\n"), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text, b"abX1234c");
        assert_eq!(ed.paste("-"), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text, b"abX1234-c");
        // A paste is one change: `a-bksp` takes it back, and no more.
        keys(&mut ed, "a-bksp");
        assert_eq!(ed.headlines()[0].text, b"abX1234c");
        assert_eq!(note_of(&ed), None);

        // Characters are taken as typed ones are, and a tab goes to the next stop.
        let mut ed = Editor::new();
        keys(&mut ed, "text:ab");
        assert_eq!(ed.paste("\t“é” – ►"), Ok(IN_TEXT));
        assert_eq!(
            ed.headlines()[0].text,
            [&b"ab      \""[..], &[0x82], b"\" - ", &[0x10]].concat()
        );
        // Beyond the text's end, the gap is filled with spaces.
        let mut ed = Editor::new();
        keys(&mut ed, "text:a right right");
        assert_eq!(ed.paste("z"), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text, b"a  z");
        // Nothing to paste.
        for nothing in ["", "\n", "\r\n\n"] {
            assert_eq!(ed.paste(nothing), Ok(Pasted::Nothing), "{nothing:?}");
        }
        assert_eq!(ed.headlines()[0].text, b"a  z");
    }

    /// A note's undo is otled's own (`a-bksp`, `as-bksp`). It takes back what
    /// was done in a window that has closed since, and a paste made from the
    /// outline; the changes go where the note goes.
    #[test]
    fn a_note_keeps_its_changes_while_otled_runs() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:first f9 text:one enter text:two esc");
        assert_eq!(note_of(&ed).unwrap(), "one\r\ntwo");
        // From the outline, all that the visit to the window changed is one
        // change. Put back, the note has its own changes still.
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::Done]);
        assert_eq!(note_of(&ed), None);
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::Done]);
        assert_eq!(note_of(&ed).unwrap(), "one\r\ntwo");
        // In the window again: the typing, the line break, the typing before it.
        assert_eq!(keys(&mut ed, "f9 a-bksp"), [Outcome::Done, Outcome::Done]);
        assert_eq!(note_of(&ed).unwrap(), "one\r\n");
        keys(&mut ed, "a-bksp a-bksp");
        assert_eq!(note_of(&ed), None);
        assert_eq!(keys(&mut ed, "a-bksp"), [Outcome::NothingToUndo]);
        // Closed without a note and opened again, the changes are put back.
        keys(&mut ed, "esc f9 as-bksp as-bksp");
        assert_eq!(note_of(&ed).unwrap(), "one\r\n");
        keys(&mut ed, "as-bksp");
        assert_eq!(keys(&mut ed, "as-bksp"), [Outcome::NothingToRedo]);
        assert_eq!(note_of(&ed).unwrap(), "one\r\ntwo");
        keys(&mut ed, "esc");

        // A paste from the outline is one change of the note.
        ed.changed = false;
        assert_eq!(ed.paste("a\nb"), Ok(in_note(2, false, false)));
        assert_eq!(note_of(&ed).unwrap(), "one\r\ntwo\r\na\r\nb");
        keys(&mut ed, "f9 a-bksp");
        assert_eq!(note_of(&ed).unwrap(), "one\r\ntwo");
        assert_eq!(ed.note().unwrap().line_and_col(), (2, 4));
        assert!(ed.changed());
        keys(&mut ed, "esc");

        // From one note's window to another's and back.
        keys(&mut ed, "end enter text:second f9 text:x c-q w a-bksp");
        assert_eq!(ed.cur, 0);
        assert_eq!(note_of(&ed).unwrap(), "one\r\n");
        keys(&mut ed, "c-q z a-bksp");
        assert_eq!((ed.cur, note_of(&ed)), (1, None));
        keys(&mut ed, "as-bksp esc");
        assert_eq!(note_of(&ed).unwrap(), "x");

        // A headline cut in two: the note and its changes stay with the lower
        // part, and the upper part has neither.
        keys(&mut ed, "home right right right enter");
        assert_eq!(ed.headlines()[1].text, b"sec");
        assert_eq!(ed.headlines()[2].text, b"ond");
        assert_eq!(keys(&mut ed, "f9 a-bksp")[1], Outcome::Done);
        assert_eq!(note_of(&ed), None);
        keys(&mut ed, "as-bksp esc");
        assert_eq!(note_of(&ed).unwrap(), "x");
        assert_eq!(keys(&mut ed, "up f9 a-bksp esc")[2], Outcome::NothingToUndo);
        // Joined again, the upper part has the note and its changes.
        keys(&mut ed, "end c-del");
        assert_eq!(ed.headlines()[1].text, b"second");
        assert_eq!(note_of(&ed).unwrap(), "x");
        assert_eq!(keys(&mut ed, "f9 a-bksp esc")[1], Outcome::Done);
        assert_eq!(note_of(&ed), None);
    }

    /// A paste of several lines goes into the note of the cursor's headline; into
    /// a headline without text goes the first line.
    #[test]
    fn a_paste_of_several_lines_goes_into_the_note() {
        // The headline has no text: the first line is its text, the rest the note.
        let mut ed = Editor::new();
        assert_eq!(
            ed.paste("\n  The title \n\nbody one  \n  body two\n\n"),
            Ok(in_note(2, true, false))
        );
        assert_eq!(ed.headlines()[0].text, b"The title");
        assert_eq!(note_of(&ed).unwrap(), "body one\r\n  body two");
        assert!(ed.changed());
        // The cursor is at the end of the text.
        keys(&mut ed, "text:!");
        assert_eq!(ed.headlines()[0].text, b"The title!");
        // The headline has text: all lines go to the end of its note, on a line
        // of their own.
        assert_eq!(ed.paste("more\n\nand more"), Ok(in_note(3, false, false)));
        assert_eq!(ed.headlines()[0].text, b"The title!");
        assert_eq!(
            note_of(&ed).unwrap(),
            "body one\r\n  body two\r\nmore\r\n\r\nand more"
        );
        // The outline stays: no note's window is open.
        assert!(ed.note().is_none());
        // A headline without a note gets one.
        keys(&mut ed, "enter text:second");
        assert_eq!(ed.paste("a\nb"), Ok(in_note(2, false, false)));
        assert_eq!(note_of(&ed).unwrap(), "a\r\nb");
        assert_eq!(ed.headlines()[1].text, b"second");

        // A line the headline has no room for goes into the note: a single one,
        // when the headline is nearly full,
        let words = "word ".repeat(60);
        let mut ed = Editor::new();
        ed.lines[0].text = "x".repeat(MAX_HEADLINE_CHARS - 2).into_bytes();
        keys(&mut ed, "end");
        assert_eq!(ed.paste(&words), Ok(in_note(5, false, true)));
        assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS - 2);
        let note = note_of(&ed).unwrap();
        let lines: Vec<&str> = note.split("\r\n").collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[..4].iter().all(|line| line.len() == 64), "{lines:?}");
        assert_eq!(lines.join(" "), words.trim_end());
        // or a first line, with the rest: above SKPlus's limit, still a headline.
        let mut ed = Editor::new();
        assert_eq!(
            ed.paste(&format!("{words}\nrest")),
            Ok(in_note(1, true, false))
        );
        assert_eq!(ed.headlines()[0].text, words.trim_end().as_bytes());
        assert_eq!(note_of(&ed).unwrap(), "rest");
        // A first line larger than a headline and without a break is refused
        // rather than cut or made into a headline.
        let mut ed = Editor::new();
        assert_eq!(
            ed.paste(&format!("{}\nrest", "w".repeat(MAX_HEADLINE_CHARS + 1))),
            Err(NotPasted::NoteFull)
        );
        assert_eq!(ed.headlines()[0].text, b"");
        assert_eq!(note_of(&ed), None);
        // One line that fits what room there is goes into the text.
        let mut ed = Editor::new();
        let max = "x".repeat(MAX_HEADLINE_CHARS);
        assert_eq!(ed.paste(&max), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);
        assert_eq!(note_of(&ed), None);
    }

    /// A paste is taken whole or not at all.
    #[test]
    fn a_paste_that_cannot_go_in_changes_nothing() {
        let untouched = |ed: &Editor| {
            assert_eq!(ed.headlines()[0].text, b"");
            assert_eq!(note_of(ed), None);
            assert!(!ed.changed());
        };
        let mut ed = Editor::new();
        // A character no .OTL file can hold, in whichever line.
        assert_eq!(ed.paste("x€y"), Err(NotPasted::NoSuchChar('€')));
        assert_eq!(
            ed.paste("title\nbody\nmore € here"),
            Err(NotPasted::NoSuchChar('€'))
        );
        assert_eq!(ed.paste("a\u{1}b"), Err(NotPasted::NoSuchChar('\u{1}')));
        untouched(&ed);
        // A word too long for a headline and for a line of a note.
        let word = "w".repeat(MAX_HEADLINE_CHARS + 1);
        assert_eq!(ed.paste(&word), Err(NotPasted::NoteFull));
        assert_eq!(
            ed.paste(&format!("title\n{word}")),
            Err(NotPasted::NoteFull)
        );
        untouched(&ed);
        // More than a note holds: 2099 lines of 63 characters after the first.
        let much = format!("{}\n", "m".repeat(63)).repeat(2100);
        assert_eq!(ed.paste(&much), Err(NotPasted::NoteFull));
        untouched(&ed);
        // A little less goes in, and is beyond what SKPlus holds.
        let less = &much[..64 * 2000];
        assert_eq!(
            ed.paste(less),
            Ok(Pasted::InNote {
                lines: 1999,
                headline: true,
                too_long: false,
                beyond_skplus: true
            })
        );
        // While SKPlus's box is up, a paste does nothing, and the box stays.
        let mut ed = Editor::new();
        keys(&mut ed, "s-tab");
        assert!(ed.notice().is_some());
        assert_eq!(ed.paste("text"), Ok(Pasted::Nothing));
        assert!(ed.notice().is_some());
        untouched(&ed);
        // Nor in an outline without headlines.
        let mut ed = editor("empty-type");
        assert_eq!(ed.paste("text"), Ok(Pasted::Nothing));
        assert_eq!(ed.paste("two\nlines"), Ok(Pasted::Nothing));
        assert!(ed.headlines().is_empty());
        // A half-typed command is forgotten, and the paste goes in.
        let mut ed = Editor::new();
        keys(&mut ed, "c-q");
        assert_eq!(ed.paste("y"), Ok(IN_TEXT));
        assert_eq!(ed.prefix(), None);
        assert_eq!(ed.headlines()[0].text, b"y");
    }

    /// With a note's window open, a paste goes into the note at the cursor.
    #[test]
    fn a_paste_into_an_open_note() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:h f9 text:ab left");
        assert_eq!(ed.paste("1\n\t2"), Ok(IN_TEXT));
        assert_eq!(note_of(&ed).unwrap(), "a1\r\n        2b");
        assert_eq!(ed.note().unwrap().line_and_col(), (2, 10));
        assert!(ed.changed());
        // A tab in the first line goes by the cursor's column.
        keys(&mut ed, "c-pgup right");
        assert_eq!(ed.paste("\t"), Ok(IN_TEXT));
        assert_eq!(note_of(&ed).unwrap(), "a       1\r\n        2b");
        // What cannot go in changes nothing.
        assert_eq!(ed.paste("x€"), Err(NotPasted::NoSuchChar('€')));
        let before = note_of(&ed).unwrap();
        assert_eq!(
            ed.paste(&"w".repeat(MAX_NOTE_BYTES + 1)),
            Err(NotPasted::NoteFull)
        );
        assert_eq!(note_of(&ed).unwrap(), before);
        assert_eq!(ed.headlines()[0].text, b"h");
        // The note's window stays open.
        assert!(ed.note().is_some());
        // A long unbroken word, URL or not, now goes in on one line.
        keys(&mut ed, "c-pgdn end enter");
        let word = "w".repeat(250);
        assert_eq!(ed.paste(&word), Ok(IN_TEXT));
        assert!(note_of(&ed).unwrap().ends_with(&word));
    }
    /// A headline whose note holds a URL says so on its row, `f2` asks for a
    /// URL to be opened, and the editor gives the URLs there are.
    #[test]
    fn a_headline_knows_the_urls_of_its_note() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:plain enter text:noted f9 text:words esc enter text:linked f9",
        );
        ed.paste("see https://a.example/x.\nand http://b.example")
            .unwrap();
        // In the open note: all of them, and the one under the cursor.
        assert_eq!(ed.urls(), ["https://a.example/x", "http://b.example"]);
        assert_eq!(ed.url_at_cursor(), None);
        assert_eq!(
            keys(&mut ed, "left f2"),
            [Outcome::Done, Outcome::OpenTarget(None)]
        );
        assert_eq!(ed.url_at_cursor().as_deref(), Some("http://b.example"));
        // The note still has both links. The headline itself has none.
        assert_eq!(
            keys(&mut ed, "esc f2"),
            [Outcome::Done, Outcome::OpenTarget(None)]
        );
        assert_eq!(ed.urls(), ["https://a.example/x", "http://b.example"]);
        assert_eq!(ed.url_at_cursor(), None);
        let links: Vec<bool> = ed.window().iter().map(|row| row.link).collect();
        assert_eq!(links, [false, false, true]);
        // To SKPlus, and so in the row's text, all notes have the same mark.
        assert_eq!(ed.window()[1].text, "  \u{2261}noted");
        assert_eq!(ed.window()[2].text, "  \u{2261}linked");
        keys(&mut ed, "up");
        assert!(ed.urls().is_empty());
        keys(&mut ed, "up");
        assert!(ed.urls().is_empty());
    }

    #[test]
    fn pasted_links_stay_separate_without_cutting() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:head");
        let full = format!("https://{}", "x".repeat(300));
        let other = "https://other.example";
        let pasted = ed.paste(&format!("{full}\n{full} {other}")).unwrap();
        assert!(matches!(
            pasted,
            Pasted::InNote {
                headline: false,
                too_long: false,
                ..
            }
        ));
        assert_eq!(ed.urls(), [full.as_str(), full.as_str(), other]);
        let note = note_of(&ed).unwrap();
        assert!(note.lines().any(|line| line == full));
        assert_eq!(ed.headlines()[0].text, b"head");
        keys(&mut ed, "a-bksp");
        assert!(ed.urls().is_empty());
        assert_eq!(note_of(&ed), None);
    }

    /// URLs and local paths paste like any other text: one line goes into the
    /// headline at the cursor, several lines follow the multiline rules, and
    /// a line the headline has no room for goes into its note.
    #[test]
    fn urls_and_paths_follow_normal_paste_routing() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:tail home");
        assert_eq!(ed.paste("https://a.example/x"), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text, b"https://a.example/xtail");
        keys(&mut ed, "left");
        assert_eq!(
            ed.url_at_cursor().as_deref(),
            Some("https://a.example/xtail")
        );
        keys(&mut ed, "end");
        assert_eq!(ed.paste("~/file"), Ok(IN_TEXT));
        assert_eq!(ed.headlines()[0].text, b"https://a.example/xtail~/file");
        assert_eq!(ed.urls(), Vec::<String>::new());
        assert!(ed.changed());

        // With text in the headline, several links go into its note.
        let other = "http://b.example";
        assert!(matches!(
            ed.paste(&format!("https://one.example\n{other}")),
            Ok(Pasted::InNote {
                headline: false,
                too_long: false,
                ..
            })
        ));
        assert_eq!(ed.urls(), ["https://one.example", other]);

        // On a blank headline, the first line becomes the headline if it fits
        // and the rest goes into the note.
        let mut ed = Editor::new();
        assert_eq!(
            ed.paste("https://a.example/x\nhttp://b.example"),
            Ok(in_note(1, true, false))
        );
        assert_eq!(ed.headlines()[0].text, b"https://a.example/x");
        assert_eq!(ed.urls(), ["http://b.example"]);

        // A URL longer than the headline has room for goes into the note on
        // one line.
        let mut ed = Editor::new();
        ed.lines[0].text = vec![b'x'; MAX_HEADLINE_CHARS - 2];
        keys(&mut ed, "end");
        let long = format!("https://c.example/{}", "x".repeat(500));
        assert_eq!(ed.paste(&long), Ok(in_note(1, false, true)));
        assert_eq!(ed.urls(), [long.as_str()]);
        assert_eq!(note_of(&ed).unwrap(), long);
        // And in an open note it goes at the cursor.
        keys(&mut ed, "f9 c-pgup");
        assert_eq!(ed.paste(&format!("{long} ")), Ok(IN_TEXT));
        assert_eq!(ed.urls().len(), 2);
        // A word that long that is no URL is pasted too.
        assert_eq!(ed.paste(&"w".repeat(250)), Ok(IN_TEXT));

        // Read-only and notice handling follow ordinary pastes for URLs too.
        let mut ed = Editor::new();
        ed.read_only = true;
        assert_eq!(ed.paste("https://a.example/x"), Err(NotPasted::ReadOnly));
        ed.read_only = false;
        keys(&mut ed, "s-tab");
        assert_eq!(ed.paste("https://a.example/x"), Ok(Pasted::Nothing));
    }
}
