//! Paste destinations, clipboard conversion and URL query review.

use super::url_rules::{Choice, Rules};
use super::*;

#[derive(PartialEq)]
pub(super) enum PasteSource {
    Terminal,
    // Query ranges to remove from the original clipboard bytes on Insert.
    Session(Vec<Range<usize>>),
}

#[derive(Clone, Copy, PartialEq)]
enum Destination {
    Field,
    Document,
}

enum Scope {
    One,
    Rest,
    Always(String),
}

/// A paste awaiting choices. All ranges refer to the original pasted text.
pub(super) struct QueryReview {
    source: PasteSource,
    text: String,
    queries: Vec<(Range<usize>, Range<usize>)>,
    next: usize,
    strip: Vec<Range<usize>>,
    rules: Rules,
    load_error: Option<io::Error>,
    target: Option<String>,
    scope: Scope,
}

impl QueryReview {
    fn address(&self) -> &str {
        let (url, query) = &self.queries[self.next];
        let address = &self.text[url.start..query.start];
        address.split_once("://").map_or(address, |(_, host)| host)
    }

    fn apply(&mut self, choice: Choice) {
        if choice == Choice::Strip {
            self.strip.push(self.queries[self.next].1.clone());
        }
        self.next += 1;
    }

    /// Visit in paste order so a new choice only affects later matches
    /// and the ranges to remove stay ordered in the original text.
    fn advance(&mut self, rest: Option<Choice>) {
        while self.next < self.queries.len() {
            let target = url_rules::target(self.address());
            let saved = target.as_deref().and_then(|name| self.rules.lookup(name));
            let Some(choice) = saved.or(rest) else {
                // Literal stars may match a saved prefix, but cannot be
                // written as part of a new exact rule.
                self.target = target.filter(|name| !name.contains('*'));
                break;
            };
            self.apply(choice);
        }
    }

    fn clipped(&self, width: usize, height: usize) -> bool {
        matches!(&self.scope, Scope::Always(pattern) if pattern.len() > width * height.saturating_sub(1))
    }

    pub(super) fn lines(
        &self,
        width: usize,
        height: usize,
        title: Style,
        query: Style,
    ) -> Vec<Line<'static>> {
        let hint = |s: &'static str| Line::styled(s, title);
        match &self.scope {
            Scope::Always(pattern) => {
                if self.clipped(width, height) {
                    return vec![hint("Resize to see rule"), hint("Tab scope  Esc back")];
                }
                let actions = if width >= 52 {
                    "Always  K keep  S strip  Tab change scope  Esc back"
                } else {
                    "Always K/S Tab * Esc"
                };
                let mut lines = vec![hint(actions)];
                // Patterns are ASCII. Never elide part of a saved rule.
                lines.extend(
                    pattern
                        .as_bytes()
                        .chunks(width)
                        .map(|row| Line::from(std::str::from_utf8(row).unwrap().to_owned())),
                );
                lines
            }
            Scope::Rest => vec![
                hint("Rest  K keep S strip"),
                hint("Esc back"),
                self.preview(width, query),
            ],
            Scope::One => {
                let multiple = self.queries.len() > 1;
                let mut lines = vec![hint(if width >= 36 {
                    "S strip  K/Enter keep  Esc cancel"
                } else {
                    "S strip  K keep"
                })];
                let always = self.target.is_some() && self.load_error.is_none();
                if multiple {
                    lines.push(hint(if always { "A always  R rest" } else { "R rest" }));
                } else if always && width >= 44 {
                    lines[0] = hint("S strip  K/Enter keep  A always  Esc cancel");
                }
                lines.push(self.preview(width, query));
                if !multiple && always && width < 44 {
                    lines.push(hint("A always  Esc cancel"));
                }
                if let Some(error) = &self.load_error {
                    lines.push(Line::styled(
                        format!("Cannot read url-rules: {error}"),
                        title,
                    ));
                }
                lines
            }
        }
    }

    fn preview(&self, width: usize, query_style: Style) -> Line<'static> {
        let (url, query) = &self.queries[self.next];
        let count = format!("{}/{} ", self.next + 1, self.queries.len());
        let room = width.saturating_sub(count.len());
        let address = self.address();
        let short = |text: &str, width| {
            let mut chars = text
                .chars()
                .map(|c| if c.is_ascii_graphic() { c } else { '?' });
            let mut shown: String = chars.by_ref().take(width).collect();
            if chars.next().is_some() && shown.pop().is_some() {
                shown.push('…');
            }
            shown
        };
        // Give a short query's spare columns back to the address. Highlight
        // the same range that strip removes, leaving any fragment plain.
        let fragment = &self.text[query.end..url.end];
        let query = &self.text[query.clone()];
        let reserved = query.chars().take(room - room * 3 / 5).count();
        let address = short(address, room - reserved);
        let remaining = room - address.chars().count();
        let query = short(query, remaining);
        let fragment = short(fragment, remaining - query.chars().count());
        Line::from(vec![
            Span::raw(count),
            Span::raw(address),
            Span::styled(query, query_style),
            Span::raw(fragment),
        ])
    }

    fn finish(mut self) -> (String, usize, PasteSource) {
        if self.strip.is_empty() {
            return (self.text, 0, self.source);
        }
        let mut kept = String::with_capacity(self.text.len());
        let mut start = 0;
        let mut removed = 0;
        for query in &self.strip {
            kept.push_str(&self.text[start..query.start]);
            removed += self.text[query.clone()].chars().count();
            start = query.end;
        }
        kept.push_str(&self.text[start..]);
        if let PasteSource::Session(ranges) = &mut self.source {
            *ranges = self.strip;
        }
        (kept, removed, self.source)
    }
}

impl App {
    /// Terminal paste, or Ctrl+V in a text prompt. A list or question
    /// ignores a paste.
    pub(super) fn paste(&mut self, text: &str) {
        self.begin_paste(text, PasteSource::Terminal);
        self.report_date_failure();
    }

