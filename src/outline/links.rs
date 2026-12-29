//! WikiWord targets and jump history, including restored hoists.

use super::*;

impl Editor {
    // ---- WikiWords ----

    /// Every headline of the outline in its order, also those out of sight
    /// while headlines are hoisted. Those in sight have the levels they
    /// have there.
    pub(super) fn everywhere(&self) -> Vec<&Headline> {
        let mut lines: Vec<&Headline> = self.lines.iter().collect();
        for out in self.hoists.iter().rev() {
            lines = interleave(&out.parts, &out.gaps, lines, |h, _| h);
        }
        lines
    }

    /// The WikiWords that a headline begins with, anywhere in the outline:
    /// each is a link to that headline wherever else it stands.
    pub(super) fn names(&self) -> HashSet<&[u8]> {
        let everywhere = self.everywhere().into_iter();
        everywhere.filter_map(|h| wiki::name(&h.text)).collect()
    }

    /// The WikiWord that the cursor is in or right behind, in a headline's
    /// text or in the open note, with the headlines that begin with it. Not
    /// the word that the cursor's own headline begins with: that is the
    /// headline's name, and no link.
    pub fn wiki_at_cursor(&self) -> Option<Wiki> {
        let word = match &self.note {
            Some(note) => note.wiki_at_cursor()?,
            None => self.wiki_in_text()?,
        };
        Some(self.wiki_targets(&word))
    }

    /// Resolve an explicit WikiWord, including the current headline's name.
    pub fn wiki_named(&self, text: &str) -> Option<Wiki> {
        let word: Vec<u8> = text.chars().map(cp437_byte).collect::<Option<_>>()?;
        (wiki::name(&word) == Some(&word)).then(|| self.wiki_targets(&word))
    }

    fn wiki_targets(&self, word: &[u8]) -> Wiki {
        let shown = |bytes: &[u8]| -> String { bytes.iter().map(|&b| screen_char(b)).collect() };
        let begins = |h: &&Headline| wiki::name(&h.text) == Some(word);
        let headlines = self.everywhere().into_iter().enumerate();
        let headlines = headlines
            .filter(|(_, h)| begins(h))
            .map(|(i, h)| (i, shown(&h.text)))
            .collect();
        Wiki {
            word: shown(word),
            headlines,
        }
    }

    /// The WikiWord that the cursor is in or right behind in its headline's
    /// text, unless it is the word that the headline begins with.
    pub(super) fn wiki_in_text(&self) -> Option<Vec<u8>> {
        let text = &self.lines.get(self.cur)?.text;
        let pos = self.pos();
        let words = wiki::wiki_words(&[text]).into_iter().map(|(_, at)| at);
        let at = words
            .into_iter()
            .find(|at| at.start <= pos && pos <= at.end)?;
        if wiki::name_at(text).as_ref() == Some(&at) {
            return None;
        }
        Some(text[at].to_vec())
    }

    /// Classify links once for both the status line and the note body.
    pub fn note_spans(&self) -> note::NoteSpans {
        let Some(note) = self.note.as_ref() else {
            return Default::default();
        };
        let names = self.names();
        note.spans(|word| names.contains(word))
    }

    /// The cursor goes to a headline, by its place in the whole outline, as
    /// `f2` on a WikiWord sends it: what hides the headline is opened, a
    /// note's window closes, and a hoist that the headline is outside of is
    /// left. The headline the cursor was on is the previous position, where
    /// `c-q p` goes. Not while a box or a question is open.
    pub fn go_to_headline(&mut self, at: usize) -> bool {
        self.step(|ed| ed.do_go_to_headline(at))
    }

    fn do_go_to_headline(&mut self, at: usize) -> bool {
        let busy = self.notice.is_some() || self.prompt.is_some();
        if busy || at >= self.everywhere().len() {
            return false;
        }
        let from = self.here();
        self.leave_for(|ed| ed.in_view(at).is_some());
        self.jump_to(self.in_view(at).unwrap_or(0));
        self.jumps.left(from);
        true
    }

