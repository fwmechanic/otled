//! What SKPlus's Search Find takes for a match in a headline's text, and the
//! Search Options: those of SKPlus's that otled offers, and one of its own,
//! whether notes are searched. Taken from recordings of the real program (the `search-`
//! and `replace-` cases; about_skplus/outliner_behavior.md, "Searching").

/// The Search Options. otled's menu has six: five of SKPlus's eight, and one
/// of its own, *Notes*. The three that it leaves out are *Sound alike Words*,
/// which otled does not have, and the two at the end here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// "Helen" finds "HELEN" and "helen" too.
    pub ignore_case: bool,
    /// *Search Replace* starts at the outline's first headline, not at the
    /// cursor. *Search Find* does not look at it.
    pub global: bool,
    /// The notes are searched too: after a headline's text its note, line by
    /// line. SKPlus has no such option, and searches headlines only.
    pub notes: bool,
    /// A match inside a longer word does not count.
    pub whole_words: bool,
    /// Headlines that do not show are searched as well, and opened when the
    /// cursor goes to one.
    pub open_headlines: bool,
    /// Only the headlines of the marked block are searched.
    pub marked: bool,
    /// SKPlus's *Ask Before Replace*: *Search Replace* asks at each place
    /// before it replaces. otled always asks (the answer A replaces at every
    /// place that is left), and its menu has no such row; only the
    /// recordings of SKPlus turn it off.
    pub ask: bool,
    /// SKPlus's *Number of Times*: how many places *Search Replace* works on,
    /// 1 as installed. otled's goes on to the outline's end (`None`), and
    /// its menu has no such row; only the recordings of SKPlus set a number.
    pub times: Option<usize>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            ignore_case: true,
            global: true,
            notes: true,
            whole_words: false,
            open_headlines: false,
            marked: false,
            ask: true,
            times: None,
        }
    }
}

/// The menu's rows: SKPlus's names for its own, and *Notes*. Each is YES or
/// NO.
pub const ROWS: [&str; 6] = [
    "Ignore Case",
    "Global Search",
    "Notes",
    "Whole Words Only",
    "Open Headlines",
    "Marked Headlines",
];

impl Options {
    /// The options as SKPlus is installed, for the recordings: it asks, works
    /// on one place, and knows nothing of notes.
    #[cfg(test)]
    pub(crate) fn skplus() -> Options {
        Options {
            notes: false,
            times: Some(1),
            ..Options::default()
        }
    }

    fn row(&mut self, row: usize) -> Option<&mut bool> {
        match row {
            0 => Some(&mut self.ignore_case),
            1 => Some(&mut self.global),
            2 => Some(&mut self.notes),
            3 => Some(&mut self.whole_words),
            4 => Some(&mut self.open_headlines),
            5 => Some(&mut self.marked),
            _ => None,
        }
    }

    /// What the menu shows on a row.
    pub fn shown(&self, row: usize) -> &'static str {
        let mut options = *self;
        match options.row(row) {
            Some(true) => "YES",
            Some(false) => "NO",
            None => "",
        }
    }

    /// Turn the YES or NO of a row over.
    pub(crate) fn toggle(&mut self, row: usize) {
        if let Some(on) = self.row(row) {
            *on = !*on;
        }
    }
}

/// A character of a word, for *Whole Words Only*: a letter or a digit.
fn in_word(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Forward,
    Backward,
}

impl Direction {
    pub(crate) fn first<T>(self, mut matches: impl DoubleEndedIterator<Item = T>) -> Option<T> {
        match self {
            Self::Forward => matches.next(),
            Self::Backward => matches.next_back(),
        }
    }
}

pub(crate) struct Matcher<'a> {
    pub what: &'a [u8],
    pub options: &'a Options,
    pub wildcards: bool,
}

impl Matcher<'_> {
    /// Match at or after `at` forward, or strictly before `at` backward.
    pub(crate) fn find(&self, text: &[u8], at: usize, direction: Direction) -> Option<usize> {
        let len = self.what.len();
        if len == 0 || text.len() < len {
            return None;
        }
        let limit = text.len() - len + 1;
        let starts = match direction {
            Direction::Forward => at..limit,
            Direction::Backward => 0..at.min(limit),
        };
        let same = |t: u8, w: u8| match self.options.ignore_case {
            _ if self.wildcards && w == b'?' => true,
            true => t.eq_ignore_ascii_case(&w),
            false => t == w,
        };
        direction.first(starts.filter(|&at| {
            let end = at + len;
            let whole = match text.get(end) {
                None => true,
                Some(&after) => !in_word(after) && (at == 0 || !in_word(text[at - 1])),
            };
            (whole || !self.options.whole_words)
                && text[at..end]
                    .iter()
                    .zip(self.what)
                    .all(|(&t, &w)| same(t, w))
        }))
    }
}