    pub(super) fn begin_paste(&mut self, text: &str, source: PasteSource) {
        if self.overlay().is_some()
            || self.asking.is_some()
            || self.query_review.is_some()
            || self.ed.notice().is_some()
        {
            return;
        }
        let destination = if self.ed.prompt().is_some()
            || source == PasteSource::Terminal && self.ed.argument_active()
        {
            Destination::Field
        } else {
            Destination::Document
        };
        if self.file.read_only_reason().is_some() && destination != Destination::Field {
            return self.refuse_read_only();
        }
        self.message.clear();
        if destination != Destination::Field {
            let queries: Vec<_> = url::pasted_queries(text).collect();
            if !queries.is_empty() {
                let (rules, load_error) = match Rules::load(self.url_rules.as_deref()) {
                    Ok(rules) => (rules, None),
                    Err(e) => (Rules::default(), Some(e)),
                };
                let review = QueryReview {
                    source,
                    text: text.to_owned(),
                    queries,
                    next: 0,
                    strip: Vec::new(),
                    rules,
                    load_error,
                    target: None,
                    scope: Scope::One,
                };
                return self.continue_paste(review, None);
            }
        }
        self.place_paste(text, 0, source, destination);
    }

    fn continue_paste(&mut self, mut review: QueryReview, rest: Option<Choice>) {
        review.advance(rest);
        if review.next < review.queries.len() {
            self.query_review = Some(review);
            return;
        }
        let rules = std::mem::take(&mut review.rules);
        let error = review.load_error.take();
        let (text, stripped, source) = review.finish();
        if !self.place_paste(&text, stripped, source, Destination::Document) {
            return;
        }
        if let Some(error) = error {
            return self.refuse(format!(
                "Rule error. Pasted. Cannot read url-rules: {error}"
            ));
        }
        match rules.save(self.url_rules.as_deref()) {
            Ok((_, Some(path))) => self.refuse(format!(
                "Rule conflict. Rules saved. Previous file kept at {}",
                shown_path(&path)
            )),
            Ok((0, None)) => {}
            Ok((n, None)) => {
                let saved = format!("Saved {n} URL rule{}", if n == 1 { "" } else { "s" });
                if self.message.is_empty() {
                    self.say(saved);
                } else {
                    self.message += &format!(". {saved}");
                }
            }
            Err(e) => self.refuse(format!("Rules unsaved. Paste succeeded. {e}")),
        }
    }

    fn place_paste(
        &mut self,
        text: &str,
        stripped: usize,
        source: PasteSource,
        destination: Destination,
    ) -> bool {
        let converted;
        let mut plain = Plain::default();
        let text = if source == PasteSource::Terminal {
            (converted, plain) = self.plain(text, destination == Destination::Field);
            converted.as_str()
        } else {
            text
        };
        self.ed.set_clock(Clock::of((self.now)()));
        let went_in = if let PasteSource::Session(strip) = &source {
            let outcome = self.ed.insert_reviewed(strip);
            let inserted = matches!(outcome, Outcome::PastedText | Outcome::NoteBeyondSkplus);
            self.respond(outcome);
            inserted
        } else {
            let pasted = self.ed.paste(text);
            if let Err(NotPasted::FieldFull(room)) = pasted {
                self.asking = Some(Asking::Truncate {
                    text: text.to_owned(),
                    plain,
                    room,
                });
                return false;
            }
            let inserted = matches!(pasted, Ok(Pasted::AtCursor { .. } | Pasted::InNote { .. }));
            self.say_pasted(pasted, plain);
            inserted
        };
        if stripped > 0 && went_in {
            let removed = if stripped == 1 {
                "1 character".to_owned()
            } else {
                format!("{stripped} characters")
            };
            if self.message.is_empty() {
                self.say(format!("Pasted with {removed} removed from URLs"));
            } else {
                self.message += &format!(". Removed {removed} from URLs");
            }
        }
        went_in
    }

    pub(super) fn rule_clipped(&self, width: u16, height: u16) -> bool {
        self.query_review
            .as_ref()
            .is_some_and(|r| r.clipped(width.into(), height.into()))
    }

    pub(super) fn query_review_key(&mut self, key: Key) {
        if key.ctrl || key.alt {
            return;
        }
        let Some(review) = self.query_review.as_mut() else {
            return;
        };
        let one = matches!(review.scope, Scope::One);
        let choice = match key.base {
            Base::Esc if one => {
                self.query_review = None;
                return self.say("Paste canceled");
            }
            Base::Esc => {
                review.scope = Scope::One;
                return;
            }
            Base::Char('a' | 'A') if one && review.load_error.is_none() => {
                if let Some(name) = &review.target {
                    review.scope = Scope::Always(name.clone());
                }
                return;
            }
            Base::Tab => {
                if let (Scope::Always(pattern), Some(exact)) = (&mut review.scope, &review.target) {
                    if pattern != exact {
                        pattern.clone_from(exact);
                    } else if let Some(broader) = url_rules::broader(exact) {
                        *pattern = broader;
                    }
                }
                return;
            }
            Base::Char('r' | 'R') if one && review.queries.len() > 1 => {
                review.scope = Scope::Rest;
                return;
            }
            Base::Char('s' | 'S') => Choice::Strip,
            Base::Char('k' | 'K') => Choice::Keep,
            Base::Enter if one => Choice::Keep,
            _ => return,
        };
        let mut review = self.query_review.take().unwrap();
        let rest = match std::mem::replace(&mut review.scope, Scope::One) {
            Scope::Always(pattern) => {
                review.rules.remember(pattern, choice);
                None
            }
            Scope::Rest => Some(choice),
            Scope::One => None,
        };
        review.apply(choice);
        self.continue_paste(review, rest);
    }