    /// A headline for a WikiWord that has none, as the answer Y to `f2`'s
    /// question makes it: at the outline's end, on the top level, with the
    /// word for its text and the cursor behind it. A note's window closes for
    /// it, and a hoist is left.
    pub fn make_headline(&mut self, word: &str) -> Outcome {
        if self.read_only {
            return Outcome::ReadOnly;
        }
        self.step(|ed| ed.do_make_headline(word))
    }

    fn do_make_headline(&mut self, word: &str) -> Outcome {
        if self.notice.is_some() || self.prompt.is_some() {
            return Outcome::Done;
        }
        let text = match line_bytes(word, 0) {
            Ok(text) => text,
            Err(NotPasted::NoSuchChar(c)) => return Outcome::NoSuchChar(c),
            Err(_) => return Outcome::Done,
        };
        if text.len() > MAX_HEADLINE_CHARS {
            return Outcome::Full;
        }
        let from = self.here();
        self.leave_for(|ed| ed.hoists.is_empty());
        self.jumps.left(from);
        let mut new = Headline::empty(0, self.lines.last().is_some_and(|h| h.no_indent));
        let behind = text.len();
        new.text = text;
        self.insert_new(self.lines.len(), [new]);
        self.changed = true;
        self.jump_to(self.lines.len() - 1);
        self.set_pos(behind);
        Outcome::Done
    }

    /// The cursor is to go elsewhere: a note's window closes, the hoists are
    /// left until `there` says the place is among the headlines in sight,
    /// and the cursor's headline is the previous position.
    pub(super) fn leave_for(&mut self, there: impl Fn(&Editor) -> bool) {
        self.close_note();
        self.search.resume = None;
        self.prefix = None;
        while !self.hoists.is_empty() && !there(self) {
            self.leave();
        }
        self.previous = (!self.lines.is_empty()).then_some(self.cur);
    }

    /// Where the cursor is, as a place to come back to.
    pub(super) fn here(&self) -> Option<Stop> {
        if self.lines.is_empty() {
            return None;
        }
        let whole = self.headlines();
        let mut hoisted = Vec::new();
        for (depth, out) in self.hoists.iter().enumerate() {
            let mut roots = Vec::new();
            for (k, (start, part)) in out.starts().zip(&out.parts).enumerate() {
                let first = self.place(depth, k, start);
                for i in first..first + part.len {
                    if whole[i].level == whole[first].level {
                        roots.push((i, k));
                    }
                }
            }
            hoisted.push(SavedHoist {
                roots,
                filter: out.filter,
            });
        }
        let note = self.note.as_ref().map(Note::line_and_col);
        Some(Stop {
            head: self.whole(self.cur),
            pos: self.pos(),
            note: note.map(|(line, col)| (line - 1, col - 1)),
            hoisted,
        })
    }

    /// `a-left`: back to where the latest `f2` left for a WikiWord's
    /// headline, and with each press a place farther back. The cursor is where
    /// it was: in the headline's text, or in the note's window, which opens
    /// again, and in the hoist that the way out had left.
    pub(super) fn go_back(&mut self) -> Outcome {
        self.travel(true)
    }

    /// `a-right`: forward again, to where `a-left` came from.
    pub(super) fn go_forward(&mut self) -> Outcome {
        self.travel(false)
    }

    fn travel(&mut self, back: bool) -> Outcome {
        let here = self.here();
        let (from, to) = match back {
            true => (&mut self.jumps.back, &mut self.jumps.ahead),
            false => (&mut self.jumps.ahead, &mut self.jumps.back),
        };
        let Some(stop) = from.pop() else {
            return match back {
                true => Outcome::NoPlaceBack,
                false => Outcome::NoPlaceAhead,
            };
        };
        to.extend(here);
        self.arrive(&stop);
        Outcome::Done
    }