/// Where `what` is in a headline's text, at `from` or after it.
///
/// A `?` in `what` stands for any one character. With *Whole Words Only* a
/// match does not count if a letter or a digit is right before it or right
/// behind it; a match that ends where the text ends counts whatever is before
/// it, as in SKPlus (about_skplus/otled_differences.md, "Copied for now").
pub fn find(text: &[u8], what: &[u8], from: usize, options: &Options) -> Option<usize> {
    Matcher {
        what,
        options,
        wildcards: true,
    }
    .find(text, from, Direction::Forward)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(change: impl FnOnce(&mut Options)) -> Options {
        let mut options = Options::default();
        change(&mut options);
        options
    }

    #[test]
    fn a_text_is_found_at_or_after_a_place() {
        let plain = Options::default();
        let text = b"pineapple and Apple";
        assert_eq!(find(text, b"apple", 0, &plain), Some(4));
        assert_eq!(find(text, b"apple", 4, &plain), Some(4));
        assert_eq!(find(text, b"apple", 5, &plain), Some(14));
        assert_eq!(find(text, b"apple", 15, &plain), None);
        assert_eq!(find(text, b"apple", 40, &plain), None);
        assert_eq!(find(text, b"", 0, &plain), None);
        assert_eq!(find(b"app", b"apple", 0, &plain), None);
        // Capitals count only when asked.
        let case = with(|o| o.ignore_case = false);
        assert_eq!(find(text, b"Apple", 0, &case), Some(14));
        assert_eq!(find(text, b"APPLE", 0, &case), None);
        assert_eq!(find(text, b"APPLE", 0, &plain), Some(4));
    }

    #[test]
    fn a_question_mark_is_any_one_character() {
        let plain = Options::default();
        assert_eq!(find(b"apple pie", b"a?ple", 0, &plain), Some(0));
        assert_eq!(find(b"apple pie", b"e?p", 0, &plain), Some(4));
        // It needs a character to stand for.
        assert_eq!(find(b"apple pie", b"pie?", 0, &plain), None);
    }

    #[test]
    fn whole_words_only() {
        let whole = with(|o| o.whole_words = true);
        let text = b"pineapple and apple";
        assert_eq!(find(text, b"apple", 0, &whole), Some(14));
        assert_eq!(find(text, b"pine", 0, &whole), None);
        // Anything but a letter or a digit parts words.
        let seps = b"a.b:c s t1u 2v";
        assert_eq!(find(seps, b"b", 0, &whole), Some(2));
        assert_eq!(find(seps, b"s", 0, &whole), Some(6));
        assert_eq!(find(seps, b"t", 0, &whole), None);
        assert_eq!(find(seps, b"1", 0, &whole), None);
        assert_eq!(find(seps, b"u", 0, &whole), None);
        assert_eq!(find(b"h;i_j*k", b"i", 0, &whole), Some(2));
        assert_eq!(find(b"alpha beta, gamma", b"beta,", 0, &whole), Some(6));
        // SKPlus's own: at the text's end, what is before it does not count.
        assert_eq!(find(seps, b"v", 0, &whole), Some(13));
        assert_eq!(find(text, b"pple", 0, &whole), Some(15));
    }

    #[test]
    fn the_menu_s_rows() {
        let mut options = Options::default();
        let shown = |options: &Options| -> Vec<&str> {
            (0..ROWS.len()).map(|row| options.shown(row)).collect()
        };
        assert_eq!(shown(&options), ["YES", "YES", "YES", "NO", "NO", "NO"]);
        assert_eq!((ROWS[2], options.shown(ROWS.len())), ("Notes", ""));
        for row in 0..=ROWS.len() {
            options.toggle(row);
        }
        assert_eq!(shown(&options), ["NO", "NO", "NO", "YES", "YES", "YES"]);
        // What the menu does not have: otled asks, and has no number of places.
        assert!(options.ask && options.times.is_none());
        let skplus = Options::skplus();
        assert_eq!(
            (skplus.ask, skplus.times, skplus.notes),
            (true, Some(1), false)
        );
    }
}