    /// A text to paste, with each character that an .otl file cannot hold in
    /// its plain form: `"` for a quote of another kind, `EUR` for the euro
    /// sign, and `?` for one that has no plain form. otled has a few forms
    /// itself (`own_plain`) and `plainer` knows the others; a character it
    /// gives no usable form for stays, and the paste is refused for it as
    /// before. In a web or file address such a character is written as the
    /// address itself would have it, `%C5%A0` for `Š`, since another
    /// character there would be another address. SKPlus has no paste at all.
    pub(super) fn plain(&mut self, text: &str, field: bool) -> (String, Plain) {
        // A tab and the ends of lines are the editor's to deal with.
        let odd = |c: char| {
            !matches!(c, '\t' | '\r' | '\n') && (own_plain(c).is_some() || cp437_byte(c).is_none())
        };
        let addresses = url::addresses(text);
        let in_address = |at: usize| {
            addresses
                .get(addresses.partition_point(|a| a.end <= at))
                .is_some_and(|a| a.contains(&at))
        };
        let mut chars: Vec<char> = text
            .char_indices()
            .filter(|&(at, c)| odd(c) && own_plain(c).is_none() && !in_address(at))
            .map(|(_, c)| c)
            .collect();
        chars.sort_unstable();
        chars.dedup();
        let forms = match chars.is_empty() {
            true => Vec::new(),
            false => (self.plainer)(&chars)
                .filter(|forms| forms.len() == chars.len())
                .unwrap_or_default(),
        };
        let (mut out, mut plain) = (String::with_capacity(text.len()), Plain::default());
        // Count a conversion only if its first column will fit, including
        // after T shortens a field paste. Measure each part of the output
        // once and use the editor's own tab stops.
        let columns = self.ed.paste_columns().unwrap_or(0..usize::MAX);
        let mut col = columns.start;
        for (at, c) in text.char_indices() {
            if field && matches!(c, '\n' | '\r') {
                // A whole line can disappear during conversion.
                if otl::outline::field_line(&out).is_some() {
                    break;
                }
                out.clear();
                plain = Plain::default();
                col = columns.start;
                continue;
            }
            let start = out.len();
            let count = col < columns.end;
            let address = in_address(at);
            if !odd(c)
                && (!address || otl::outline::cp437_exact(c).is_some_and(|b| b > 32 && b != 127))
            {
                out.push(c);
            } else if address {
                plain.made += usize::from(count);
                let mut bytes = [0; 4];
                for b in c.encode_utf8(&mut bytes).bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            } else {
                let asked = || {
                    let form = chars.binary_search(&c).ok().and_then(|at| forms.get(at));
                    form.map(|form| &form[..])
                        .filter(|form| form.chars().all(|c| cp437_byte(c).is_some()))
                };
                match own_plain(c).or_else(asked) {
                    Some(form) => {
                        if count {
                            match form {
                                "?" => plain.lost += 1,
                                form if QUIET.contains(&form) => {}
                                _ => plain.made += 1,
                            }
                        }
                        out.push_str(form);
                    }
                    None => out.push(c),
                }
            }
            if columns.end != usize::MAX {
                col = out[start..].chars().fold(col, otl::outline::pasted_column);
            }
        }
        (out, plain)
    }

    /// What became of a paste, on the status line, and how many of its
    /// characters were made plain on the way.
    pub(super) fn say_pasted(&mut self, pasted: Result<Pasted, NotPasted>, plain: Plain) {
        let went_in = !matches!(pasted, Ok(Pasted::Nothing) | Err(_));
        self.say_what_became(pasted);
        // And what of it is not as it came.
        let count = |n: usize| match n {
            1 => "1 character".to_string(),
            n => format!("{n} characters"),
        };
        let changed = match (plain.made, plain.lost) {
            _ if !went_in => return,
            (0, 0) => return,
            (made, 0) => format!("{} made plain", count(made)),
            (0, lost) => format!("{} became ?", count(lost)),
            (made, lost) => format!("{} made plain, {lost} became ?", count(made)),
        };
        match self.message.is_empty() {
            true => self.say(changed),
            false => self.message = format!("{}; {changed}", self.message),
        }
    }