    /// The cursor goes to a place it left. The headline it comes from is the
    /// previous position.
    fn arrive(&mut self, stop: &Stop) {
        self.close_note();
        self.search.resume = None;
        self.prefix = None;
        self.previous = (!self.lines.is_empty()).then_some(self.cur);
        while !self.hoists.is_empty() {
            self.leave();
        }
        if stop.head >= self.lines.len() {
            return;
        }
        // What hides the place is opened, in the whole outline: a hoist
        // around it is of headlines that show.
        let mut up = self.parent(stop.head);
        while let Some(p) = up {
            self.lines[p].open = true;
            up = self.parent(p);
        }
        // The hoists of then, as far as they still stand around the place.
        for view in &stop.hoisted {
            let Some(head) = self.in_view(stop.head) else {
                break;
            };
            let filter = view.filter;
            let showing = self.showing();
            let mut spans: Vec<Span> = Vec::new();
            let mut roots: Vec<_> = view
                .roots
                .iter()
                .filter_map(|&(first, part)| Some((self.in_view(first)?, part)))
                .collect();
            roots.sort_unstable();
            let mut previous = None;
            for (start, part) in roots {
                // One that is under the one before it now is a part of that,
                // and one that is hidden now is no part, but in a filter's
                // view, which looks in closed headlines too.
                let seen = showing[start] || filter.is_some();
                if seen && spans.last().is_none_or(|s| s.start + s.len <= start) {
                    let span = self.span(start, self.subtree_end(start) - start);
                    // Siblings that were editable together still are if
                    // they remain adjacent under the same parent and part.
                    if let Some(last) = spans.last_mut().filter(|last| {
                        previous == Some(part)
                            && last.start + last.len == start
                            && last.level == span.level
                            && last.of == span.of
                    }) {
                        last.len += span.len;
                        last.was = last.len;
                    } else {
                        spans.push(span);
                    }
                    previous = Some(part);
                }
            }
            if !spans
                .iter()
                .any(|s| (s.start..s.start + s.len).contains(&head))
            {
                break;
            }
            // Headlines that are all of the outline are no hoist, but a
            // filter's view of them is one.
            if spans.iter().map(|s| s.len).sum::<usize>() < self.lines.len() || filter.is_some() {
                self.enter(&spans);
                self.top = 0;
                if let Some(out) = self.hoists.last_mut() {
                    out.filter = filter;
                }
            }
        }
        let head = self.in_view(stop.head).unwrap_or(0);
        self.jump_to(head);
        self.set_pos(stop.pos.min(self.text().len()));
        if let Some((line, col)) = stop.note {
            self.open_note();
            if let Some(note) = &mut self.note {
                note.go_to(line, col);
            }
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::single_range_in_vec_init,
    reason = "each expected element is a column range"
)]
mod tests {
    use super::super::tests::*;
    use super::*;
    /// A WikiWord is a link to the headline that begins with it, wherever else
    /// it stands; `Editor::wiki_at_cursor` tells `f2` where it leads. SKPlus
    /// knows nothing of this.
    #[test]
    fn a_wiki_word_leads_to_the_headline_that_begins_with_it() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:OtL space text:format enter");
        keys(
            &mut ed,
            "text:see space text:OtL space text:and space text:PdF enter",
        );
        keys(&mut ed, "text:OtL space text:tools");
        assert_eq!(shape(&ed), ["OtL format", "see OtL and PdF", "OtL tools"]);
        // The word is a link where it is not the word its headline begins
        // with; a word that no headline begins with is none.
        let links: Vec<_> = ed.window().into_iter().map(|row| row.links).collect();
        assert_eq!(links, [vec![], vec![7..10], vec![]]);
        // That one is told apart: no headline is made for it yet.
        let unmade: Vec<_> = ed.window().into_iter().map(|row| row.unmade).collect();
        assert_eq!(unmade, [vec![], vec![15..18], vec![]]);