    /// Where a paste went when the outline does not show it, or why nothing
    /// of it was taken.
    fn say_what_became(&mut self, pasted: Result<Pasted, NotPasted>) {
        let lines = |n: usize| {
            if n == 1 {
                "1 line".to_string()
            } else {
                format!("{n} lines")
            }
        };
        let beyond = |beyond: bool| match beyond {
            true => format!(" (over {SKPLUS_NOTE_BYTES} bytes: SKPlus would cut it there)"),
            false => String::new(),
        };
        match pasted {
            Ok(Pasted::Imported) => self.say("Imported to the session clipboard"),
            Ok(Pasted::Nothing | Pasted::Field) => {}
            Ok(Pasted::AtCursor { beyond_skplus }) => {
                if beyond_skplus {
                    self.say(format!(
                        "Over {SKPLUS_NOTE_BYTES} bytes: SKPlus would cut the note there"
                    ));
                }
            }
            Ok(Pasted::InNote {
                lines: n,
                headline,
                too_long,
                beyond_skplus,
            }) => {
                let n = lines(n);
                let what = match (headline, too_long) {
                    (true, _) => format!("Pasted: the headline, and {n} into its note"),
                    (false, true) => {
                        format!("Too long for the headline: pasted {n} into its note")
                    }
                    (false, false) => format!("Pasted {n} into the note"),
                };
                self.say(what + &beyond(beyond_skplus));
            }
            Err(NotPasted::NoSuchChar(c)) => {
                let c = if c.is_control() {
                    format!("U+{:04X}", u32::from(c))
                } else {
                    c.to_string()
                };
                self.refuse(format!(
                    "Not pasted: an .otl file cannot hold the character {c}"
                ));
            }
            Err(NotPasted::ReadOnly) => self.refuse_read_only(),
            Err(NotPasted::FieldFull(_)) => self.refuse("Paste too long"),
            Err(NotPasted::NoteFull) => {
                self.refuse(format!("Not pasted: a note holds {MAX_NOTE_BYTES} bytes"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use std::fs;
    #[test]
    fn quoted_and_bracketed_long_links_survive_both_paste_paths() {
        for (i, (left, right)) in [("\"", "\"."), ("(", ")."), ("[", "]")]
            .into_iter()
            .enumerate()
        {
            for session in [false, true] {
                let (mut app, _scratch) = app(&format!("quoted-url-{i}-{session}"));
                let url = format!("https://example.org/{}", "x".repeat(300));
                let text = format!("see {left}{url}?q=1{right} next");
                keys(&mut app, "f9");
                if session {
                    app.ed.import_clipboard(&text).unwrap();
                    keys(&mut app, "ins");
                } else {
                    app.paste(&text);
                }
                assert!(app.query_review.is_some());
                keys(&mut app, "s");
                assert_eq!(app.ed.urls(), [url.as_str()], "{}", app.message);
                let note = app.ed.current().unwrap().note.as_ref().unwrap();
                let joined = String::from_utf8_lossy(note)
                    .split("\r\n")
                    .collect::<Vec<_>>()
                    .join(" ");
                assert_eq!(joined, text.replace("?q=1", ""));
                keys(&mut app, "a-bksp");
                assert!(app.ed.urls().is_empty());
            }
        }
    }

    #[test]
    fn fields_report_only_the_conversions_they_actually_take() {
        for (i, prompt) in ["c-k w", "c-q a", "f10"].into_iter().enumerate() {
            let (mut app, _scratch) = app(&format!("field-conversion-{i}"));
            app.plainer = Box::new(|chars| {
                Some(
                    chars
                        .iter()
                        .map(|&c| if c == '€' { "EUR" } else { "?" }.to_string())
                        .collect(),
                )
            });
            keys(&mut app, prompt);
            app.paste("\n\u{ad}\r\nabc🤔\n€");
            assert_eq!(app.message, "1 character became ?");
            assert!(draw(&mut app, 80, 3).rows[0].contains("1 character became ?"));
            keys(&mut app, "esc");
            if prompt == "f10" {
                app.clipboard = Box::new(|| Ok("€\n🤔".into()));
                keys(&mut app, "a-y");
                assert_eq!(app.message, "1 character made plain");
            } else {
                keys(&mut app, prompt);
                app.paste(&format!("€\t{}🤔", "x".repeat(246)));
                assert!(matches!(app.asking, Some(Asking::Truncate { .. })));
                keys(&mut app, "t");
                assert_eq!(app.message, "1 character made plain");
            }
        }
    }

    #[test]
    fn long_pasted_links_stay_on_one_line_and_keep_prose() {
        for (i, start) in ["", "f9", "ins", "append", "cr"].into_iter().enumerate() {
            let (mut app, _scratch) = app(&format!("link-tail-{i}"));
            let full = format!("https://{}", "x".repeat(300));
            let batch = format!("{full}\ntail");
            match start {
                "ins" => {
                    app.ed.import_clipboard(&batch).unwrap();
                    keys(&mut app, "f9 ins");
                }
                "cr" => {
                    keys(&mut app, "f9");
                    app.paste(&format!("{full}\rtail"));
                }
                "append" => {
                    keys(&mut app, "f9");
                    app.paste(&full);
                    keys(&mut app, "esc");
                    app.paste("tail\nmore");
                }
                _ => {
                    keys(&mut app, start);
                    app.paste(&batch);
                }
            }
            assert_eq!(app.ed.urls(), [full.as_str()], "{start}");
            let note = app.ed.current().unwrap().note.as_ref().unwrap();
            assert!(note.windows(full.len()).any(|w| w == full.as_bytes()));
            assert!(note.windows(4).any(|w| w == b"tail"));
        }
    }

    #[test]
    fn a_stored_long_link_survives_copy_cut_and_query_review() {
        let full = format!("https://{}", "x".repeat(488));
        for (i, copy) in ["kp+", "kp-"].into_iter().enumerate() {
            let (mut app, _scratch) = app(&format!("reinsert-link-{i}"));
            keys(&mut app, "f9");
            app.paste(&format!("{full}?q=1"));
            keys(&mut app, "k c-pgup f10 c-pgdn");
            keys(&mut app, copy);
            keys(&mut app, "esc down f9 ins");
            assert!(app.query_review.is_some());
            keys(&mut app, "s");
            assert_eq!(app.ed.urls(), [full.as_str()]);
            keys(&mut app, "c-pgup f10 c-pgdn kp+ esc down f9 ins");
            assert_eq!(app.ed.urls(), [full.as_str()]);
        }
    }

    #[test]
    fn wrapping_does_not_join_a_long_link_and_the_next_word() {
        for width in [300, 496] {
            let full = format!("https://{}", "x".repeat(width - 8));
            for (i, keys_before) in ["f9", ""].into_iter().enumerate() {
                let (mut app, _scratch) = app(&format!("wrapped-link-{width}-{i}"));
                keys(&mut app, keys_before);
                app.paste(&format!("{full} tail\nmore"));
                assert_eq!(app.ed.urls(), [full.as_str()]);
                assert!(app
                    .ed
                    .current()
                    .unwrap()
                    .note
                    .as_ref()
                    .unwrap()
                    .windows(4)
                    .any(|w| w == b"tail"));
            }
        }
    }

    #[test]
    fn adjacent_links_stay_separate_without_cutting() {
        for (i, session) in [true, false].into_iter().enumerate() {
            let (mut app, _scratch) = app(&format!("separate-links-{i}"));
            let full = format!("https://{}", "x".repeat(300));
            let batch = format!("{full}\nhttps://b.example");
            keys(&mut app, "f9");
            if session {
                app.ed.import_clipboard(&batch).unwrap();
                keys(&mut app, "x home f10 right ins");
            } else {
                app.paste(&batch);
            }
            assert_eq!(app.ed.urls(), [&full, "https://b.example"]);
            keys(&mut app, "a-bksp");
            assert!(app.ed.urls().is_empty());
        }
    }

    #[test]
    fn a_rejected_or_canceled_insert_keeps_the_find_continuation() {
        let (mut app, _scratch) = app("continuation");
        keys(&mut app, "f9 x x esc home f10 x f3 esc");
        app.ed.import_clipboard("https://a.test/?q=1").unwrap();
        keys(&mut app, "ins esc f3");
        assert_eq!(app.ed.note().unwrap().line_and_col(), (1, 2));
    }

    #[test]
    fn url_pastes_follow_normal_routing() {
        let (mut app, _scratch) = app("url-paste");
        // A single URL line goes into the headline at the cursor.
        app.paste("https://a.example/x\n");
        assert!(app.asking.is_none() && app.query_review.is_none());
        assert_eq!(app.message, "");
        assert_eq!(app.ed.current().unwrap().text, b"https://a.example/xA top");
        // A single local path does too.
        keys(&mut app, "end");
        app.paste("~/file");
        assert_eq!(
            app.ed.current().unwrap().text,
            b"https://a.example/xA top~/file"
        );
        // Several lines go into the note of the headline that has text.
        app.paste("https://b.example\nhttp://c.example");
        assert_eq!(app.message, "Pasted 2 lines into the note");
        assert_eq!(app.ed.urls(), ["https://b.example", "http://c.example"]);
        // The next key edits the headline, with no destination question.
        keys(&mut app, "home y");
        assert_eq!(
            app.ed.current().unwrap().text,
            b"yhttps://a.example/xA top~/file"
        );
        app.paste("see http://f.example");
        assert_eq!(
            app.ed.current().unwrap().text,
            b"ysee http://f.examplehttps://a.example/xA top~/file"
        );
        // In an open note a URL goes at the cursor.
        app.ed = Editor::new();
        keys(&mut app, "f9");
        app.paste("http://g.example");
        assert!(app.asking.is_none());
        assert_eq!(app.ed.urls(), ["http://g.example"]);
    }

    #[test]
    fn link_lists_follow_normal_multiline_paste_rules() {
        let (mut app, _scratch) = app("url-list");
        app.ed = Editor::new();
        // Terminal paste on a blank headline: the first line becomes the
        // headline if it fits, and the rest goes into its note.
        app.paste("https://a.example https://b.example\n~/file");
        assert_eq!(
            app.ed.current().unwrap().text,
            b"https://a.example https://b.example"
        );
        assert_eq!(app.ed.urls(), ["~/file"]);
        keys(&mut app, "a-bksp");
        assert_eq!(app.ed.current().unwrap().text, b"");
        assert!(app.ed.current().unwrap().note.is_none());

        // Query review applies before multiline placement; canceling changes
        // nothing.
        let links = "https://one.example/x?a=1#top\nhttps://two.example/?b=2";
        app.paste(links);
        keys(&mut app, "s esc");
        assert!(!app.ed.changed());
        app.paste(links);
        keys(&mut app, "s k");
        assert!(app.asking.is_none() && app.query_review.is_none());
        assert_eq!(app.ed.current().unwrap().text, b"https://one.example/x#top");
        assert_eq!(app.ed.urls(), ["https://two.example/?b=2"]);
        keys(&mut app, "a-bksp");
        assert_eq!(app.ed.current().unwrap().text, b"");
        assert!(app.ed.current().unwrap().note.is_none());

        // Session insert of one URL goes into the headline at the cursor;
        // several lines are refused there as for any other text.
        app.ed.import_clipboard("https://d.example").unwrap();
        keys(&mut app, "ins");
        assert_eq!(app.ed.current().unwrap().text, b"https://d.example");
        keys(&mut app, "a-bksp home");
        app.ed
            .import_clipboard("https://e.example\n~/other")
            .unwrap();
        keys(&mut app, "ins");
        assert_eq!(app.message, "Paste multiline text into a note");
        assert!(!app.ed.changed());
    }

    #[test]
    fn query_preview_colors_only_what_strip_removes() {
        let (mut app, _scratch) = app("query-preview");
        app.ed
            .import_clipboard("https://example.org/clip/1777?view_id=1#top")
            .unwrap();
        keys(&mut app, "ins");
        let prefix = "1/1 example.org/clip/1777";
        let query = "?view_id=1";
        let expected = format!("{prefix}{query}#top");
        for colors in [Some(DARK), Some(LIGHT), None] {
            app.look = Look::new(colors);
            let width = expected.len() as u16;
            let (buffer, _) = cells(&mut app, width, 3);
            assert_eq!(draw(&mut app, width, 3).rows[1], expected);
            let amber = app.look.changed.fg.unwrap();
            let highlighted = where_cells(&buffer, |cell| cell.fg == amber);
            let start = prefix.len() as u16;
            assert_eq!(
                highlighted,
                (start..start + query.len() as u16)
                    .map(|x| (x, 1))
                    .collect::<Vec<_>>()
            );
            for at in highlighted {
                assert!(buffer[at].modifier.contains(Modifier::BOLD));
            }
        }
        let small = draw(&mut app, 20, 3);
        assert!(small.rows[1].contains("…?view"));
        keys(&mut app, "s");
        assert_eq!(
            app.ed.current().unwrap().text,
            b"https://example.org/clip/1777#topA top"
        );
        assert_eq!(app.ed.urls(), Vec::<String>::new());
    }

    #[test]
    fn a_pasted_url_can_go_in_without_its_query_string() {
        let (mut app, _scratch) = app("url-query");
        let shop = "https://shop.example/item/123?tag=abc-20&ref=sr_1_3#details";
        app.paste(shop);
        let shown = draw(&mut app, 80, 6);
        assert!(shown.rows[0].contains("S strip  K/Enter keep"));
        assert_eq!(
            shown.rows[1],
            "1/1 shop.example/item/123?tag=abc-20&ref=sr_1_3#details"
        );
        keys(&mut app, "x");
        assert!(!app.ed.changed());
        keys(&mut app, "s");
        assert!(app.asking.is_none());
        assert_eq!(
            app.ed.current().unwrap().text,
            b"https://shop.example/item/123#detailsA top"
        );
        assert_eq!(app.ed.urls(), Vec::<String>::new());
        assert!(app.message.contains("22 characters removed from URLs"));
        keys(&mut app, "a-bksp");
        assert_eq!(app.ed.current().unwrap().text, b"A top");

        // Keeping writes the URL into the headline with its query.
        app.paste(shop);
        keys(&mut app, "enter");
        assert_eq!(
            app.ed.current().unwrap().text,
            format!("{shop}A top").as_bytes()
        );
        assert_eq!(app.ed.urls(), Vec::<String>::new());
        keys(&mut app, "a-bksp");

        app.paste("https://a.example/x?");
        keys(&mut app, "s");
        assert_eq!(app.ed.current().unwrap().text, b"https://a.example/xA top");
        assert!(
            app.message.contains("Removed 1 character")
                || app.message.contains("1 character removed")
        );
        keys(&mut app, "a-bksp");

        // In an open note the reviewed URL goes at the cursor, cut into lines.
        let long = format!("https://b.example/{}?utm_source=x", "y".repeat(300));
        keys(&mut app, "f9");
        app.paste(&long);
        let shown = draw(&mut app, 58, 6);
        assert!(shown.rows[1].contains("b.example/"));
        assert!(shown.rows[1].contains("?utm_source=x"));
        keys(&mut app, "s");
        assert_eq!(app.ed.urls(), [long.split_once('?').unwrap().0]);
        keys(&mut app, "esc");

        // Fragments and local paths have no query to review.
        for whole in [
            "https://c.example/#top?tab=1",
            "file:///tmp/what?.txt",
            "~/notes/what?.txt",
        ] {
            app.ed = Editor::new();
            app.paste(whole);
            assert!(app.query_review.is_none());
            assert!(app.asking.is_none());
            assert_eq!(app.ed.current().unwrap().text, whole.as_bytes());
        }
    }

    #[test]
    fn always_applies_to_later_matches_and_saved_rules_beat_rest() {
        let (mut app, _scratch) = app("url-always");
        let path = app.url_rules.clone().unwrap();
        let video = "https://www.youtube.com/watch?list=abc&v=123#clip";
        let shop = "https://www.amazon.com/dp/ITEM?tag=abc#details";
        let search = "https://www.amazon.com/s?q=books";
        app.paste(&format!(
            "{video}\n{shop}\nhttp://WWW.AMAZON.COM/dp/ANOTHER?x=1\n{search}"
        ));
        keys(&mut app, "n c-a a-k a");
        assert_eq!(draw(&mut app, 80, 6).rows[1], "www.youtube.com/watch");
        keys(&mut app, "enter esc r");
        assert!(draw(&mut app, 20, 3).rows[0].contains("Rest"));
        keys(&mut app, "esc A K a");
        assert_eq!(draw(&mut app, 80, 6).rows[1], "www.amazon.com/dp/ITEM");
        keys(&mut app, "tab");
        assert_eq!(draw(&mut app, 80, 6).rows[1], "www.amazon.com/dp/*");
        keys(&mut app, "tab");
        assert_eq!(draw(&mut app, 80, 6).rows[1], "www.amazon.com/dp/ITEM");
        keys(&mut app, "tab s");
        assert!(draw(&mut app, 80, 6).rows[2].contains("4/4 www.amazon.com/s?q=books"));
        assert!(!app.ed.changed() && !path.exists());
        keys(&mut app, "k");
        assert_eq!(
            app.ed.urls(),
            [
                video,
                "https://www.amazon.com/dp/ITEM#details",
                "http://WWW.AMAZON.COM/dp/ANOTHER",
                search
            ]
        );
        let saved = "keep www.youtube.com/watch\nstrip www.amazon.com/dp/*\n";
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for (answers, expected) in [("R S", "https://www.amazon.com/s"), ("r k", search)] {
            keys(&mut app, "a-bksp");
            assert!(!app.ed.changed());
            app.paste(&format!("{search}\n{video}\n{shop}"));
            keys(&mut app, answers);
            assert_eq!(
                app.ed.urls(),
                [expected, video, "https://www.amazon.com/dp/ITEM#details"]
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        }
    }

    #[test]
    fn insert_and_terminal_paste_reload_rules_and_leave_the_clipboard_intact() {
        let (mut app, _scratch) = app("url-reload");
        let path = app.url_rules.clone().unwrap();
        app.paste("https://a.example/p?first");
        keys(&mut app, "a s a-bksp");
        let original = "See http://A.example/p?x=1#frag.";
        app.ed.import_clipboard(original).unwrap();
        keys(&mut app, "f9 ins");
        assert!(app.query_review.is_none());
        assert_eq!(
            app.ed.headlines()[0].note.as_deref(),
            Some(&b"See http://A.example/p#frag."[..])
        );
        keys(&mut app, "a-bksp c-c");
        assert_eq!(app.copied.as_deref(), Some(original));
        fs::write(&path, "keep a.example/p\n").unwrap();
        app.paste(original);
        assert!(app.query_review.is_none());
        assert_eq!(
            app.ed.headlines()[0].note.as_deref(),
            Some(original.as_bytes())
        );
        keys(&mut app, "a-bksp");
        fs::write(&path, "# removed\n").unwrap();
        app.refuse("Previous error");
        app.paste(original);
        assert!(app.query_review.is_some());
        keys(&mut app, "a k");
        assert_eq!(app.message, "Saved 1 URL rule");
        assert!(!app.refused);
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "# removed\nkeep a.example/p\n"
        );
    }

    #[test]
    fn canceled_or_failed_pastes_never_save_choices() {
        let (mut app, _scratch) = app("url-cancel");
        let path = app.url_rules.clone().unwrap();
        app.paste("https://one/a?q https://two/b?q");
        keys(&mut app, "a k a tab esc esc");
        assert!(app.query_review.is_none());
        assert!(!app.ed.changed() && !path.exists());

        let long = format!("https://shop/dp/{}?tag=abc", "x".repeat(MAX_HEADLINE_CHARS));
        app.paste(&long);
        keys(&mut app, "a");
        assert!(app.rule_clipped(80, 6));
        assert!(draw(&mut app, 20, 3).rows[0].contains("Resize"));
        keys(&mut app, "tab");
        assert!(!app.rule_clipped(20, 3));
        assert_eq!(draw(&mut app, 20, 3).rows[1], "shop/dp/*");
        keys(&mut app, "s");
        assert!(app.message.contains("Not pasted"), "{}", app.message);
        assert!(!app.ed.changed() && !path.exists());
    }

    #[test]
    fn malformed_or_conflicting_rules_leave_the_paste_and_file_intact() {
        let (mut app, _scratch) = app("url-conflict");
        let path = app.url_rules.clone().unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        app.paste("https://one/a?q https://two/b?q");
        keys(&mut app, "a s");
        fs::write(&path, "strip two/b").unwrap();
        keys(&mut app, "a k");
        assert!(draw(&mut app, 20, 3).rows[0].contains("Rules unsaved"));
        assert!(app.message.contains("rule changed during paste"));
        assert_eq!(
            app.ed.current().unwrap().text,
            b"https://one/a https://two/b?qA top"
        );
        assert_eq!(app.ed.urls(), Vec::<String>::new());
        assert_eq!(fs::read_to_string(&path).unwrap(), "strip two/b");
        let bad = "strip one/a\nkeep two/*/oops\n";
        fs::write(&path, bad).unwrap();
        app.ed = Editor::new();
        app.paste("https://one/a?x");
        assert!(draw(&mut app, 80, 6).rows[2].contains("invalid rule on line 2"));
        keys(&mut app, "k");
        assert_eq!(app.ed.current().unwrap().text, b"https://one/a?x");
        assert!(draw(&mut app, 20, 3).rows[0].contains("Rule error"));
        assert!(app.message.contains("Cannot read url-rules"));
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }

    #[test]
    fn independent_rule_updates_merge_without_duplication() {
        let (mut app, _scratch) = app("url-concurrent");
        let path = app.url_rules.clone().unwrap();
        app.paste("https://one/a?q https://two/b?q");
        keys(&mut app, "a k");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "# another session\nkeep one/a\nstrip other/c").unwrap();
        keys(&mut app, "a s");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# another session\nkeep one/a\nstrip other/c\nstrip two/b\n"
        );
        assert_eq!(
            app.ed.current().unwrap().text,
            b"https://one/a?q https://two/bA top"
        );
        app.ed = Editor::new();
        app.paste("https://other/item*blue?x=1");
        assert!(!draw(&mut app, 80, 6).rows[0].contains("A always"));
        keys(&mut app, "a esc");
        assert!(app.query_review.is_none());
        assert_eq!(app.ed.current().unwrap().text, b"");
        fs::write(&path, "strip other/*").unwrap();
        app.paste("https://other/item*blue?x=1");
        assert!(app.query_review.is_none());
        assert_eq!(app.ed.current().unwrap().text, b"https://other/item*blue");
        app.ed = Editor::new();
        app.paste("https://user:pass@other/c?x=1");
        keys(&mut app, "a");
        assert!(draw(&mut app, 80, 6).rows[1].contains("1/1"));
        keys(&mut app, "s");
        assert!(!fs::read_to_string(&path).unwrap().contains("pass"));
        assert_eq!(app.ed.current().unwrap().text, b"https://user:pass@other/c");
    }

    #[test]
    fn pasted_queries_are_reviewed_in_order_and_the_paste_is_one_edit() {
        let (mut app, _scratch) = app("mixed-queries");
        keys(&mut app, "f9");
        let text = "See (https://a.example/x?a=1#top), https://b.example/x?b=2, and https://c.example/x?c=3.";
        let original = app.ed.to_otl().unwrap();
        for (answers, expected) in [
            ("s r k", "See (https://a.example/x#top), https://b.example/x?b=2, and https://c.example/x?c=3."),
            ("k r s", "See (https://a.example/x?a=1#top), https://b.example/x, and https://c.example/x."),
            ("r s", "See (https://a.example/x#top), https://b.example/x, and https://c.example/x."),
            ("r k", text),
        ] {
            app.paste(text);
            let shown = draw(&mut app, 20, 3);
            assert!(shown.rows[0].contains("S strip  K keep"));
            assert!(shown.rows[1].contains("A always  R rest"));
            assert!(shown.rows[2].contains("1/3"));
            assert_eq!(app.ed.to_otl().unwrap(), original);
            keys(&mut app, answers);
            assert!(app.query_review.is_none());
            let note = app.ed.headlines()[0].note.clone().unwrap();
            let note = String::from_utf8(note).unwrap();
            assert_eq!(note.trim_end_matches("\r\n").replace("\r\n", " "), expected);
            keys(&mut app, "a-bksp");
            assert_eq!(app.ed.to_otl().unwrap(), original);
        }
        app.paste(text);
        keys(&mut app, "s");
        assert!(draw(&mut app, 80, 6).rows[2].contains("2/3 b.example/x"));
        app.paste("another paste");
        keys(&mut app, "esc");
        assert!(app.query_review.is_none());
        assert_eq!(app.ed.to_otl().unwrap(), original);

        app.plainer = Box::new(|chars| {
            assert_eq!(chars, ['“', '”']);
            Some(vec!["\"".into(), "\"".into()])
        });
        app.paste("See “https://a.example/x?a=1#top”.");
        keys(&mut app, "s");
        assert_eq!(
            app.ed.headlines()[0].note.as_deref(),
            Some(&b"See \"https://a.example/x#top\"."[..])
        );
        keys(&mut app, "a-bksp");

        // A paste into a search field leaves the query as part of the search.
        keys(&mut app, "f10");
        app.paste("https://a.example/x?a=1");
        assert!(app.query_review.is_none());
        assert!(draw(&mut app, 80, 6).rows[0].contains("Arg: https://a.example/x?a=1"));
    }

    #[test]
    fn insert_reviews_urls_without_changing_the_session_clipboard() {
        let (mut app, scratch) = app("insert-url");
        let url = format!("https://a.example/{}?q=1#top", "x".repeat(300));
        let original = url.clone();
        app.clipboard = Box::new(move || Ok(format!("{original}\r\n")));
        keys(&mut app, "c-v");
        assert!(app.query_review.is_none() && app.asking.is_none());
        keys(&mut app, "ins");
        assert!(app.query_review.is_some() && !app.ed.changed());
        keys(&mut app, "s");
        assert!(app.asking.is_none());
        assert_eq!(
            app.ed.current().unwrap().text,
            format!("{}A top", url.replace("?q=1", "")).as_bytes()
        );
        assert_eq!(app.ed.urls(), Vec::<String>::new());
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        keys(&mut app, "a-bksp c-c");
        assert_eq!(app.copied.take(), Some(url.clone()));
        assert!(!app.ed.changed());
        keys(&mut app, "f9 ins k");
        assert!(app.asking.is_none());
        assert_eq!(app.ed.urls(), [url]);
        keys(&mut app, "a-bksp");
        assert!(!app.ed.changed());
        let long = format!("https://b.example/{}", "y".repeat(300));
        app.ed.import_clipboard(&format!("  {long} ")).unwrap();
        keys(&mut app, "a b c home right f10 right ins");
        assert_eq!(app.ed.urls(), [long]);
        keys(&mut app, "a-bksp");
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"abc"[..]));
    }

    #[test]
    fn query_review_keeps_original_note_bytes_outside_stripped_queries() {
        let (mut app, _scratch) = app("insert-note-bytes");
        // A real note can have tabs that display as spaces. The CP437 é
        // takes two UTF-8 bytes in the preview but only one in the note.
        let original = b"\x82\thttps://a.example/?x=1\r\nhttps://b.example/?y=2";
        keys(&mut app, "f9");
        app.ed
            .paste("é https://a.example/?x=1\nhttps://b.example/?y=2")
            .unwrap();
        keys(&mut app, "esc");
        let mut bytes = app.ed.to_otl().unwrap();
        let at = bytes.windows(3).position(|w| w == b"\x82 h").unwrap();
        bytes[at + 1] = b'\t';
        app.ed = Editor::from_otl(&bytes).unwrap();
        keys(&mut app, "f9 kp-center");
        for _ in 0..original.len() - 1 {
            keys(&mut app, "right");
        }
        keys(&mut app, "kp+ esc down f9 ins r k");
        assert_eq!(
            app.ed.current().unwrap().note.as_deref(),
            Some(&original[..])
        );
        keys(&mut app, "a-bksp ins r s");
        assert_eq!(
            app.ed.current().unwrap().note.as_deref(),
            Some(&b"\x82\thttps://a.example/\r\nhttps://b.example/"[..])
        );
    }

    #[test]
    fn terminal_links_respect_arg_forms_and_encode_addresses_exactly() {
        for (i, (start, review)) in [
            ("", true),
            ("f10 right", false),
            ("f10", false),
            ("f10 x", false),
        ]
        .into_iter()
        .enumerate()
        {
            let (mut app, _scratch) = app(&format!("terminal-links-{i}"));
            keys(&mut app, start);
            app.paste("https://a.example/—’é?q=1");
            assert_eq!(app.query_review.is_some(), review);
            if review {
                keys(&mut app, "s");
                assert_eq!(
                    app.ed.current().unwrap().text,
                    [
                        &b"https://a.example/%E2%80%94%E2%80%99"[..],
                        &[0x82],
                        b"A top"
                    ]
                    .concat()
                );
                assert_eq!(app.ed.urls(), Vec::<String>::new());
                assert!(!app.ed.argument_active());
            } else {
                assert!(app.ed.argument_field().unwrap().text.ends_with(b"?q=1"));
                assert_eq!(app.ed.current().unwrap().text, b"A top");
            }
        }
    }

    #[test]
    fn insert_url_choices_respect_selections_fields_and_cancel() {
        let (mut app, _scratch) = app("insert-choice");
        app.ed.import_clipboard("https://a.example").unwrap();
        keys(&mut app, "kp-center right ins");
        assert!(app.asking.is_none());
        assert_eq!(app.ed.current().unwrap().text, b"https://a.example top");
        assert_eq!(app.ed.urls(), Vec::<String>::new());
        assert!(!app.ed.argument_active());
        keys(&mut app, "a-bksp home");
        assert_eq!(app.ed.current().unwrap().text, b"A top");
        assert!(app.ed.urls().is_empty());
        let text = "https://b.example/?x=1 and https://c.example/?y=1";
        app.ed.import_clipboard(text).unwrap();
        keys(&mut app, "f10 ins");
        assert_eq!(app.ed.argument_field().unwrap().text, text.as_bytes());
        assert!(app.query_review.is_none());
        keys(&mut app, "esc f10 right ins s esc");
        assert!(app.ed.argument_active());
        assert_eq!(app.ed.current().unwrap().text, b"A top");
        keys(&mut app, "ins r s");
        assert_eq!(
            app.ed.current().unwrap().text,
            b"https://b.example/ and https://c.example/ top"
        );
        keys(&mut app, "a-bksp c-c");
        assert_eq!(app.copied.as_deref(), Some(text));
        assert_eq!(app.ed.current().unwrap().text, b"A top");
    }
    #[test]
    fn truncating_an_offered_replacement_requires_confirmation() {
        let (mut app, _scratch) = app("offered-paste");
        keys(&mut app, "c-q a A enter z enter q c-q a enter");
        let before = app.ed.prompt().cloned();
        assert!(matches!(&before,Some(Prompt::Replace{with:Some(f),..}) if f.offered()));
        app.paste(&format!("{} ", "b".repeat(254)));
        let screen = draw(&mut app, 20, 3);
        assert!(screen.rows[0].contains("T truncate"));
        assert!(screen.rows[2].contains("254 fit"));
        keys(&mut app, "enter");
        assert_eq!(app.ed.prompt(), before.as_ref());
        app.paste(&"b".repeat(255));
        keys(&mut app, "t");
        assert!(
            matches!(app.ed.prompt(),Some(Prompt::Replace{with:Some(f),..}) if f.text==vec![b'b';254])
        );
        app.paste("x");
        assert!(matches!(app.asking, Some(Asking::Truncate { room: 0, .. })));
    }
    #[test]
    fn paste_shortening_requires_an_explicit_t() {
        let (mut app, _scratch) = app("truncate-field");
        for prompt in ["c-q a", "c-k w"] {
            keys(&mut app, prompt);
            keys(&mut app, "a");
            let before = app.ed.prompt().cloned();
            for cancel in ["enter", "esc"] {
                app.paste(&"b".repeat(254));
                assert!(matches!(
                    app.asking,
                    Some(Asking::Truncate { room: 253, .. })
                ));
                keys(&mut app, cancel);
                assert_eq!(app.ed.prompt(), before.as_ref());
            }
            app.paste(&"b".repeat(254));
            keys(&mut app, "t");
            let field = match app.ed.prompt().unwrap() {
                Prompt::Write { name, .. } => name,
                Prompt::Replace { text, .. } => text,
                _ => unreachable!(),
            };
            assert_eq!(field.text.len(), 254);
            assert_eq!(field.text[0], b'a');
            keys(&mut app, "esc");
        }
    }
}