        // In the word that its own headline begins with, the cursor is at no
        // link. In another WikiWord it is, also right behind it.
        let targets =
            |ed: &Editor| -> Vec<_> { ed.window().into_iter().map(|r| r.target).collect() };
        assert_eq!(ed.wiki_at_cursor(), None);
        assert_eq!(targets(&ed), [None, None, None]);
        keys(&mut ed, "up home right right right right");
        let found = ed.wiki_at_cursor().expect("the cursor is in OtL");
        assert_eq!(found.word, "OtL");
        assert_eq!(
            found.headlines,
            [(0, "OtL format".to_string()), (2, "OtL tools".to_string())]
        );
        // The headlines it leads to say so, each with the columns of its
        // first word, which is that word.
        assert_eq!(targets(&ed), [Some(3..6), None, Some(3..6)]);
        keys(&mut ed, "right right right");
        assert_eq!(ed.wiki_at_cursor(), Some(found));
        assert_eq!(targets(&ed), [Some(3..6), None, Some(3..6)]);
        keys(&mut ed, "right");
        assert_eq!(ed.wiki_at_cursor(), None);
        assert_eq!(targets(&ed), [None, None, None]);
        keys(&mut ed, "end");
        let pdf = ed.wiki_at_cursor().expect("the cursor is behind PdF");
        assert_eq!((&pdf.word[..], pdf.headlines.len()), ("PdF", 0));
        assert_eq!(targets(&ed), [None, None, None]);
        // A headline that is hoisted away is none of the window's, and the
        // cursor in a note's window points at none.
        keys(&mut ed, "home right right right right right a-[");
        assert_eq!((in_sight(&ed).len(), targets(&ed)), (1, vec![None]));
        keys(&mut ed, "a-]");
        assert_eq!(targets(&ed), [Some(3..6), None, Some(3..6)]);
        keys(&mut ed, "f9 text:OtL");
        assert!(ed.note().is_some() && ed.wiki_at_cursor().is_some());
        assert_eq!(targets(&ed), [None, None, None]);
        keys(&mut ed, "a-bksp esc end");
        assert_eq!(shape(&ed), ["OtL format", "see OtL and PdF", "OtL tools"]);

        // The cursor goes to a headline of the word's, and `c-q p` goes back.
        let changes = ed.history.count();
        assert!(ed.go_to_headline(2));
        assert_eq!((ed.cur, ed.previous, ed.cursor_col()), (2, Some(1), 3));
        keys(&mut ed, "c-q p");
        assert_eq!((ed.cur, ed.history.count()), (1, changes));
        assert!(!ed.go_to_headline(3));

        // A headline is made for a word that has none: at the outline's end,
        // with the cursor behind the word. It is one change.
        assert_eq!(ed.make_headline("PdF"), Outcome::Done);
        assert_eq!(
            shape(&ed),
            ["OtL format", "see OtL and PdF", "OtL tools", "PdF"]
        );
        assert_eq!((ed.cur, ed.previous, ed.cursor_col()), (3, Some(1), 6));
        assert_eq!(ed.window()[1].links, [7..10, 15..18]);
        assert!(ed.window()[1].unmade.is_empty());
        keys(&mut ed, "a-bksp");
        assert_eq!(shape(&ed).len(), 3);
        sound(&ed).unwrap();

        // In a note's window too: the word at the note's cursor, the cells of
        // the window that show a link, and the window closes for the way.
        keys(
            &mut ed,
            "c-pgdn f9 text:ask space text:OtL space text:or space text:XyY",
        );
        assert_eq!(ed.note_spans().wiki, [vec![4..7]]);
        assert_eq!(ed.note_spans().unmade, [vec![11..14]]);
        assert_eq!(
            ed.wiki_at_cursor().map(|wiki| wiki.headlines.len()),
            Some(0)
        );
        keys(&mut ed, "left left left left left left left");
        let found = ed.wiki_at_cursor().expect("the note's cursor is in OtL");
        assert_eq!((&found.word[..], found.headlines.len()), ("OtL", 2));
        assert!(ed.go_to_headline(0));
        assert!(ed.note().is_none());
        assert_eq!((ed.cur, ed.previous), (0, Some(2)));
        assert_eq!(
            ed.headlines()[2].note.as_deref(),
            Some(&b"ask OtL or XyY"[..])
        );
        sound(&ed).unwrap();
    }

    /// A WikiWord's headline is looked for in the whole outline, also while a
    /// headline is hoisted, and the hoist is left for the way there.
    #[test]
    fn a_wiki_word_leads_out_of_a_hoist() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:OtL enter text:Work a-enter text:read space text:OtL",
        );
        keys(&mut ed, "a-enter text:now enter s-tab s-tab text:End");
        assert_eq!(shape(&ed), ["OtL", "Work", ".read OtL", "..now", "End"]);
        keys(&mut ed, "up up a-[ end");
        assert_eq!(in_sight(&ed), ["read OtL", ".now"]);
        assert_eq!(ed.window()[0].links, [8..11]);
        let found = ed.wiki_at_cursor().expect("the cursor is behind OtL");
        assert_eq!(found.headlines, [(0, "OtL".to_string())]);
        // A headline in the hoist is gone to inside it.
        assert!(ed.go_to_headline(3));
        assert_eq!((ed.cur, ed.hoisted().is_some()), (1, true));
        // One outside leaves it, and so does a headline that is made.
        assert!(ed.go_to_headline(0));
        assert_eq!(
            (ed.cur, ed.previous, ed.hoisted().is_none()),
            (0, Some(3), true)
        );
        keys(&mut ed, "down down a-[");
        ed.make_headline("XyY");
        assert_eq!(
            shape(&ed),
            ["OtL", "Work", ".read OtL", "..now", "End", "XyY"]
        );
        assert_eq!((ed.cur, ed.hoisted().is_none()), (5, true));
        sound(&ed).unwrap();
    }

    /// `a-left` goes back to where `f2` left for a WikiWord's headline, and
    /// `a-right` forward again, as a browser does with its pages. SKPlus has
    /// its previous position only.
    #[test]
    fn a_left_goes_back_to_where_f2_came_from() {
        let mut ed = Editor::new();
        keys(&mut ed, "text:OtL space text:format enter");
        keys(
            &mut ed,
            "text:see space text:OtL space text:and space text:PdF enter",
        );
        keys(&mut ed, "text:OtL space text:tools");
        assert_eq!(
            keys(&mut ed, "a-left a-right"),
            [Outcome::NoPlaceBack, Outcome::NoPlaceAhead]
        );
        // From inside a word to its headline, and back: the cursor is where
        // it was. Forward again, and nothing is ahead of that.
        keys(&mut ed, "up home right right right right right");
        assert!(ed.go_to_headline(0));
        assert_eq!((ed.cur, ed.pos()), (0, 0));
        assert_eq!(keys(&mut ed, "a-left"), [Outcome::Done]);
        assert_eq!((ed.cur, ed.pos(), ed.previous), (1, 5, Some(0)));
        assert_eq!(
            keys(&mut ed, "a-right a-right"),
            [Outcome::Done, Outcome::NoPlaceAhead]
        );
        assert_eq!((ed.cur, ed.pos()), (0, 0));
        // A way of two steps is gone back step by step, and forward.
        keys(&mut ed, "right");
        assert!(ed.go_to_headline(2));
        keys(&mut ed, "a-left");
        assert_eq!((ed.cur, ed.pos()), (0, 1));
        keys(&mut ed, "a-left");
        assert_eq!((ed.cur, ed.pos()), (1, 5));
        assert_eq!(keys(&mut ed, "a-left"), [Outcome::NoPlaceBack]);
        keys(&mut ed, "a-right a-right");
        assert_eq!(ed.cur, 2);
        // A new way from a place gone back to drops what was ahead.
        keys(&mut ed, "a-left a-left");
        assert!(ed.go_to_headline(2));
        assert_eq!(keys(&mut ed, "a-right"), [Outcome::NoPlaceAhead]);
        keys(&mut ed, "a-left");
        assert_eq!((ed.cur, ed.pos()), (1, 5));
        // None of this is a change to the outline.
        let changes = ed.history.count();

        // A place stays with its headline when the outline changes: a
        // headline made above it, and its own text changed.
        assert!(ed.go_to_headline(0));
        keys(&mut ed, "end enter text:new");
        assert_eq!(
            shape(&ed),
            ["OtL format", "new", "see OtL and PdF", "OtL tools"]
        );
        keys(&mut ed, "down home text:X c-pgup");
        assert_eq!(shape(&ed)[2], "Xsee OtL and PdF");
        keys(&mut ed, "a-left");
        assert_eq!((ed.cur, ed.pos()), (2, 5));
        assert!(ed.history.count() > changes);
        // One whose headline is deleted is no place any more.
        assert!(ed.go_to_headline(0));
        keys(&mut ed, "down down c-y");
        assert_eq!(shape(&ed), ["OtL format", "new", "OtL tools"]);
        assert_eq!(keys(&mut ed, "a-left"), [Outcome::NoPlaceBack]);

        // From a note's window: it opens again, with its cursor where it
        // was. And `a-right` in a note's window closes it for the way.
        keys(
            &mut ed,
            "c-pgdn f9 text:ask space text:OtL space text:now left left left left",
        );
        assert!(ed.go_to_headline(0));
        assert!(ed.note().is_none());
        assert_eq!(keys(&mut ed, "a-left"), [Outcome::Done]);
        let note = ed.note().expect("the note's window is open again");
        assert_eq!((ed.cur, note.line_and_col()), (2, (1, 8)));
        assert_eq!(keys(&mut ed, "a-right"), [Outcome::Done]);
        assert!(ed.note().is_none());
        assert_eq!(ed.cur, 0);
        assert_eq!(ed.headlines()[2].note.as_deref(), Some(&b"ask OtL now"[..]));
        sound(&ed).unwrap();
    }

    /// The way back from a WikiWord's headline leads into the hoist that the
    /// way out had left.
    #[test]
    fn returning_to_reordered_roots_restores_all_parts() {
        for filter in [false, true] {
            let mut ed = Editor::new();
            keys(
                &mut ed,
                "text:see space text:ProjectPlan enter B enter text:ProjectPlan up up",
            );
            keys(&mut ed, "f7 down f8 c-k [ up end");
            if filter {
                ed.hoists.last_mut().unwrap().filter = Some(Filter::Today);
            }
            assert!(ed.go_to_headline(2));
            keys(&mut ed, "up up c-down a-left");
            assert_eq!(in_sight(&ed), ["B", "see ProjectPlan"]);
            keys(&mut ed, "a-right");
            assert!(ed.hoists.is_empty());
            keys(&mut ed, "a-left");
            assert_eq!(in_sight(&ed), ["B", "see ProjectPlan"]);
            sound(&ed).unwrap();
        }
    }

    #[test]
    fn a_left_goes_back_into_the_hoist() {
        let mut ed = Editor::new();
        keys(
            &mut ed,
            "text:OtL enter text:Work a-enter text:read space text:OtL",
        );
        keys(&mut ed, "a-enter text:now enter s-tab s-tab text:End");
        assert_eq!(shape(&ed), ["OtL", "Work", ".read OtL", "..now", "End"]);
        // A hoist inside a hoist, and out of both to the word's headline.
        keys(&mut ed, "up up up a-[ down a-[ end");
        assert_eq!(
            (in_sight(&ed), ed.hoists.len()),
            (vec!["read OtL".to_string(), ".now".to_string()], 2)
        );
        assert!(ed.go_to_headline(0));
        assert_eq!((ed.cur, ed.hoists.len()), (0, 0));
        // Back: both are hoisted again, and the cursor is behind the word.
        keys(&mut ed, "a-left");
        assert_eq!(
            (in_sight(&ed), ed.hoists.len()),
            (vec!["read OtL".to_string(), ".now".to_string()], 2)
        );
        assert_eq!((ed.cur, ed.pos()), (0, 8));
        sound(&ed).unwrap();
        // Forward leaves them, and back enters them once more.
        keys(&mut ed, "a-right");
        assert_eq!((ed.cur, ed.hoists.len()), (0, 0));
        keys(&mut ed, "a-left a-]");
        assert_eq!(in_sight(&ed), ["Work", ".read OtL", "..now"]);
        // A hoisted headline that is gone by then is no hoist: the place is
        // gone to in what is left of them.
        assert!(ed.go_to_headline(0));
        keys(&mut ed, "down c-y");
        assert_eq!(shape(&ed), ["OtL", "read OtL", ".now", "End"]);
        keys(&mut ed, "a-left");
        assert_eq!((ed.cur, ed.pos(), ed.hoists.len()), (1, 8, 0));
        sound(&ed).unwrap();
    }
}
