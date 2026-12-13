//! The editor's screen and its loop: draw the window, take a key, do what it says.

use crate::file::{is_outline, OutlineFile, Save};
use crate::term::{self, Colors, Rgb, Session};
use crossterm::event::{self, Event};
use otl::command::{Command as EditorCommand, Form};
use otl::key::{Base, Key, KeyGroup};
use otl::lost::{self, Lost};
use otl::note::{MAX_LINE_CHARS, MAX_NOTE_BYTES, SKPLUS_NOTE_BYTES};
use otl::outline::{
    cp437_byte, screen_char, Back, Editor, Headline, Hoisted, NotPasted, Notice, Outcome, Pasted,
    Portion, Prompt, Wiki, MARK_CLOSED, MARK_NOTE,
};
use otl::search::{self, Direction};
use otl::tag::{self, Clock, Filter};
use otl::url::{self, is_url};
use otl::versions::local;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::Position;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::ops::Range;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

/// Resume the original command after a confirmed overwrite.
#[derive(Debug, PartialEq)]
enum AfterSave {
    Stay,
    Leave,
    Switch(PathBuf),
}

/// A question on the status line.
#[derive(Debug, PartialEq)]
enum Asking {
    /// Tell reads a key or a two-key sequence. Other questions take Y or N.
    Tell { first: Option<Key>, prompt: String },
    /// `c-k q` with changes not saved.
    Abandon,
    /// The file is no longer what otled read or wrote.
    Overwrite(AfterSave),
    /// `f2` on a WikiWord that no headline begins with (`App::wiki_word`):
    /// Y makes the headline, at the outline's end.
    MakeHeadline,
}

/// Keep the destination with each row, separate from its display text.
#[derive(Debug, Clone, PartialEq)]
enum Listed {
    Url(String),
    Headline(usize, String),
    Outline(PathBuf, String, Option<SystemTime>),
}

impl Listed {
    fn text(&self) -> &str {
        match self {
            Listed::Url(text) | Listed::Headline(_, text) | Listed::Outline(_, text, _) => text,
        }
    }

    // Capture metadata once per picker. Equal or unknown times sort by name.
    fn sort_outlines(items: &mut [Self], by_name: bool) {
        items.sort_by_cached_key(|item| {
            let Self::Outline(path, _, modified) = item else {
                unreachable!()
            };
            let name = path.file_name().unwrap_or_default();
            let time = if by_name { None } else { *modified };
            (Reverse(time), name.to_ascii_lowercase(), name.to_owned())
        });
    }
}

#[derive(PartialEq)]
enum PasteSource {
    Terminal,
    // Query ranges to remove from the original clipboard bytes on Insert.
    Session(Vec<Range<usize>>),
}

/// A paste awaiting choices. All ranges refer to the original pasted text.
struct QueryReview {
    source: PasteSource,
    text: String,
    queries: Vec<(Range<usize>, Range<usize>)>,
    next: usize,
    strip: Vec<Range<usize>>,
}

impl QueryReview {
    fn preview(&self, width: usize, query_style: Style) -> Line<'static> {
        let (url, query) = &self.queries[self.next];
        let count = format!("{}/{} ", self.next + 1, self.queries.len());
        let room = width.saturating_sub(count.len());
        let address = &self.text[url.start..query.start];
        let address = address.split_once("://").map_or(address, |(_, host)| host);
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

/// What a pasted URL is called: a local path is a path.
fn kind(url: &str) -> &'static str {
    match url.starts_with('/') || url.starts_with("~/") {
        true => "path",
        false => "URL",
    }
}

/// The mark of a note that holds a URL, drawn in the place of the note's mark.
const LINK_AS_DRAWN: char = '↗';

/// What the status line says while the Search Options are up.
const OPTIONS_KEYS: &str = "Search Options: up, down; enter changes, esc goes back";

/// What the status line says while the list of a note's URLs is up.
const URL_LIST_KEYS: &str = "URLs: up, down; enter opens, c-c copies, esc goes back";
/// And of the headlines that begin with a WikiWord.
const HEADLINE_LIST_KEYS: &str = "Headlines: up, down; enter goes there, esc goes back";

/// What the status line says while the list of filters is up.
const FILTER_KEYS: &str = "Filters: up, down; enter or a letter runs one, esc goes back";

/// As in k_edit, show the direction and put slashes around regular expressions.
/// The result comes first so a long search cannot hide a miss.
fn find_message(direction: Direction, text: &str, regex: bool, found: bool) -> String {
    let sign = match direction {
        Direction::Forward => '+',
        Direction::Backward => '-',
    };
    let result = if found { "Found" } else { "Not found" };
    let quote = if regex { '/' } else { '"' };
    let mut message = format!("{sign}{result} {quote}");
    message.extend(text.chars().map(|c| match c {
        '\t' => '→',
        c if c.is_ascii_control() => screen_char(c as u8),
        c => c,
    }));
    message.push(quote);
    message
}

/// What the saves took away, listed in the outline's place (`a-h`).
struct LostList {
    rows: Vec<Lost>,
    chosen: usize,
    /// For each row: the outline has a headline with its text again (and, for
    /// a note that lost lines, with that note).
    again: Vec<bool>,
    /// Arg input and the saved term use the same CP437 bytes as the rows.
    typing: Option<Vec<u8>>,
    prefix: Option<Key>,
    /// The text that was last looked for, for `f3` and `f4`.
    find: Vec<u8>,
}

impl LostList {
    /// Find the first matching row in the given search order.
    fn find_row(
        &mut self,
        mut rows: impl Iterator<Item = usize>,
        options: &search::Options,
    ) -> bool {
        if let Some(row) = rows.find(|&row| self.rows[row].has(&self.find, options)) {
            self.chosen = row;
            true
        } else {
            false
        }
    }
}

/// The rows of the list of what the saves took away, as text: when the save
/// was (`20261205_1402`, the date and the time to the minute), the headline's
/// text, what went with it, and what it was under. The text has the room that
/// the rest leaves, and at least 10 columns.
fn lost_rows(rows: &[Lost], width: usize) -> Vec<String> {
    let text = |text: &[u8]| -> String { text.iter().map(|&b| screen_char(b)).collect() };
    let when = |row: &Lost| -> String {
        // Of a kept version's name, the seconds are left out.
        let stamped = row.when.len() >= 15 && row.when.as_bytes()[8] == b'_';
        row.when
            .chars()
            .take(if stamped { 13 } else { 20 })
            .collect()
    };
    let with = |row: &Lost| -> String {
        let notes = match row.notes() {
            1 => "1 note".to_string(),
            notes => format!("{notes} notes"),
        };
        match (row.note_only, row.below(), row.notes()) {
            (true, ..) => "old note".to_string(),
            (false, 0, 0) => String::new(),
            (false, 0, _) => "note".to_string(),
            (false, below, 0) => format!("and {below} below"),
            (false, below, _) => format!("and {below} below, {notes}"),
        }
    };
    let under = |row: &Lost| match &row.under {
        Some(parent) => format!("under: {}", text(parent)),
        None => "top level".to_string(),
    };
    let widest = |of: &dyn Fn(&Lost) -> usize| rows.iter().map(of).max().unwrap_or(0);
    let len = |s: String| s.chars().count();
    let when_width = widest(&|row| len(when(row)));
    let with_width = widest(&|row| len(with(row)));
    let under_width = widest(&|row| len(under(row))).min(24);
    let rest = 2 + when_width + 3 + 3 + with_width + 3 + under_width;
    let text_width = widest(&|row| row.lines[0].text.len())
        .min(width.saturating_sub(rest))
        .max(10);
    let row = |row: &Lost| {
        let said: String = text(&row.lines[0].text).chars().take(text_width).collect();
        let line = format!(
            "  {:when_width$}   {said:text_width$}   {:with_width$}   {}",
            when(row),
            with(row),
            under(row)
        );
        line.trim_end().to_string()
    };
    rows.iter().map(row).collect()
}

/// A headline's text for the status line: its start, if it is long.
fn named(text: &[u8]) -> String {
    let shown: String = text.iter().take(40).map(|&b| screen_char(b)).collect();
    match text.len() > 40 {
        true => format!("{}...", shown.trim_end()),
        false => shown,
    }
}

/// What a URL is handed to, to be opened.
type Opener = Box<dyn FnMut(&str) -> io::Result<()>>;

/// Hand a URL or a file's path to the desktop, which opens it: an address in
/// the browser, a file with the program it has for that kind of file, a folder
/// in its file manager. otled does not wait for that, and nothing of it
/// reaches the terminal.
#[cfg_attr(test, allow(dead_code))]
fn xdg_open(url: &str) -> io::Result<()> {
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Someone has to take its end, or it stays behind as a dead process.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// What the status line asks while `c-k w` waits for the name of the new
/// file: which part of the outline goes there.
fn write_asks(what: Portion) -> &'static str {
    match what {
        Portion::Block => "Write the block to:",
        Portion::Hoisted => "Write the hoisted headlines to:",
        Portion::Whole => "Write the whole outline to:",
    }
}

/// Desktop text for Ctrl+V or Alt+Y, or an error for the status line.
type Clipboard = Box<dyn FnMut() -> Result<String, String>>;

/// What knows the plain forms of characters that an .OTL file cannot hold,
/// for a paste: for each character asked about its form in plain ASCII, `?`
/// if it knows none. Nothing at all if it cannot be asked.
type Plainer = Box<dyn FnMut(&[char]) -> Option<Vec<String>>>;

/// How many characters of a paste were given a plain form that the status
/// line is to tell of (`made`: not the quotes, dashes and spaces, `QUIET`),
/// and how many had none and are `?` (`lost`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Plain {
    made: usize,
    lost: usize,
}

/// The plain form that otled itself has for a pasted character, ahead of
/// `iconv`, which has none for these or another: `,,` for the low quote, `?`
/// for the marks of feet and inches, `-` for the hyphen that shows only
/// where a line breaks. And a space that does not break is a space.
fn own_plain(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{201e}' | '\u{2033}' | '\u{2036}' | '\u{275d}' | '\u{275e}' | '\u{301d}'
        | '\u{301e}' | '\u{301f}' | '\u{2dd}' | '\u{2ba}' | '\u{2ee}' => "\"",
        '\u{201a}' | '\u{2032}' | '\u{2035}' | '\u{275b}' | '\u{275c}' | '\u{2b9}' | '\u{2bb}' => {
            "'"
        }
        '\u{fe58}' | '\u{2043}' => "-",
        // The soft hyphen, and the marks that join letters or part them.
        '\u{ad}' | '\u{200c}' | '\u{200d}' => "",
        '\u{a0}' | '\u{2007}' => " ",
        _ => return None,
    })
}

/// The plain forms that the status line says nothing of: a quote, a dash, a
/// space or an ellipsis is what it was, to the reader.
const QUIET: [&str; 6] = ["\"", "'", "-", " ", "", "..."];

/// How long `iconv` has to answer.
const PLAIN_WAIT: Duration = Duration::from_secs(2);

/// The plain forms of characters, from `iconv`, the C library's own tool,
/// which every Linux has. It is asked to write the characters in ASCII as
/// well as it can (`//TRANSLIT`), one to a line: it answers `"` for each kind
/// of double quote, `EUR` for the euro sign, nothing for a space without
/// width, and `?` where it knows no plain form. Which forms it knows goes by
/// the locale that otled was started in. Nothing if it is not there, gives
/// no answer in time, or answers with other than one line for each.
fn iconv_plain(chars: &[char]) -> Option<Vec<String>> {
    let mut child = Command::new("iconv")
        .args(["-f", "UTF-8", "-t", "ASCII//TRANSLIT"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let (mut ask, mut out) = (child.stdin.take()?, child.stdout.take()?);
    let asked: String = chars.iter().flat_map(|&c| [c, '\n']).collect();
    // Writing ends with the pipe closed, which is what iconv waits for.
    std::thread::spawn(move || ask.write_all(asked.as_bytes()));
    let (done, read) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let all = out.read_to_end(&mut text).is_ok();
        let _ = done.send((all, text));
    });
    let answer = read.recv_timeout(PLAIN_WAIT);
    if answer.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let (true, text) = answer.ok()? else {
        return None;
    };
    let text = String::from_utf8(text).ok()?;
    let mut forms: Vec<String> = text.split('\n').map(str::to_string).collect();
    // A line for each, and nothing behind the last line's end.
    let rest = forms.pop()?;
    (rest.is_empty() && forms.len() == chars.len()).then_some(forms)
}

/// The time and date as `c-d` types them: `20261205_1146 Sat `, with a space
/// behind for what is typed next. That is what k_edit's `dttag` types; SKPlus
/// has a form of its own (`11:46am Dec 05,2026`).
fn date_text(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let at = local(time);
    format!(
        "{:04}{:02}{:02}_{:02}{:02} {} ",
        at.year,
        at.month,
        at.day,
        at.hour,
        at.minute,
        DAYS[usize::from(at.weekday % 7)]
    )
}

fn open_keylog(path: &Path) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .mode(0o600)
        .create(true)
        .append(true)
        .open(path)?;
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "key logs contain headline text; use an owner-only file (chmod 600)",
        ));
    }
    Ok(file)
}

/// A line of the log of the keys (`KEYLOG`): the time; what the terminal
/// sent, as crossterm gives it; the key that otled took it for, or `-` for
/// what is none (a modifier alone, a release); and what the editor has after
/// it: the cursor's headline with a `|` at the cursor, the word behind an `@`
/// that the cursor is at, and what the status line says. Of a paste the log
/// has the length only.
fn log_line(event: &Event, key: Option<Key>, ed: &Editor, said: &str, time: SystemTime) -> String {
    let at = local(time);
    let millis = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_millis());
    let sent = match event {
        Event::Key(ev) => format!(
            "{:?} {:?} {:?} {:?}",
            ev.code, ev.modifiers, ev.kind, ev.state
        ),
        Event::Paste(text) => format!("Paste of {} characters", text.chars().count()),
        other => format!("{other:?}"),
    };
    let key = key.map_or("-".to_string(), |key| key.to_string());
    let shown = |text: &[u8]| String::from_utf8_lossy(text).into_owned();
    let has = match ed.typing() {
        Some(typing) => {
            // Beyond the text's end the cursor is behind spaces that are in
            // no text yet.
            let (text, pos) = (typing.text, typing.pos);
            let (before, behind) = text.split_at(pos.min(text.len()));
            let spaces = " ".repeat(pos.saturating_sub(text.len()));
            let word = typing.word.map_or("at no word".to_string(), |word| {
                format!("at the word {:?}", shown(word))
            });
            format!(
                "{:?} {word}",
                format!("{}{spaces}|{}", shown(before), shown(behind))
            )
        }
        None => "no headline's text".to_string(),
    };
    format!(
        "{:02}:{:02}:{:02}.{millis:03}  {sent}  => {key}  => {has}  says {said:?}",
        at.hour, at.minute, at.second
    )
}

/// How long the desktop's tool has to hand the clipboard over.
#[cfg_attr(test, allow(dead_code))]
const CLIPBOARD_WAIT: Duration = Duration::from_secs(2);

/// Desktop text for Ctrl+V and Alt+Y via `wl-paste`, the Wayland desktop's
/// tool for it. A terminal takes a text for the clipboard but does not hand
/// the clipboard over (WezTerm answers no OSC 52 query). The tool reads from
/// the program that owns the clipboard, which may never answer: it gets
/// `CLIPBOARD_WAIT` and no more.
#[cfg_attr(test, allow(dead_code))]
fn wl_paste() -> Result<String, String> {
    let mut child = Command::new("wl-paste")
        .args(["--no-newline", "--type", "text"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("wl-paste: {e}"))?;
    let (mut out, mut err) = match (child.stdout.take(), child.stderr.take()) {
        (Some(out), Some(err)) => (out, err),
        _ => return Err("wl-paste: no pipe".to_string()),
    };
    let (done, read) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut text, mut why) = (Vec::new(), Vec::new());
        let all = out.read_to_end(&mut text).is_ok() && err.read_to_end(&mut why).is_ok();
        let _ = done.send((all, text, why));
    });
    let answer = read.recv_timeout(CLIPBOARD_WAIT);
    if answer.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| format!("wl-paste: {e}"))?;
    match answer {
        Ok((true, text, _)) if status.success() => {
            String::from_utf8(text).map_err(|_| "the clipboard holds no text".to_string())
        }
        // What the tool says: "Nothing is copied", or that it found no desktop.
        Ok((_, _, why)) => {
            let why = String::from_utf8_lossy(&why);
            Err(format!(
                "wl-paste: {}",
                why.lines().next().unwrap_or("failed")
            ))
        }
        Err(_) => Err("wl-paste got no answer".to_string()),
    }
}

/// The mark of a closed headline as it is drawn. The library has SKPlus's own
/// character, code page 437's 16, which Unicode calls a pointer (U+25BA) and
/// today's fonts draw as a flat arrowhead. In SKPlus's font it is a triangle
/// about as wide as it is tall, and this one (U+25B6) is drawn so.
const CLOSED_AS_DRAWN: char = '▶';

/// How far the bar's color is from the terminal's background toward its text,
/// and a rule's from the text toward the background.
const BAR_STRENGTH: f32 = 0.22;
/// The band on the headlines of the marked block is cyan: the cyan of SKPlus's
/// own bar. A gray band, paler than the bar, could not be told from the
/// background on every screen.
const BLOCK_CYAN: Rgb = (0x00, 0xaa, 0xaa);
/// How far that band's color is from the terminal's background toward the
/// cyan, and how far the bar on the cursor's headline, when that is in the
/// block, is from the band toward the terminal's text.
const BLOCK_STRENGTH: f32 = 0.35;
const BAR_IN_BLOCK_STRENGTH: f32 = 0.30;
const RULE_STRENGTH: f32 = 0.5;
/// How far the text of a paler row is from the terminal's text toward its
/// background.
const PALE_STRENGTH: f32 = 0.5;
/// The variable that names another color for the WikiWords than amber.
const WIKI_COLOR: &str = "OTLED_WIKI_COLOR";
/// The variable that names a file for a log of the keys: a line for each
/// thing the terminal sent, with the key that otled took it for and what
/// became of the cursor's headline. For a question about a key that did not
/// do what it does in the tests.
const KEYLOG: &str = "OTLED_KEYLOG";

/// The color that such a variable names: `#rrggbb`, or one of the terminal's
/// own colors by its name (`cyan`, `lightred`, `bright blue`) or its number.
fn named_color(name: &str) -> Option<Color> {
    name.trim().parse().ok()
}
/// The color of the dot for a changed outline.
const AMBER: Rgb = (0xe0, 0xa0, 0x30);
/// How far the dot is from amber toward the terminal's text color, on a light
/// background.
const CHANGED_DARKER: f32 = 0.4;

/// How light a color is, from 0 to 255.
fn luma(color: Rgb) -> f32 {
    0.299 * f32::from(color.0) + 0.587 * f32::from(color.1) + 0.114 * f32::from(color.2)
}

/// The color that is `share` of the way from one color to another.
fn mix(from: Rgb, to: Rgb, share: f32) -> Rgb {
    let part = |from: u8, to: u8| {
        let (from, to) = (f32::from(from), f32::from(to));
        (from + (to - from) * share).round() as u8
    };
    (part(from.0, to.0), part(from.1, to.1), part(from.2, to.2))
}

fn between(from: Rgb, to: Rgb, share: f32) -> Color {
    let (red, green, blue) = mix(from, to, share);
    Color::Rgb(red, green, blue)
}

/// The band on a headline of the marked block, and the bar on the cursor's
/// headline when it is one of them, in a terminal of these colors.
fn block_bands(colors: Colors) -> (Color, Color) {
    let band = mix(colors.background, BLOCK_CYAN, BLOCK_STRENGTH);
    (
        Color::Rgb(band.0, band.1, band.2),
        between(band, colors.text, BAR_IN_BLOCK_STRENGTH),
    )
}

/// The styles of the parts of the screen that otled sets off. The text of
/// headlines and notes and the background are the terminal's own, and so are the
/// named colors, which follow its scheme.
/// The amber of the changed dot and of the WikiWords is otled's own.
#[derive(Debug, Clone, Copy)]
struct Look {
    /// The bar on the cursor's headline.
    bar: Style,
    /// The band on a headline of the marked block, and the bar on the cursor's
    /// headline when it is one of them.
    block: Style,
    bar_in_block: Style,
    /// The marks before a headline: of a note, and of a closed headline.
    mark: Style,
    /// A time tag on the bar or on the block's band keeps its color. (The
    /// marks are before the text, where neither is.)
    tag_on_band: bool,
    /// The dot for a changed outline: amber, on the terminal's background. A
    /// terminal that has not told its colors gets the dot in its yellow.
    changed: Style,
    /// The read-only indicator on the status line.
    read_only: Style,
    /// What otled says when it has not done what a key asked.
    refusal: Style,
    /// The rules of the status line.
    rule: Style,
    /// A URL in an open note.
    link: Style,
    /// The part of a pasted URL that S would remove.
    query: Style,
    /// The text that *Search Replace* asks about, on the cursor's headline,
    /// and in a note, where there is no bar.
    asked: Style,
    asked_in_note: Style,
    /// The title of a group in the list of keys.
    title: Style,
    /// A row of the list of what the saves took away whose text the outline
    /// has again.
    pale: Style,
    /// A WikiWord that a headline begins with, which is a link to that
    /// headline: the word in amber, the changed dot's color. And one that no
    /// headline begins with: the word as any text, with an amber line under
    /// it. `WIKI_COLOR` can name another color for the two.
    wiki: Style,
    unmade: Style,
    /// The word that a headline begins with, while the cursor is in that
    /// WikiWord elsewhere: where `f2` would go. Reverse video in the
    /// WikiWords' color.
    target: Style,
    /// A time tag that otled knows (`@bh`, `@261209`): cyan, as the marks
    /// are, so that a word that is none (`@bhx`) shows by staying plain.
    tag: Style,
    /// In a filter's view, a tag that holds under the filter, and one that
    /// does not: the terminal's green and its red.
    holds: Style,
    fails: Style,
}

impl Look {
    /// The bar is a soft band and the rules are dim, both of a color between the
    /// terminal's two. (Dim as an attribute would not do for the rules: WezTerm
    /// draws the line characters itself, and as bright as ever.) The marked
    /// block is a cyan band, and the bar on a headline of the block is that
    /// band taken toward the text's color, so that the cursor's row shows in
    /// the block too, and shows that it is of the block. For a terminal
    /// that has not told its colors the bar is reverse video, which reads in any
    /// colors, and a time tag on it has no color of its own; the block is reverse
    /// video too, dim where the terminal dims it, and the rules are dim. The
    /// text a *Search Replace* asks about is on the bar and has to stand out
    /// from it: reverse video on the soft band, and where the bar is reverse
    /// video itself, the terminal's own colors again, bold and underlined. In
    /// a note it is reverse video either way.
    fn new(colors: Option<Colors>) -> Look {
        let mark = Style::new().fg(Color::Cyan);
        let reversed = Style::new().add_modifier(Modifier::REVERSED);
        let (bar, block, bar_in_block, rule) = match colors {
            Some(colors @ Colors { text, background }) => {
                let bar = Style::new().bg(between(background, text, BAR_STRENGTH));
                let rule = Style::new().fg(between(text, background, RULE_STRENGTH));
                let (block, bar_in_block) = block_bands(colors);
                (
                    bar,
                    Style::new().bg(block),
                    Style::new().bg(bar_in_block),
                    rule,
                )
            }
            None => {
                let dim = Style::new().add_modifier(Modifier::DIM);
                (reversed, reversed.patch(dim), reversed, dim)
            }
        };
        let amber = match colors {
            Some(Colors { text, background }) => {
                // On a light background amber alone is faint: it is darker
                // there.
                let darker = match luma(background) > luma(text) {
                    true => CHANGED_DARKER,
                    false => 0.0,
                };
                between(AMBER, text, darker)
            }
            None => Color::Yellow,
        };
        Look {
            bar,
            block,
            bar_in_block,
            mark,
            tag_on_band: colors.is_some(),
            changed: Style::new().fg(amber),
            read_only: Style::new().fg(Color::White).bg(Color::Red),
            refusal: Style::new().fg(Color::Red),
            rule,
            link: Style::new().add_modifier(Modifier::UNDERLINED),
            query: Style::new().fg(amber).add_modifier(Modifier::BOLD),
            asked: match colors {
                Some(_) => reversed,
                None => Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            },
            asked_in_note: reversed,
            title: Style::new().add_modifier(Modifier::BOLD),
            pale: match colors {
                Some(Colors { text, background }) => {
                    Style::new().fg(between(text, background, PALE_STRENGTH))
                }
                None => Style::new().add_modifier(Modifier::DIM),
            },
            wiki: Style::new(),
            unmade: Style::new(),
            target: Style::new(),
            tag: mark,
            holds: Style::new().fg(Color::Green),
            fails: Style::new().fg(Color::Red),
        }
        .with_wiki_color(amber)
    }

    /// The WikiWords in this color: a word that has a headline in it, and
    /// the line under one that has none. A paler line of the text's own
    /// color was hard to see at any size of font.
    fn with_wiki_color(mut self, color: Color) -> Look {
        self.wiki = Style::new().fg(color);
        self.unmade = Style::new()
            .add_modifier(Modifier::UNDERLINED)
            .underline_color(color);
        self.target = Style::new().fg(color).add_modifier(Modifier::REVERSED);
        self
    }
}

/// The file's name as the status line shows it: a path in the user's home
/// folder starts with `~/`, as a shell writes it.
fn shown_name(name: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    match name.strip_prefix(home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => name.to_string(),
    }
}

/// A part of the status line between two of its rules.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Part {
    /// The file's name.
    Name,
    /// The mark of a note and its headline's text, while the note is open.
    Headline,
    /// The mark of a hoist and the hoisted headline's text.
    Hoist,
    /// The dot for a changed outline.
    State,
    /// What otled says or asks.
    Said,
}

/// The dot for a changed outline: a save is owed.
const CHANGED: &str = "●";

/// The mark before a hoisted headline's text on the status line, and how
/// much of the text is shown there.
const MARK_HOIST: char = '▲';
const HOIST_CHARS: usize = 30;

/// The columns between two columns of the list of keys.
const KEY_LIST_GAP: usize = 3;

/// The list of keys laid out for a window of `width` by `height`: its pages, each
/// the rows of that page, each row its cells. The groups run down a column and
/// on into the next; a page has as many columns as the width takes, and one at
/// the least. A group that the rest of a column has no room for starts the
/// next column, so that it is cut only if it is taller than the window.
fn key_list_pages(
    groups: &[KeyGroup],
    width: usize,
    height: usize,
    title: Style,
) -> Vec<Vec<Vec<(char, Style)>>> {
    let len = |s: &str| s.chars().count();
    let commands = || groups.iter().flat_map(|group| &group.commands);
    // One long argument qualifier should not push every other description
    // off screen. A longer key label can use extra space on its own row.
    let longest_name = commands().map(|(_, name)| len(name)).max().unwrap_or(0);
    let keys_width = commands()
        .map(|(keys, _)| len(keys))
        .max()
        .unwrap_or(0)
        .min(width.saturating_sub(4 + longest_name));
    // A line of the list: its text, and whether it is a title.
    let mut columns: Vec<Vec<(String, bool)>> = vec![Vec::new()];
    for group in groups {
        let mut lines = vec![(group.title.to_string(), true)];
        for (keys, name) in &group.commands {
            lines.push((format!("  {keys:keys_width$}  {name}"), false));
        }
        let column = columns.last().expect("there is a column");
        // An empty line parts it from the group above it in the column.
        let room = height.saturating_sub(column.len() + 1);
        if !column.is_empty() && lines.len() > room && (lines.len() <= height || room < 2) {
            columns.push(Vec::new());
        }
        let column = columns.last_mut().expect("there is a column");
        if !column.is_empty() {
            column.push((String::new(), false));
        }
        for line in lines {
            if columns.last().is_some_and(|column| column.len() >= height) {
                columns.push(Vec::new());
            }
            columns.last_mut().expect("there is a column").push(line);
        }
    }
    let lines = columns.iter().flatten();
    let column_width = lines.map(|(text, _)| len(text)).max().unwrap_or(0);

    let across = ((width + KEY_LIST_GAP) / (column_width + KEY_LIST_GAP)).max(1);
    let page = |columns: &[Vec<(String, bool)>]| -> Vec<Vec<(char, Style)>> {
        let rows = columns.iter().map(Vec::len).max().unwrap_or(0);
        let row = |r: usize| -> Vec<(char, Style)> {
            let mut cells = Vec::new();
            for (c, column) in columns.iter().enumerate() {
                cells.resize(c * (column_width + KEY_LIST_GAP), (' ', Style::new()));
                if let Some((text, is_title)) = column.get(r) {
                    let style = if *is_title { title } else { Style::new() };
                    cells.extend(text.chars().map(|ch| (ch, style)));
                }
            }
            cells.truncate(width);
            cells
        };
        (0..rows).map(row).collect()
    };
    columns.chunks(across).map(page).collect()
}

/// A line of cells, each with its style.
fn line_of(cells: impl IntoIterator<Item = (char, Style)>) -> Line<'static> {
    let mut spans: Vec<Span> = Vec::new();
    for (c, style) in cells {
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push(c),
            _ => spans.push(Span::styled(c.to_string(), style)),
        }
    }
    Line::from(spans)
}

pub struct App {
    ed: Editor,
    file: OutlineFile,
    /// The current filename for the status line.
    name: String,
    look: Look,
    message: String,
    /// The message says that something was not done.
    refused: bool,
    asking: Option<Asking>,
    /// The list of keys is up, at this page of it; and how many pages it had
    /// when it was last drawn.
    help: Option<usize>,
    help_pages: usize,
    /// A text that `c-c` copied, on its way to the host's clipboard.
    copied: Option<String>,
    /// The list of links, WikiWord targets or outlines and the chosen row.
    choices: Option<(Vec<Listed>, usize)>,
    outlines_by_name: bool,
    /// The filters, listed in the outline's place for `a-f` to run one of:
    /// the row that is chosen.
    filters: Option<usize>,
    /// What the saves took away, listed in the outline's place for `a-h` to
    /// bring one back; and how many rows the list had when it was last drawn.
    lost: Option<LostList>,
    lost_page: usize,
    query_review: Option<QueryReview>,
    /// The WikiWord that has no headline, while `Asking::MakeHeadline` is open.
    wiki_word: Option<String>,
    /// What opens a URL: the desktop, through xdg-open.
    opener: Opener,
    /// The home folder, for a path that starts with `~/`.
    home: String,
    /// What reads the host's clipboard: the desktop, through wl-paste.
    clipboard: Clipboard,
    /// What knows the plain forms of characters: iconv.
    plainer: Plainer,
    /// What the latest paste had made plain, for the status line to say.
    made_plain: Plain,
    /// The clock for the time and date that `c-d` types; the tests set it.
    now: fn() -> SystemTime,
    /// The log of the keys, if `OTLED_KEYLOG` named a file for it.
    keylog: Option<std::fs::File>,
    leaving: bool,
}

/// Open the file and edit it until the user leaves.
pub fn run(name: &str, indent: usize) -> Result<(), String> {
    let (file, bytes) = OutlineFile::open(name).map_err(|e| format!("{name}: {e}"))?;
    let mut app = App::new(bytes.as_deref(), file, name).map_err(|e| format!("{name}: {e}"))?;
    app.ed.set_indent(indent);

    let session = Session::start(true)?;
    app.look = Look::new(session.colors());
    if crossterm::style::Colored::ansi_color_disabled() {
        app.look.query = Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }
    if let Ok(name) = std::env::var(WIKI_COLOR) {
        match named_color(&name) {
            Some(color) => app.look = app.look.with_wiki_color(color),
            None => app.refuse(format!("{WIKI_COLOR}: \"{name}\" is no color")),
        }
    }
    if let Ok(log) = std::env::var(KEYLOG) {
        match open_keylog(Path::new(&log)) {
            Ok(file) => {
                app.keylog = Some(file);
                app.say(format!("Logging the keys to {log}"));
            }
            Err(why) => app.refuse(format!("{KEYLOG}: {log}: {why}")),
        }
    }
    if let Some(reason) = app.file.read_only_reason() {
        if app.message != reason {
            app.message = format!("{reason}. {}", app.message);
        }
    }
    let result = Terminal::new(CrosstermBackend::new(io::stdout()))
        .and_then(|mut terminal| app.run(&mut terminal))
        .map_err(|e| format!("the terminal failed: {e}"));
    drop(session);
    result
}

impl App {
    fn new(bytes: Option<&[u8]>, file: OutlineFile, name: &str) -> io::Result<App> {
        let ed = Editor::open(bytes, file.read_only_reason().is_some())?;
        let message = file
            .read_only_reason()
            .unwrap_or(if bytes.is_none() { "New file" } else { "" })
            .to_owned();
        Ok(App {
            ed,
            file,
            name: name.to_string(),
            look: Look::new(None),
            message,
            refused: false,
            asking: None,
            help: None,
            help_pages: 1,
            copied: None,
            choices: None,
            outlines_by_name: false,
            filters: None,
            lost: None,
            lost_page: 1,
            query_review: None,
            wiki_word: None,
            // No test ever reaches the desktop: each gives its own opener and
            // its own clipboard.
            #[cfg(not(test))]
            opener: Box::new(xdg_open),
            #[cfg(test)]
            opener: Box::new(|url| panic!("a test would have opened {url}")),
            home: std::env::var("HOME").unwrap_or_default(),
            #[cfg(not(test))]
            clipboard: Box::new(wl_paste),
            #[cfg(test)]
            clipboard: Box::new(|| panic!("a test would have read the clipboard")),
            // Nor does a test run iconv, but for the one that is about it.
            #[cfg(not(test))]
            plainer: Box::new(iconv_plain),
            #[cfg(test)]
            plainer: Box::new(|_| None),
            made_plain: Plain::default(),
            now: SystemTime::now,
            keylog: None,
            leaving: false,
        })
    }

    /// Say something on the status line, until the next key.
    fn say(&mut self, what: impl Into<String>) {
        self.message = what.into();
        self.refused = false;
    }

    /// Say there that something was not done.
    fn refuse(&mut self, what: impl Into<String>) {
        self.message = what.into();
        self.refused = true;
    }

    fn run(&mut self, terminal: &mut Terminal<impl Backend<Error = io::Error>>) -> io::Result<()> {
        while !self.leaving {
            terminal.draw(|frame| self.draw(frame))?;
            let event = event::read()?;
            let key = match &event {
                Event::Key(ev) => term::key_of(ev),
                _ => None,
            };
            match &event {
                Event::Key(_) => {
                    if let Some(key) = key {
                        self.key(key);
                    }
                }
                Event::Paste(text) => self.paste(text),
                _ => {}
            }
            if let Some(log) = &mut self.keylog {
                // A log that cannot be written is no reason to stop.
                let line = log_line(&event, key, &self.ed, &self.message, (self.now)());
                let _ = writeln!(log, "{line}");
            }
            if let Some(text) = self.copied.take() {
                term::copy_out(&text)?;
            }
        }
        Ok(())
    }

    /// Terminal paste, or Ctrl+V in a text prompt. A list or question
    /// ignores a paste. A link-only paste on a headline goes to its note.
    fn paste(&mut self, text: &str) {
        self.begin_paste(text, PasteSource::Terminal);
    }

    fn begin_paste(&mut self, text: &str, source: PasteSource) {
        let list = self.help.is_some()
            || self.choices.is_some()
            || self.lost.is_some()
            || self.filters.is_some();
        if list
            || self.asking.is_some()
            || self.query_review.is_some()
            || self.ed.notice().is_some()
        {
            return;
        }
        let entering_text = self.ed.prompt().is_some()
            || (source == PasteSource::Terminal && self.ed.argument_active());
        if self.file.read_only_reason().is_some() && !entering_text {
            return self.refuse_read_only();
        }
        self.message.clear();
        if !entering_text {
            let queries: Vec<_> = url::pasted_queries(text).collect();
            if !queries.is_empty() {
                self.query_review = Some(QueryReview {
                    source,
                    text: text.to_owned(),
                    queries,
                    next: 0,
                    strip: Vec::new(),
                });
                return;
            }
        }
        self.place_paste(text, 0, source);
    }

    fn place_paste(&mut self, text: &str, stripped: usize, source: PasteSource) {
        let converted;
        let text = if source == PasteSource::Terminal {
            (converted, self.made_plain) = self.plain(text);
            converted.as_str()
        } else {
            text
        };
        self.ed.set_clock(Clock::of((self.now)()));
        let into_note = self.ed.note().is_none()
            && self.ed.current().is_some()
            && self.ed.prompt().is_none()
            && (source != PasteSource::Terminal || !self.ed.argument_active())
            && url::only_urls(text);
        let went_in = if let (PasteSource::Session(strip), false) = (&source, into_note) {
            let outcome = self.ed.insert_reviewed(text, strip);
            let inserted = matches!(outcome, Outcome::PastedText | Outcome::NoteBeyondSkplus);
            self.respond(outcome);
            inserted
        } else {
            let pasted = if into_note {
                self.ed.paste_url(text)
            } else {
                self.ed.paste(text)
            };
            let inserted = matches!(pasted, Ok(Pasted::AtCursor { .. } | Pasted::InNote { .. }));
            let single = into_note && is_url(text.trim());
            self.say_pasted(pasted, single.then(|| text.trim()));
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
    }

    fn query_review_key(&mut self, key: Key) {
        if key.ctrl || key.alt {
            return;
        }
        let Some(review) = self.query_review.as_mut() else {
            return;
        };
        let multiple = review.queries.len() > 1;
        let (strip, rest) = match key.base {
            Base::Char('s' | 'S') => (true, false),
            Base::Char('k' | 'K') | Base::Enter => (false, false),
            Base::Char('a' | 'A') if multiple => (true, true),
            Base::Char('n' | 'N') if multiple => (false, true),
            Base::Esc => {
                self.query_review = None;
                return self.say("Paste canceled");
            }
            _ => return,
        };
        let end = if rest {
            review.queries.len()
        } else {
            review.next + 1
        };
        if strip {
            review.strip.extend(
                review.queries[review.next..end]
                    .iter()
                    .map(|(_, query)| query.clone()),
            );
        }
        review.next = end;
        if end == review.queries.len() {
            let (text, stripped, source) = self
                .query_review
                .take()
                .expect("paste under review")
                .finish();
            self.place_paste(&text, stripped, source);
        }
    }

    /// A text to paste, with each character that an .OTL file cannot hold in
    /// its plain form: `"` for a quote of another kind, `EUR` for the euro
    /// sign, and `?` for one that has no plain form. otled has a few forms
    /// itself (`own_plain`) and `plainer` knows the others; a character it
    /// gives no usable form for stays, and the paste is refused for it as
    /// before. In a web or file address such a character is written as the
    /// address itself would have it, `%C5%A0` for `Š`, since another
    /// character there would be another address. SKPlus has no paste at all.
    fn plain(&mut self, text: &str) -> (String, Plain) {
        // A tab and the ends of lines are the editor's to deal with.
        let odd = |c: char| {
            !matches!(c, '\t' | '\r' | '\n') && (own_plain(c).is_some() || cp437_byte(c).is_none())
        };
        let addresses = url::addresses(text);
        let in_address = |at: usize| addresses.iter().any(|address| address.contains(&at));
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
        for (at, c) in text.char_indices() {
            if !odd(c) {
                out.push(c);
                continue;
            }
            if in_address(at) {
                let mut bytes = [0; 4];
                for b in c.encode_utf8(&mut bytes).bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
                plain.made += 1;
                continue;
            }
            let asked = || {
                let form = chars.binary_search(&c).ok().and_then(|at| forms.get(at));
                form.map(|form| &form[..])
                    .filter(|form| form.chars().all(|c| cp437_byte(c).is_some()))
            };
            match own_plain(c).or_else(asked) {
                Some(form) => {
                    out.push_str(form);
                    match form {
                        "?" => plain.lost += 1,
                        form if QUIET.contains(&form) => {}
                        _ => plain.made += 1,
                    }
                }
                None => out.push(c),
            }
        }
        (out, plain)
    }

    /// What the status line asks while `asking` is open.
    fn question(&self, asking: &Asking) -> String {
        match asking {
            Asking::Tell { prompt, .. } => prompt.clone(),
            Asking::Abandon => "Abandon changes? (Y/N)".to_string(),
            Asking::Overwrite(_) => "The file changed on disk. Overwrite it? (Y/N)".to_string(),
            Asking::MakeHeadline => {
                let word = self.wiki_word.as_deref().unwrap_or_default();
                format!("No headline begins with {word}. Make one? (Y/N)")
            }
        }
    }

    /// What became of a paste, on the status line, and how many of its
    /// characters were made plain on the way. `url`: it was a URL sent to the
    /// note, for reporting its kind and length.
    fn say_pasted(&mut self, pasted: Result<Pasted, NotPasted>, url: Option<&str>) {
        let plain = std::mem::take(&mut self.made_plain);
        let went_in = !matches!(pasted, Ok(Pasted::Nothing) | Err(_));
        self.say_what_became(pasted, url);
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
    fn say_what_became(&mut self, pasted: Result<Pasted, NotPasted>, url: Option<&str>) {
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
            Ok(Pasted::Nothing) => {}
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
                let what = match (url, headline, too_long) {
                    (Some(url), ..) => {
                        let mut message = format!("Pasted the {} into the note", kind(url));
                        let count = url.chars().count().div_ceil(MAX_LINE_CHARS);
                        if count > 1 {
                            message += &format!(", cut into {count} lines");
                        }
                        message
                    }
                    (None, true, _) => format!("Pasted: the headline, and {n} into its note"),
                    (None, false, true) => {
                        format!("Too long for the headline: pasted {n} into its note")
                    }
                    (None, false, false) => format!("Pasted {n} into the note"),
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
                    "Not pasted: an .OTL file cannot hold the character {c}"
                ));
            }
            Err(NotPasted::ReadOnly) => self.refuse_read_only(),
            Err(NotPasted::LineFull) => self.refuse(format!(
                "Not pasted: a word is longer than a note's line, {MAX_LINE_CHARS} characters"
            )),
            Err(NotPasted::NoteFull) => {
                self.refuse(format!("Not pasted: a note holds {MAX_NOTE_BYTES} bytes"))
            }
        }
    }

    fn binding(&self, command: EditorCommand, form: Form) -> String {
        self.ed
            .keymap()
            .label(self.ed.view(), command, form)
            .unwrap_or_else(|| command.name().to_owned())
    }

    fn find_keys(&self, form: Form) -> String {
        format!(
            "{}/{}",
            self.binding(EditorCommand::FindForward, form),
            self.binding(EditorCommand::FindBackward, form)
        )
    }

    fn key(&mut self, key: Key) {
        if self.query_review.is_some() {
            return self.query_review_key(key);
        }
        // While the list of keys is up, a key turns its pages, if it has more
        // than one, or takes it away, and does nothing else.
        if let Some(page) = self.help {
            let turning = self.help_pages > 1;
            self.help = match key.base {
                Base::PageDown | Base::Down if turning => Some((page + 1).min(self.help_pages - 1)),
                Base::PageUp | Base::Up if turning => Some(page.saturating_sub(1)),
                _ => None,
            };
            return;
        }
        // One picker for outlines, URLs and WikiWord targets.
        if let Some((items, chosen)) = &mut self.choices {
            let ctrl = key.ctrl && !key.alt && !key.shift;
            let outlines = matches!(items.first(), Some(Listed::Outline(..)));
            self.message.clear();
            match key.base {
                Base::Up => *chosen = chosen.saturating_sub(1),
                Base::Down => *chosen = (*chosen + 1).min(items.len() - 1),
                Base::Home if outlines => *chosen = 0,
                Base::End if outlines => *chosen = items.len() - 1,
                Base::Tab if outlines && !(key.ctrl || key.alt || key.shift) => {
                    let selected = items[*chosen].clone();
                    self.outlines_by_name = !self.outlines_by_name;
                    Listed::sort_outlines(items, self.outlines_by_name);
                    *chosen = items.iter().position(|item| item == &selected).unwrap();
                }
                Base::Char('c') if ctrl => {
                    if let Listed::Url(url) = &items[*chosen] {
                        self.copied = Some(url.clone());
                        self.say("Copied the URL");
                    }
                }
                Base::Enter => {
                    let chosen = items.swap_remove(*chosen);
                    self.choices = None;
                    match chosen {
                        Listed::Url(url) => self.open(&url),
                        Listed::Outline(path, ..) => self.save(AfterSave::Switch(path), false),
                        Listed::Headline(at, _) => {
                            self.ed.go_to_headline(at);
                        }
                    }
                }
                Base::Esc => self.choices = None,
                _ => {}
            }
            return;
        }
        // While the list of filters is up, the keys choose one and run it:
        // enter the chosen one, a letter its own.
        if let Some(chosen) = self.filters {
            self.message.clear();
            let letter = |c: char| Filter::ALL.into_iter().find(|f| f.letter() == c);
            let picked = match key.base {
                Base::Up => {
                    self.filters = Some(chosen.saturating_sub(1));
                    None
                }
                Base::Down => {
                    self.filters = Some((chosen + 1).min(Filter::ALL.len() - 1));
                    None
                }
                Base::Enter => Filter::ALL.get(chosen).copied(),
                Base::Esc => {
                    self.filters = None;
                    None
                }
                Base::Char(c) if !key.ctrl && !key.alt => letter(c.to_ascii_lowercase()),
                _ => None,
            };
            if let Some(filter) = picked {
                self.filters = None;
                self.ed.set_clock(Clock::of((self.now)()));
                if let Outcome::NothingFor(filter) = self.ed.filter(filter) {
                    self.say(filter.nothing());
                }
            }
            return;
        }
        // While the list of what the saves took away is up, the keys choose a
        // row, look for a text, and bring the chosen row back.
        if self.lost.is_some() {
            return self.lost_key(key);
        }
        if let Some(Asking::Tell { first, prompt }) = &mut self.asking {
            let text = self.ed.keymap().tell(self.ed.view(), first, key);
            if first.is_some() {
                *prompt = text;
            } else {
                self.asking = None;
                self.say(text);
            }
            return;
        }
        if self.asking.is_some() {
            if key.ctrl || key.alt {
                return;
            }
            let yes = match key.base {
                Base::Char('y' | 'Y') => true,
                Base::Char('n' | 'N') | Base::Esc => false,
                _ => return,
            };
            let asking = self.asking.take().expect("a question is open");
            match (asking, yes) {
                (Asking::Tell { .. }, _) => unreachable!("handled above"),
                (Asking::Abandon, true) => self.leaving = true,
                (Asking::Overwrite(after), true) => self.save(after, true),
                (Asking::MakeHeadline, true) => {
                    let word = self.wiki_word.take().unwrap_or_default();
                    self.ed.make_headline(&word);
                    self.say(format!("Made the headline {word}, at the outline's end"));
                }
                (_, false) => {}
            }
            return;
        }
        self.message.clear();
        // The time and date come from this program's clock, and so does the
        // day that a typed `@wed` stands for.
        self.ed.set_clock(Clock::of((self.now)()));
        let outcome = match self.ed.key(key) {
            Outcome::Date => self.ed.date(&date_text((self.now)())),
            outcome => outcome,
        };
        self.respond(outcome);
    }

    fn respond(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Done | Outcome::Prefix | Outcome::Date => {}
            Outcome::ReviewPaste(text) => self.begin_paste(&text, PasteSource::Session(Vec::new())),
            Outcome::ReadOnly => self.refuse_read_only(),
            Outcome::Save => self.save(AfterSave::Stay, false),
            Outcome::ExitHint => {
                let key = self.binding(EditorCommand::Exit, Form::NoArg);
                let label = key
                    .strip_prefix("c-")
                    .filter(|s| s.len() == 1)
                    .map_or(key.clone(), |c| format!("Ctrl+{c}"));
                self.say(format!("{label} saves changes and exits"));
            }
            Outcome::Leave if self.ed.changed() => self.save(AfterSave::Leave, false),
            Outcome::Leave => self.leaving = true,
            Outcome::Abandon if self.ed.changed() => self.asking = Some(Asking::Abandon),
            Outcome::Abandon => self.leaving = true,
            Outcome::Help => self.help = Some(0),
            Outcome::Tell => {
                self.asking = Some(Asking::Tell {
                    first: None,
                    prompt: "Tell: press a key".into(),
                });
            }
            Outcome::Export(text) => {
                self.copied = Some(text);
                self.say("Exported to the desktop clipboard");
            }
            Outcome::Import | Outcome::ClipText | Outcome::Paste => {
                let text = match (self.clipboard)() {
                    Ok(text) if text.is_empty() => {
                        return self.refuse("Desktop clipboard is empty")
                    }
                    Ok(text) => text,
                    Err(why) => {
                        return self.refuse(format!("Cannot read desktop clipboard: {why}"))
                    }
                };
                match outcome {
                    Outcome::Import => {
                        let (text, plain) = self.plain(&text);
                        let result = self.ed.import_clipboard(&text);
                        if result == Ok(Pasted::Nothing) {
                            return self.refuse("No text to import");
                        }
                        self.made_plain = plain;
                        self.say_pasted(result, None);
                    }
                    Outcome::ClipText => {
                        let first = text.split(['\r', '\n']).next().unwrap_or_default();
                        let (line, _) = self.plain(first);
                        if line.is_empty() {
                            self.refuse("First clipboard line is empty");
                        } else if let Err(error) = self.ed.clip_text(&line) {
                            self.say_pasted(Err(error), None);
                        }
                    }
                    _ => self.paste(&text),
                }
            }
            Outcome::CutText => self.say("Cut to the internal clipboard"),
            Outcome::NeedSelection => self.refuse("Select text first"),
            Outcome::BadArgument => self.refuse("That key cannot use this Arg. Esc cancels"),
            Outcome::MultilineField => self.refuse("Arg takes one line"),
            Outcome::CopiedText => self.say("Copied selected text"),
            Outcome::PastedText => self.say("Pasted from the internal clipboard"),
            Outcome::EmptyClipboard => self.refuse("The internal clipboard is empty"),
            Outcome::NoSearchText => self.refuse("No search text"),
            Outcome::Find {
                direction,
                text,
                regex,
                found,
            } => {
                let message = find_message(direction, &text, regex, found);
                if self.ed.date_unfit() {
                    self.refuse(format!("No room for the date. {message}"));
                } else if found {
                    self.say(message);
                } else {
                    self.refuse(message);
                }
                return;
            }
            Outcome::InvalidRegex(error) => self.refuse(format!("Invalid regex: {error}")),
            Outcome::MultilineSearch => self.refuse("Select one line of text to search"),
            Outcome::MultilineReverse => self.refuse("Select one line of text to reverse"),
            Outcome::MultilineArgument => self.refuse("Select one line of text to open"),
            Outcome::MultilineInHeadline => self.refuse("Paste multiline text into a note"),
            Outcome::OpenTarget(target) => self.follow(target.as_deref()),
            Outcome::OpenOutline(name) => self.open_outline(name.as_deref()),
            Outcome::NoOutlineName => self.refuse("Type an outline filename or press Esc"),
            Outcome::Lost => self.list_lost(),
            Outcome::NoPrevious => self.refuse("No previous position"),
            Outcome::NothingToUndo => self.refuse("No change to take back"),
            Outcome::NothingToRedo => self.refuse("Nothing to put back"),
            Outcome::NothingToHoist => self.refuse("Nothing is outside this headline"),
            Outcome::NotHoisted => self.refuse("No headline is hoisted"),
            Outcome::NoBlock => self.refuse("No block shows"),
            Outcome::BlockIsAll => self.refuse("Nothing is outside the block"),
            Outcome::AcrossParts => self.refuse("That would cross from one part to another"),
            Outcome::PartsFirst => self.refuse("A part's first headline stays on the top level"),
            Outcome::NoPlaceBack => self.refuse("No place to go back to"),
            Outcome::NoPlaceAhead => self.refuse("No place to go forward to"),
            Outcome::Full => self.refuse("A headline holds 254 characters"),
            Outcome::NoteLineFull => self.refuse(format!(
                "A line of a note holds {MAX_LINE_CHARS} characters"
            )),
            Outcome::NoteFull => self.refuse(format!("A note holds {MAX_NOTE_BYTES} bytes")),
            Outcome::NoteBeyondSkplus => self.say(format!(
                "Over {SKPLUS_NOTE_BYTES} bytes: SKPlus would cut the note there"
            )),
            Outcome::NoSuchChar(c) => {
                self.refuse(format!("An .OTL file cannot hold the character {c}"))
            }
            Outcome::ReplaceFull => self.refuse("Not replaced: a headline holds 254 characters"),
            Outcome::ReplaceLineFull => self.refuse(format!(
                "Not replaced: a line of a note holds {MAX_LINE_CHARS} characters"
            )),
            Outcome::ReplaceNoteFull => {
                self.refuse(format!("Not replaced: a note holds {MAX_NOTE_BYTES} bytes"))
            }
            Outcome::Replaced(1) => self.say("Replaced in 1 place"),
            Outcome::Replaced(places) => self.say(format!("Replaced in {places} places")),
            Outcome::Write(name) => self.write_part(&name),
            Outcome::NothingToWrite => self.refuse("Nothing to write"),
            // The list starts on the filter that ran last.
            Outcome::Filters => {
                let last = self.ed.hoisted_by().or(self.ed.last_filter());
                let row = last.and_then(|last| Filter::ALL.iter().position(|&f| f == last));
                self.filters = Some(row.unwrap_or(0));
            }
            Outcome::NothingFor(filter) => self.say(filter.nothing()),
            Outcome::NoFilter => self.refuse("No filter has run yet"),
            Outcome::Unknown(key) => self.refuse(format!("{key} is not a command in this version")),
        }
        // A word that was to become a date, and stayed as it is.
        if self.ed.date_unfit() && self.message.is_empty() {
            self.refuse("No room for the date: a headline holds 254 characters");
        }
    }

    /// `c-k w`, once it has the name: the block, or else all that is in
    /// sight, goes to a new .OTL file of that name, beside the outline's
    /// file unless the name says where. The outline stays as it is. A file
    /// that is there already is not written over: the status line says so,
    /// and the name is asked for again, as it is when the file cannot be
    /// written for another reason. SKPlus's *Block Write to File* writes a
    /// text file, and asks whether to write over one that is there.
    fn write_part(&mut self, name: &str) {
        let path = self.file.beside(name, &self.home);
        // A file beside the outline's is named as the outline's is: without
        // its folder.
        let shown = match path.strip_prefix(self.file.folder()) {
            Ok(beside) => beside.to_string_lossy().to_string(),
            Err(_) => shown_name(&path.to_string_lossy(), &self.home),
        };
        let (otl, headlines) = self.ed.portion_otl();
        match self.file.write_new(&path, &otl) {
            Ok(()) => {
                let count = match headlines {
                    1 => "1 headline".to_string(),
                    n => format!("{n} headlines"),
                };
                self.say(format!("Wrote {count} to {shown}"));
            }
            Err(e) => {
                self.ed.ask_write(name);
                match e.kind() {
                    io::ErrorKind::AlreadyExists => {
                        self.refuse(format!("{shown} is there already: give another name"))
                    }
                    _ => self.refuse(format!("Not written: {shown}: {e}")),
                }
            }
        }
    }

    /// `a-h`: list what the saves took away, the newest save first: each
    /// headline that is in one version of the file and not in the next, with
    /// those below it, and each note that lost lines. The versions are the
    /// ones the saves kept, and the file as it is on disk.
    fn list_lost(&mut self) {
        let versions = match self.file.versions() {
            Ok(versions) => versions,
            Err(e) => return self.refuse(format!("The kept versions cannot be read: {e}")),
        };
        let read = |(name, bytes): (String, Vec<u8>)| {
            let ed = Editor::from_otl(&bytes).ok()?;
            Some((name, ed.headlines().to_vec()))
        };
        let versions: Vec<_> = versions.into_iter().filter_map(read).collect();
        let rows = lost::all(&versions);
        if rows.is_empty() {
            return self.refuse(match versions.len() {
                0 | 1 => "No version of this file is kept yet: a save keeps one",
                _ => "The saves have taken nothing away",
            });
        }
        let now = self.ed.headlines();
        let titles: HashSet<_> = now.iter().map(|h| &h.text).collect();
        let notes: HashSet<_> = now.iter().map(|h| (&h.text, &h.note)).collect();
        let again = |row: &Lost| {
            let was = &row.lines[0];
            if row.note_only {
                notes.contains(&(&was.text, &was.note))
            } else {
                titles.contains(&was.text)
            }
        };
        self.lost = Some(LostList {
            again: rows.iter().map(again).collect(),
            rows,
            chosen: 0,
            typing: None,
            prefix: None,
            find: Vec::new(),
        });
    }

    /// A key while the list of what the saves took away is up.
    fn lost_key(&mut self, key: Key) {
        let Some(list) = &mut self.lost else { return };
        self.message.clear();
        let options = *self.ed.search_options();
        let plain = !key.ctrl && !key.alt && !key.shift;
        use EditorCommand::{Arg, FindBackward, FindForward};
        let typing = list.typing.is_some();
        let pending = list.prefix.is_some();
        let command = if plain && key.base == Base::Esc {
            list.prefix = None;
            None
        } else {
            self.ed.keymap().list_command(
                self.ed.view(),
                if typing { Form::TextArg } else { Form::NoArg },
                &mut list.prefix,
                key,
                if typing {
                    &[FindForward, FindBackward]
                } else {
                    &[Arg, FindForward, FindBackward]
                },
            )
        };
        let command = command.or_else(|| {
            (plain && typing && !pending && list.prefix.is_none() && key.base == Base::Enter)
                .then_some(FindForward)
        });
        match command {
            Some(Arg) => {
                list.typing = Some(Vec::new());
                return;
            }
            Some(FindForward | FindBackward) => {
                if let Some(text) = list.typing.take() {
                    if text.is_empty() {
                        return;
                    }
                    list.find = text;
                }
                if list.find.is_empty() {
                    return self.respond(Outcome::NoSearchText);
                }
                let (direction, found) = if command == Some(FindBackward) {
                    let rows = (0..list.chosen + usize::from(typing)).rev();
                    (Direction::Backward, list.find_row(rows, &options))
                } else {
                    let rows = list.chosen + usize::from(!typing)..list.rows.len();
                    (Direction::Forward, list.find_row(rows, &options))
                };
                let text = otl::format::decode_bytes(&list.find, "cp437");
                return self.respond(Outcome::Find {
                    direction,
                    text,
                    regex: false,
                    found,
                });
            }
            _ if pending || list.prefix.is_some() => return,
            _ => {}
        }
        if let Some(text) = &mut list.typing {
            match key.base {
                Base::Char(c) if plain => match cp437_byte(c) {
                    Some(byte) => text.push(byte),
                    None => self.respond(Outcome::NoSuchChar(c)),
                },
                Base::Backspace => drop(text.pop()),
                Base::Esc => list.typing = None,
                _ => {}
            }
            return;
        }
        let last = list.rows.len() - 1;
        let page = self.lost_page.max(1);
        match key.base {
            Base::Up => list.chosen = list.chosen.saturating_sub(1),
            Base::Down => list.chosen = (list.chosen + 1).min(last),
            Base::PageUp => list.chosen = list.chosen.saturating_sub(page),
            Base::PageDown => list.chosen = (list.chosen + page).min(last),
            Base::Esc => self.lost = None,
            Base::Enter if self.file.read_only_reason().is_some() => self.refuse_read_only(),
            Base::Enter => {
                let row = list.rows.swap_remove(list.chosen);
                self.lost = None;
                match self.ed.bring_back(&row) {
                    Some(Back::After(text)) => {
                        self.say(format!("Brought back after {}", named(&text)))
                    }
                    Some(Back::Under(text)) => {
                        self.say(format!("Brought back under {}", named(&text)))
                    }
                    Some(Back::AtStart) => self.say("Brought back at the outline's start"),
                    Some(Back::AfterCursor) => {
                        self.say("Brought back after the cursor's headline: its old place is gone")
                    }
                    None => self.refuse("Not brought back"),
                }
            }
            _ => {}
        }
    }

    /// F2 with Arg names an exact target. With NOARG, a reference under
    /// the cursor has priority over the links in the headline's note.
    fn follow(&mut self, argument: Option<&str>) {
        let cursor = if argument.is_none() {
            self.ed
                .url_at_cursor()
                .or_else(|| self.ed.filename_at_cursor())
        } else {
            None
        };
        let target = argument.or(cursor.as_deref()).map(str::trim);
        if let Some(url) = target.filter(|text| is_url(text)) {
            return self.open(url);
        }
        let target = target.filter(|text| {
            !text.is_empty() && !text.contains("://") && !text.chars().any(char::is_control)
        });
        let wiki = match (argument, target) {
            (None, _) => self.ed.wiki_at_cursor(),
            (Some(_), Some(text)) => self.ed.wiki_named(text),
            (Some(_), None) => return self.refuse("Not opened: expected a URL, path, or WikiWord"),
        };
        let wiki = match wiki {
            Some(wiki) if !wiki.headlines.is_empty() => return self.follow_wiki(wiki),
            other => other,
        };
        if let Some(name) = target {
            let path = match name.strip_prefix("~/") {
                Some(rest) => Path::new(&self.home).join(rest),
                None => self.file.folder().join(name),
            };
            if path.exists() {
                return self.open_target(name, &path.to_string_lossy());
            }
        }
        // Ordinary words need not be filenames. Only NOARG can fall back
        // to the note, before offering to create an undefined WikiWord.
        if argument.is_none() {
            let mut urls = self.ed.urls();
            match urls.len() {
                0 => {}
                1 => return self.open(&urls.remove(0)),
                _ => {
                    self.choices = Some((urls.into_iter().map(Listed::Url).collect(), 0));
                    return;
                }
            }
        }
        if let Some(wiki) = wiki {
            self.follow_wiki(wiki);
        } else if let Some(name) = target.filter(|s| argument.is_some() || s.contains(['/', '.'])) {
            self.refuse(format!("No such file: {name}"));
        } else {
            self.refuse("No link or file here");
        }
    }

    fn follow_wiki(&mut self, wiki: Wiki) {
        match wiki.headlines.as_slice() {
            [(at, _)] => {
                self.ed.go_to_headline(*at);
            }
            [] if self.file.read_only_reason().is_some() => self.refuse_read_only(),
            [] if wiki.word.chars().count() > otl::format::MAX_TEXT_CHARS => {
                self.refuse("A headline holds 254 characters")
            }
            [] => {
                self.wiki_word = Some(wiki.word);
                self.asking = Some(Asking::MakeHeadline);
            }
            _ => {
                let listed = |(at, text)| Listed::Headline(at, text);
                self.choices = Some((wiki.headlines.into_iter().map(listed).collect(), 0));
            }
        }
    }

    /// Ctrl+O switches outlines. F2 follows references.
    fn open_outline(&mut self, name: Option<&str>) {
        if let Some(name) = name {
            if name.trim().is_empty() || name.contains("://") || name.chars().any(char::is_control)
            {
                return self.refuse("Expected an outline filename");
            }
            let path = self.file.beside(name, &self.home);
            if !is_outline(&path) {
                return self.refuse("Expected an .OTL file");
            }
            return self.save(AfterSave::Switch(path), false);
        }
        match self.file.other_outlines() {
            Err(e) => self.refuse(format!("Cannot list outlines: {e}")),
            Ok(paths) if paths.is_empty() => self.refuse("No other .OTL files in this directory"),
            Ok(paths) => {
                let mut items: Vec<_> = paths
                    .into_iter()
                    .map(|(path, modified)| {
                        let name = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .replace(char::is_control, "?");
                        Listed::Outline(path, name, modified)
                    })
                    .collect();
                self.outlines_by_name = false;
                Listed::sort_outlines(&mut items, self.outlines_by_name);
                self.choices = Some((items, 0));
            }
        }
    }

    /// Hand a URL to the desktop to open. Only what `is_url` takes for one ever
    /// goes there, whatever a file holds: a web address, a `file://` address,
    /// or a local path. otled itself runs nothing. A file on this computer is
    /// looked for first, here and not while drawing, so that a path on a share
    /// that does not answer cannot hold up the screen.
    fn open(&mut self, url: &str) {
        if !is_url(url) {
            return self.refuse("Not opened: not an address or a path");
        }
        let file = url::local_path(url, &self.home);
        if file
            .as_deref()
            .is_some_and(|file| !Path::new(file).exists())
        {
            return self.refuse(format!("No such file: {url}"));
        }
        // A local path goes as the whole path, since `~` is the shell's.
        let handed = match file {
            Some(file) if kind(url) == "path" => file,
            _ => url.to_string(),
        };
        self.open_target(url, &handed);
    }

    fn open_target(&mut self, url: &str, handed: &str) {
        match (self.opener)(handed) {
            Ok(()) => self.say(format!("Opened {url}")),
            Err(e) => self.refuse(format!("Not opened: xdg-open: {e}")),
        }
    }

    fn refuse_read_only(&mut self) {
        self.refuse(
            self.file
                .read_only_reason()
                .unwrap_or("Read-only")
                .to_owned(),
        );
    }

    fn save(&mut self, after: AfterSave, confirmed: bool) {
        // Validate and lock the destination before touching the current file.
        // An overwrite question keeps just the path. On Y we read it afresh.
        let next = if let AfterSave::Switch(path) = &after {
            let opened = self.file.open_other(path).and_then(|(file, bytes)| {
                let editor = Editor::open(Some(&bytes), file.read_only_reason().is_some())?;
                Ok((file, editor))
            });
            match opened {
                Ok(next) => {
                    self.ed.set_clock(Clock::of((self.now)()));
                    self.ed.prepare_switch();
                    if self.ed.date_unfit() {
                        return self
                            .refuse("No room for the date: a headline holds 254 characters");
                    }
                    Some(next)
                }
                Err(e) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    return self
                        .refuse(format!("Cannot open {name}: {e}").replace(char::is_control, "?"));
                }
            }
        } else {
            None
        };

        // Like Ctrl+4, switching writes only an edited outline. Explicit saves
        // also write cursor and fold changes, even with no changed dot.
        if next.is_none() || self.ed.changed() {
            if self.file.read_only_reason().is_some() {
                return self.refuse_read_only();
            }
            if self.file.is_kept() {
                let abandon = self
                    .ed
                    .keymap()
                    .label(
                        otl::command::View::Outline,
                        EditorCommand::Abandon,
                        Form::NoArg,
                    )
                    .unwrap();
                let leave = if self.ed.note().is_some() {
                    format!(
                        "{} then {abandon}",
                        self.binding(EditorCommand::CloseNote, Form::NoArg)
                    )
                } else {
                    abandon
                };
                return self.refuse(format!(
                    "A kept version is not saved over: {leave} leaves it as it is"
                ));
            }
            match self.file.save(&self.ed.to_otl(), confirmed) {
                Ok(Save::Changed) => {
                    self.asking = Some(Asking::Overwrite(after));
                    return;
                }
                Ok(Save::SavedWithConcurrentVersion(path)) => {
                    self.ed.set_changed(false);
                    return self.say(format!("Saved. Concurrent edit kept at {}", path.display()));
                }
                Ok(Save::Saved) => {
                    self.ed.set_changed(false);
                    self.say("Saved");
                }
                Err(e) => return self.refuse(format!("Not saved: {e}")),
            }
        }
        match after {
            AfterSave::Stay => {}
            AfterSave::Leave => self.leaving = true,
            AfterSave::Switch(path) => {
                let (file, editor) = next.expect("validated destination");
                self.ed.switch_to(editor);
                self.name = path.to_string_lossy().replace(char::is_control, "?");
                self.say(file.read_only_reason().unwrap_or(""));
                self.file = file;
            }
        }
    }

    /// SKPlus's arrangement without its frame and key legend: one line at the top
    /// with all that otled has to say, and the outline below it. While a note's
    /// window is open the note is there in the outline's place.
    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let (width, height) = (usize::from(area.width), usize::from(area.height));
        if height < 3 || width < 20 {
            return; // too small to show an outline in
        }
        if let Some(review) = &self.query_review {
            let actions = if width >= 36 {
                "S strip  K/Enter keep  Esc cancel"
            } else {
                "S strip  K keep"
            };
            let mut lines = vec![Line::styled(actions, self.look.title)];
            if review.queries.len() > 1 {
                let bulk = if width >= 29 {
                    "A strip rest  N keep rest"
                } else {
                    "A all  N none"
                };
                lines.push(Line::styled(bulk, self.look.title));
            }
            lines.push(review.preview(width, self.look.query));
            frame.render_widget(Paragraph::new(lines), area);
            return;
        }
        self.ed.set_size(height - 1, width);

        let look = self.look;
        // A tag shows what it is worth at this moment.
        self.ed.set_clock(Clock::of((self.now)()));
        // The list of keys takes the place of the outline, or of the note.
        let mut key_list = Vec::new();
        if let Some(page) = self.help {
            let mut pages = key_list_pages(self.ed.key_list(), width, height - 1, look.title);
            self.help_pages = pages.len().max(1);
            let page = page.min(self.help_pages - 1);
            self.help = Some(page);
            if page < pages.len() {
                key_list = pages.swap_remove(page);
            }
        }
        let (status, question_end) = self.status_line(width);
        let mut lines = vec![status];
        lines.extend(key_list.into_iter().map(line_of));
        // So does the picker, the chosen one under the bar. It
        // moves up as far as it must for that one to show.
        let mut chosen_row = None;
        if let Some((items, chosen)) = &self.choices {
            let first = (chosen + 2).saturating_sub(height);
            chosen_row = Some(1 + chosen - first);
            for (n, item) in items.iter().enumerate().skip(first).take(height - 1) {
                let cells = [' ', ' ']
                    .into_iter()
                    .chain(item.text().chars())
                    .take(width);
                let cells: Vec<char> = cells.collect();
                let end = if n == *chosen { width } else { cells.len() };
                lines.push(line_of((0..end).map(|col| {
                    let style = match n == *chosen && col >= 1 {
                        true => look.bar,
                        false => Style::new(),
                    };
                    (cells.get(col).copied().unwrap_or(' '), style)
                })));
            }
        }
        // And so does the list of filters, each behind the letter that runs
        // it.
        if let Some(chosen) = self.filters.filter(|_| self.help.is_none()) {
            let first = (chosen + 2).saturating_sub(height);
            chosen_row = Some(1 + chosen - first);
            let rows = Filter::ALL.iter().enumerate();
            for (n, filter) in rows.skip(first).take(height - 1) {
                let letter = filter.letter().to_ascii_uppercase();
                let cells: Vec<char> = format!("  {letter}  {}", filter.name()).chars().collect();
                let end = if n == chosen { width } else { cells.len() };
                lines.push(line_of((0..end.min(width)).map(|col| {
                    let style = match n == chosen && col >= 1 {
                        true => look.bar,
                        false => Style::new(),
                    };
                    (cells.get(col).copied().unwrap_or(' '), style)
                })));
            }
        }
        // And so do the Search Options, a menu as SKPlus has one: its rows,
        // the cursor's under the bar.
        let options = match self.ed.prompt().filter(|_| self.help.is_none()) {
            Some(Prompt::Options { row }) => Some(*row),
            _ => None,
        };
        if let Some(at) = options {
            let first = (at + 2).saturating_sub(height);
            chosen_row = Some(1 + at - first);
            let rows = search::ROWS.iter().enumerate();
            for (row, name) in rows.skip(first).take(height - 1) {
                let value = self.ed.search_options().shown(row);
                let cells: Vec<char> = format!("  {name:<22}{value}").chars().collect();
                let end = if row == at { width } else { cells.len() };
                lines.push(line_of((0..end.min(width)).map(|col| {
                    let style = match row == at && col >= 1 {
                        true => look.bar,
                        false => Style::new(),
                    };
                    (cells.get(col).copied().unwrap_or(' '), style)
                })));
            }
        }
        // And so does the list of what the saves took away: a row for each
        // headline, with when it went, how many went with it, and what it was
        // under. A row whose text the outline has again is paler.
        if let Some(list) = self.lost.as_ref().filter(|_| self.help.is_none()) {
            let room = height - 1;
            self.lost_page = room;
            let first = (list.chosen + 1).saturating_sub(room);
            if list.typing.is_none() {
                chosen_row = Some(1 + list.chosen - first);
            }
            let rows = lost_rows(&list.rows, width);
            for (n, row) in rows.into_iter().enumerate().skip(first).take(room) {
                let cells: Vec<char> = row.chars().take(width).collect();
                let end = if n == list.chosen { width } else { cells.len() };
                lines.push(line_of((0..end).map(|col| {
                    let pale = match list.again[n] {
                        true => look.pale,
                        false => Style::new(),
                    };
                    let style = match n == list.chosen && col >= 1 {
                        true => look.bar.patch(pale),
                        false => pale,
                    };
                    (cells.get(col).copied().unwrap_or(' '), style)
                })));
            }
        }
        let listed = self.help.is_some()
            || self.choices.is_some()
            || self.filters.is_some()
            || options.is_some()
            || self.lost.is_some();
        let note = self.ed.note().filter(|_| !listed);
        if let Some(note) = note {
            // A URL in the note is set off, and so is the text that a Search
            // Replace asks about.
            let links = note.window_links();
            // And so is a WikiWord: one that a headline begins with, and one
            // that none begins with.
            let wiki = self.ed.note_wiki_links();
            let unmade = self.ed.note_wiki_unmade();
            let asked = self.ed.note_asked();
            let selected = self.ed.note_selection();
            let rows = note.window().into_iter().zip(links).enumerate();
            for (at, (row, links)) in rows {
                let asked = asked.as_ref().filter(|asked| asked.0 == at);
                let selection = selected
                    .iter()
                    .find(|(row, _)| *row == at)
                    .map(|(_, cols)| cols);
                let within = |words: &[Vec<std::ops::Range<usize>>], col: usize| {
                    let words = words.get(at).map_or(&[][..], |cols| &cols[..]);
                    words.iter().any(|word| word.contains(&col))
                };
                let cells: Vec<char> = row.chars().collect();
                let end = asked
                    .map_or(0, |asked| asked.1.end)
                    .max(cells.len())
                    .max(selection.map_or(0, |range| range.end));
                lines.push(line_of((0..end.min(width)).map(|col| {
                    let link = links.iter().any(|link| link.contains(&col));
                    let style = match asked.is_some_and(|asked| asked.1.contains(&col))
                        || selection.is_some_and(|range| range.contains(&col))
                    {
                        true => look.asked_in_note,
                        false if link => look.link,
                        false if within(&wiki, col) => look.wiki,
                        false if within(&unmade, col) => look.unmade,
                        false => Style::new(),
                    };
                    (cells.get(col).copied().unwrap_or(' '), style)
                })));
            }
        }
        let outline = if note.is_some() || listed {
            Vec::new()
        } else {
            self.ed.window()
        };
        for row in outline {
            // The bar, and the band of the marked block, run from where the
            // text starts to the window's edge: the marks before the text
            // are not on them.
            let band = match (row.current, row.in_block) {
                (true, true) => Some(look.bar_in_block),
                (true, false) => Some(look.bar),
                (false, true) => Some(look.block),
                (false, false) => None,
            };
            let cells: Vec<char> = row.text.chars().collect();
            let end = if band.is_some() { width } else { cells.len() };
            lines.push(line_of((0..end).map(|col| {
                let band = band.filter(|_| col >= row.text_from);
                let mark = row.marks.contains(&col);
                let asked = row.asked.as_ref().is_some_and(|asked| asked.contains(&col));
                let style = match (band, mark) {
                    _ if asked => look.asked,
                    (Some(band), _) => band,
                    (None, true) => look.mark,
                    (None, false) => Style::new(),
                };
                // A WikiWord that a headline begins with is a link, in the
                // WikiWords' color; one that none begins with has a line of
                // that color.
                let within =
                    |words: &[std::ops::Range<usize>]| words.iter().any(|word| word.contains(&col));
                let style = match (within(&row.links), within(&row.unmade)) {
                    (true, _) => style.patch(look.wiki),
                    (false, true) => style.patch(look.unmade),
                    (false, false) => style,
                };
                // A time tag has its own color, but not on a bar that is
                // reverse video. In a filter's view it is green if it holds
                // under the filter and red if it does not, on any bar.
                let tagged = row.tags.iter().find(|(cols, _)| cols.contains(&col));
                let style = match tagged.map(|(_, show)| show) {
                    Some(_) if asked => style,
                    Some(tag::Show::Known) if band.is_none() || look.tag_on_band => {
                        style.patch(look.tag)
                    }
                    Some(tag::Show::Holds) => style.patch(look.holds),
                    Some(tag::Show::Fails) => style.patch(look.fails),
                    _ => style,
                };
                // The headline that the WikiWord at the cursor leads to has
                // its first word, which is that word, in reverse video.
                let target = row.target.as_ref().is_some_and(|word| word.contains(&col));
                let style = match target && !asked {
                    true => style.patch(look.target),
                    false => style,
                };
                let style = if row
                    .selected
                    .as_ref()
                    .is_some_and(|range| range.contains(&col))
                {
                    look.asked
                } else {
                    style
                };
                match cells.get(col).copied().unwrap_or(' ') {
                    MARK_CLOSED if mark => (CLOSED_AS_DRAWN, style),
                    MARK_NOTE if mark && row.link => (LINK_AS_DRAWN, style),
                    // SKPlus's mark of the cursor's headline is not drawn:
                    // the bar says which headline that is.
                    _ if row.cursor_mark == Some(col) => (' ', style),
                    cell => (cell, style),
                }
            })));
        }
        frame.render_widget(Paragraph::new(lines), area);

        let at = match (question_end, self.ed.note()) {
            _ if chosen_row.is_some() => (2, chosen_row.unwrap_or(1)),
            (Some(col), _) => (col, 0),
            (None, Some(note)) => (note.cursor_col(), 1 + note.cursor_row()),
            (None, None) => (self.ed.cursor_col(), 1 + self.ed.cursor_row()),
        };
        frame.set_cursor_position(Position::new(at.0.min(width - 1) as u16, at.1 as u16));
    }

    /// The status line, and where the cursor goes on it while a question or a
    /// "Cannot" message is up. From the left: the file's name (`shown_name`);
    /// a dot once the outline has changed, set off as nothing else on the line
    /// is; what otled says or asks; then a rule to the window's edge. SKPlus
    /// has these on its frame's two lines and in a box over the window, with
    /// the cursor's line and level, which otled does not show. While a note's
    /// window is open, the name gives its place to the note's mark and the
    /// text of the note's headline.
    fn status_line(&self, width: usize) -> (Line<'static>, Option<usize>) {
        let len = |s: &str| s.chars().count();
        let look = self.look;
        // A list in the outline's place (the keys, the Search Options, a
        // note's URLs, what the saves took away) has the line for what it is
        // and for its keys: the file's name or the note's headline says
        // nothing about a list, and is left out. The dot stays.
        let listed = self.help.is_some()
            || self.choices.is_some()
            || self.filters.is_some()
            || self.lost.is_some()
            || matches!(self.ed.prompt(), Some(Prompt::Options { .. }));
        let (mut state, state_style) = if self.file.read_only_reason().is_some() {
            ("Read-only", look.read_only)
        } else if self.ed.changed() {
            (CHANGED, look.changed)
        } else {
            ("", Style::new())
        };
        // A question and a "Cannot" message have the cursor, as SKPlus's box has,
        // until a key answers.
        let notice = self.ed.notice();
        // A box that asks for a text is on the status line too: SKPlus's words
        // for it and the text around the cursor. A refusal takes the box's
        // place until the next key.
        let prompt = self.ed.prompt().filter(|_| self.help.is_none());
        let field = match prompt {
            Some(Prompt::Replace {
                text: field,
                with: None,
            }) => Some(("Search for:", field)),
            Some(Prompt::Replace {
                with: Some(field), ..
            }) => Some(("Replace with:", field)),
            Some(Prompt::Write { what, name }) => Some((write_asks(*what), name)),
            Some(Prompt::Options { .. }) => None,
            None if self.help.is_none() => {
                let asks = match self.ed.argument_count() {
                    2 => "Arg x2:",
                    3.. => "Arg x3:",
                    _ => "Arg:",
                };
                self.ed.argument_field().map(|field| (asks, field))
            }
            None => None,
        };
        // A search in the recovery list uses the same field layout,
        // with its cursor always at the end of the term.
        let lost = self.lost.as_ref().filter(|_| self.help.is_none());
        let field = field
            .map(|(asks, f)| (asks, f.text.as_slice(), f.cursor, f.offered()))
            .or_else(|| {
                let text = lost?.typing.as_deref()?;
                Some(("Find:", text, text.len(), false))
            });
        let boxed = field.is_some();
        let mut after_cursor = 0;
        let field =
            field
                .filter(|_| self.message.is_empty())
                .map(|(asks, bytes, cursor, offered)| {
                    // Before the box's words a rule and a space, and the dot with
                    // its rule if it shows; behind the text a space, the cursor's
                    // cell and a space.
                    // Leave at least four cells of the field in a narrow window.
                    if state == "Read-only" && width < len(state) + len(asks) + 13 {
                        state = "RO";
                    }
                    let before = match state.is_empty() {
                        true => 2,
                        false => len(state) + 5,
                    };
                    let asks = if matches!(prompt, Some(Prompt::Write { .. }))
                        && width < before + len(asks) + 8
                    {
                        "File:"
                    } else {
                        asks
                    };
                    let room = width.saturating_sub(before + len(asks) + 4);
                    let from = cursor
                        .saturating_sub(room / 2)
                        .min(bytes.len().saturating_sub(room));
                    let end = (from + room).min(bytes.len());
                    after_cursor = end - cursor;
                    let text: String = bytes[from..end].iter().map(|&b| screen_char(b)).collect();
                    (asks, text, offered)
                });
        let options = matches!(prompt, Some(Prompt::Options { .. }));
        let asks = self.asking.is_some() || notice.is_some() || self.help.is_some() || boxed;
        let keys = self.help.map(|page| {
            let place = match self.ed.note() {
                Some(_) => "a note",
                None => "the outline",
            };
            match self.help_pages {
                1 => format!("Keys in {place}: any key goes back"),
                pages => format!(
                    "Keys, page {} of {pages}: pgdn or pgup; any other key goes back",
                    page + 1
                ),
            }
        });
        // A text given last time is offered: it is drawn as chosen, since the
        // first character typed takes its place.
        let typed = field.as_ref().is_some_and(|(_, text, _)| !text.is_empty());
        let offered = match &field {
            Some((asks, text, true)) if !text.is_empty() => Some(asks.len() + 1),
            _ => None,
        };
        let (said, refused) = match (keys, self.asking.as_ref(), notice, self.ed.prefix()) {
            (Some(keys), ..) => (keys, false),
            (None, None, None, _) if field.is_some() => {
                let (asks, text, _) = field.unwrap_or_default();
                match text.is_empty() {
                    true => (asks.to_string(), false),
                    false => (format!("{asks} {text}"), false),
                }
            }
            (None, None, None, _) if options && self.message.is_empty() => {
                (OPTIONS_KEYS.to_string(), false)
            }
            (None, Some(asking), _, _) => (self.question(asking), false),
            (None, None, Some(notice), _) => {
                let mut text = notice.said();
                if let Notice::DeleteHeadline { note, hidden } = notice {
                    // A destructive question must fit even at 20 columns.
                    // Give it the entire row if the rules and dot won't fit.
                    let extra = if state.is_empty() { 5 } else { 8 + len(state) };
                    if len(text) + extra > width {
                        text = match (note, hidden) {
                            (true, true) => "Del branch+note? Y/N",
                            (true, false) => "Del line+note? Y/N",
                            _ => "Del branch? Y/N",
                        };
                        if len(text) + extra > width {
                            return (Line::from(text), Some(len(text)));
                        }
                    }
                }
                (text.to_string(), !notice.is_question())
            }
            (None, None, None, Some(key)) => (key.to_string(), false),
            (None, None, None, None) if lost.is_some() && self.message.is_empty() => {
                let (at, of) = lost.map_or((0, 0), |list| (list.chosen + 1, list.rows.len()));
                (
                    format!("Taken away by a save, {at} of {of}: Arg, {} find, enter restores, esc closes", self.find_keys(Form::TextArg)),
                    false,
                )
            }
            // Show the picker keys unless a command just reported a result.
            (None, None, None, None) if self.choices.is_some() && self.message.is_empty() => {
                let keys = match self.choices.as_ref().and_then(|(items, _)| items.first()) {
                    Some(Listed::Headline(..)) => HEADLINE_LIST_KEYS,
                    Some(Listed::Outline(..)) if self.outlines_by_name => {
                        "Outlines: A-Z  Tab newest first  Up/Down  Enter open  Esc cancel"
                    }
                    Some(Listed::Outline(..)) => {
                        "Outlines: newest first  Tab A-Z  Up/Down  Enter open  Esc cancel"
                    }
                    _ => URL_LIST_KEYS,
                };
                (keys.to_string(), false)
            }
            (None, None, None, None) if self.filters.is_some() && self.message.is_empty() => {
                (FILTER_KEYS.to_string(), false)
            }
            (None, None, None, None) if self.ed.argument_active() && self.message.is_empty() => {
                let text = match self.ed.argument_count() {
                    2 if self.ed.argument_form() == Form::StreamArg => {
                        "Arg x2: select a single line to find".to_owned()
                    }
                    2 => format!(
                        "Arg x2: {} use regex",
                        self.find_keys(self.ed.argument_form())
                    ),
                    3.. => format!(
                        "Arg x3: {} saves the outline",
                        self.binding(EditorCommand::Save, Form::NullArg3)
                    ),
                    _ => "Arg: type or move to select".to_owned(),
                };
                (text, false)
            }
            // With nothing else to say, what the time tag at the cursor is
            // worth at this moment.
            (None, None, None, None) if self.message.is_empty() && !listed => {
                (self.ed.tag_at_cursor().unwrap_or_default(), false)
            }
            (None, None, None, None) => {
                // A pasted search term can be much longer than the screen.
                // Keep it for a resize, but only style what could be visible.
                let shown: String = self.message.chars().take(width).collect();
                if state == "Read-only" && len(state) + 5 + len(&shown) > width {
                    state = "RO";
                }
                (shown, self.refused)
            }
        };
        let mut parts: Vec<(Part, String)> = [(Part::State, state.to_owned()), (Part::Said, said)]
            .into_iter()
            .filter(|(_, part)| !part.is_empty())
            .collect();
        // "═ part ═ part " and, for a question, the cursor's cell and a space.
        let taken = |parts: &[(Part, String)]| {
            let between = 3 * parts.len().saturating_sub(1);
            let text: usize = parts.iter().map(|(_, p)| len(p)).sum();
            3 + text + between + if asks { 2 } else { 0 }
        };
        // In a narrow window the name gives way: of a path its end is kept, as
        // long as the file's own name shows whole. What is left is cut at the
        // window's edge. Of a note's headline the start is kept, as much as
        // there is room for. (The one more is the rule that ends the line.)
        let others = taken(&parts) + if parts.is_empty() { 0 } else { 3 };
        let room = width.saturating_sub(others + 1);
        let noted = self.ed.note().is_some() && !listed;
        let headline = self.ed.current().filter(|_| noted);
        if let Some(headline) = headline {
            let text = headline.text.iter().map(|&b| screen_char(b));
            // The headline's mark is the one it has in the outline.
            let mark = match self.ed.urls().is_empty() {
                true => MARK_NOTE,
                false => LINK_AS_DRAWN,
            };
            let shown: String = [mark, ' '].into_iter().chain(text).take(room).collect();
            if len(&shown) > 2 || headline.text.is_empty() && room >= 1 {
                parts.insert(0, (Part::Headline, shown.trim_end().to_string()));
            }
        }
        let name: Vec<char> = shown_name(&self.name, &self.home).chars().collect();
        let file = name.iter().rev().take_while(|&&c| c != '/').count();
        // A hoisted headline is named after the file, its start at least, if
        // the window has room for both; the hoisted block, and a filter's
        // view, by the number of its parts, and by the headline that the
        // cursor's part is under in the outline, if there is room for that
        // too.
        let hoisted = self.ed.hoisted().filter(|_| headline.is_none() && !listed);
        let start = |h: &Headline| -> String {
            let text = h.text.iter().map(|&b| screen_char(b));
            text.take(HOIST_CHARS).collect()
        };
        let hoisted: Vec<String> = match hoisted {
            Some(Hoisted::Headline(h)) => vec![start(h)],
            Some(Hoisted::Parts(parts)) => {
                let what = self.ed.hoisted_by().map_or("the block", Filter::name);
                let parts = match parts {
                    1 => format!("{what}: 1 part"),
                    parts => format!("{what}: {parts} parts"),
                };
                let under = self.ed.part_under().map(start);
                let under = under.map(|under| format!("{parts}, under {}", under.trim_end()));
                under.into_iter().chain([parts]).collect()
            }
            None => Vec::new(),
        };
        let hoisted = hoisted.into_iter().map(|text| {
            let shown: String = [MARK_HOIST, ' '].into_iter().chain(text.chars()).collect();
            shown.trim_end().to_string()
        });
        let mut room = room;
        let mut hoisted = hoisted.filter(|shown| room >= file + 3 + len(shown));
        if let Some(hoisted) = hoisted.next() {
            room -= 3 + len(&hoisted);
            parts.insert(0, (Part::Hoist, hoisted));
        }
        if headline.is_none() && room >= file && !listed {
            let name: String = name[name.len().saturating_sub(room)..].iter().collect();
            parts.insert(0, (Part::Name, name));
        }

        // The line as cells, each with its style: only the rules between the
        // parts are rules, whatever a name or a headline holds.
        let plain = Style::new();
        let mut line: Vec<(char, Style)> = vec![('═', look.rule)];
        let put = |line: &mut Vec<(char, Style)>, text: &str, style: Style| {
            line.extend(text.chars().map(|c| (c, style)));
        };
        if parts.is_empty() {
            put(&mut line, "  ", plain);
        }
        for (i, (part, text)) in parts.iter().enumerate() {
            if i > 0 {
                put(&mut line, "═", look.rule);
            }
            put(&mut line, " ", plain);
            // The first character of a note's headline is a mark.
            let first = text.chars().next().map_or(0, char::len_utf8);
            let (mark, rest) = match part {
                Part::Headline | Part::Hoist => (look.mark, plain),
                Part::State => (state_style, state_style),
                Part::Said if refused => (look.refusal, look.refusal),
                Part::Name | Part::Said => (plain, plain),
            };
            match offered.filter(|_| *part == Part::Said) {
                Some(from) => {
                    put(&mut line, &text[..from], plain);
                    put(&mut line, &text[from..], look.bar);
                }
                None => {
                    put(&mut line, &text[..first], mark);
                    put(&mut line, &text[first..], rest);
                }
            }
            put(&mut line, " ", plain);
        }
        // The cursor: a space behind a question, right behind a text.
        let question_end =
            asks.then_some(line.len().saturating_sub(usize::from(typed) + after_cursor));
        if asks {
            put(&mut line, "  ", plain);
        }
        let fill = width.saturating_sub(line.len());
        put(&mut line, &"═".repeat(fill), look.rule);
        line.truncate(width);
        (line_of(line), question_end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::{Buffer, Cell};
    use std::fs;

    /// A top / B mid / C deep / D deepest / B2 mid leaf / E closed leaf / F open leaf,
    /// all open but E.
    const OUTLINE: &[u8] = include_bytes!("../../../testdata/cases/view-close-all/in.OTL");

    struct Scratch {
        dir: PathBuf,
        path: PathBuf,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    impl Scratch {
        /// The old versions that the saves have kept, the oldest first.
        fn kept(&self) -> Vec<Vec<u8>> {
            let Ok(dir) = fs::read_dir(self.dir.join(".kbackup")) else {
                return Vec::new();
            };
            let mut names: Vec<_> = dir.map(|e| e.unwrap().path()).collect();
            names.sort();
            names.iter().map(|name| fs::read(name).unwrap()).collect()
        }
    }

    /// An app on a copy of the outline in a folder of its own.
    fn app(test: &str) -> (App, Scratch) {
        let dir = std::env::temp_dir().join(format!("otled-app-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("T.OTL");
        fs::write(&path, OUTLINE).unwrap();
        let (file, bytes) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        (
            App::new(bytes.as_deref(), file, "T.OTL").unwrap(),
            Scratch { dir, path },
        )
    }

    fn keys(app: &mut App, keys: &str) {
        for name in keys.split_whitespace() {
            app.key(Key::parse(name).unwrap_or_else(|| panic!("{name}: not a key")));
        }
    }

    /// The screen as rows of text, the cursor's place, and the cells of the bar.
    struct Drawn {
        rows: Vec<String>,
        cursor: (u16, u16),
        bar: Vec<(u16, u16)>,
    }

    /// The screen's cells, and the cursor's place.
    fn cells(app: &mut App, width: u16, height: u16) -> (Buffer, (u16, u16)) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let at = terminal.get_cursor_position().unwrap();
        (terminal.backend().buffer().clone(), (at.x, at.y))
    }

    /// Where on the screen a cell is as `is` says, row by row.
    fn where_cells(buffer: &Buffer, is: impl Fn(&Cell) -> bool) -> Vec<(u16, u16)> {
        let area = buffer.area;
        let all = (0..area.height).flat_map(|y| (0..area.width).map(move |x| (x, y)));
        all.filter(|&at| is(&buffer[at])).collect()
    }

    fn draw(app: &mut App, width: u16, height: u16) -> Drawn {
        let (buffer, cursor) = cells(app, width, height);
        let mut rows = Vec::new();
        let mut bar = Vec::new();
        for y in 0..height {
            let mut row = String::new();
            for x in 0..width {
                let cell = &buffer[(x, y)];
                row.push_str(cell.symbol());
                if cell.modifier.contains(Modifier::REVERSED) {
                    bar.push((x, y));
                }
            }
            rows.push(row.trim_end().to_string());
        }
        Drawn { rows, cursor, bar }
    }

    #[test]
    fn a_second_session_browses_but_cannot_edit_or_save() {
        let (mut writer, scratch) = app("two-sessions");
        // Start the viewer on an unexpanded date word.
        writer.ed.paste("@tomorrow ").unwrap();
        let seed = writer.ed.to_otl();
        assert_eq!(writer.file.save(&seed, false).unwrap(), Save::Saved);
        let (file, bytes) = OutlineFile::open(scratch.path.to_str().unwrap()).unwrap();
        let mut view = App::new(bytes.as_deref(), file, "T.OTL").unwrap();
        let white_on_red = |app: &mut App, width| {
            let (buffer, _) = cells(app, width, 6);
            (0..width)
                .map(|x| &buffer[(x, 0)])
                .filter(|cell| cell.fg == Color::White && cell.bg == Color::Red)
                .map(Cell::symbol)
                .collect::<String>()
        };
        assert_eq!(white_on_red(&mut view, 90), "Read-only");
        let status = &draw(&mut view, 90, 6).rows[0];
        assert!(status.contains("Read-only") && status.contains("Another otled session"));
        let content = |app: &App| {
            app.ed
                .headlines()
                .iter()
                .map(|h| (h.level, h.text.clone(), h.note.clone()))
                .collect::<Vec<_>>()
        };
        let original = content(&view);
        keys(&mut view, "right down up f7 f8 a-[ a-]");
        for command in [
            "x", "del", "enter", "a-x", "c-d", "c-q a", "c-k y", "ins", "a-bksp", "c-k d",
        ] {
            keys(&mut view, command);
            assert!(
                view.refused && view.message.contains("Another otled session"),
                "{command}"
            );
            assert!(view.asking.is_none() && view.ed.prompt().is_none());
        }
        view.paste("https://example.test/");
        assert!(view.refused && view.asking.is_none());
        keys(&mut view, "f9");
        assert!(view.ed.note().is_some());
        for command in [
            "x", "enter", "tab", "del", "c-y", "c-d", "c-q a", "ins", "a-bksp",
        ] {
            keys(&mut view, command);
            assert!(view.refused, "{command}");
        }
        view.paste("one\ntwo");
        keys(&mut view, "esc f10");
        view.paste("B mid");
        assert!(draw(&mut view, 60, 6).rows[0].contains("Arg: B mid"));
        assert!(draw(&mut view, 20, 6).rows[0].contains("Arg: B mid"));
        assert_eq!(white_on_red(&mut view, 20), "RO");
        keys(&mut view, "f3");
        assert!(draw(&mut view, 20, 6).rows[0].contains("RO ═ +Found \"B mid"));
        keys(&mut view, "f10 right right right right right c-c");
        assert!(view.copied.as_deref().is_some_and(|s| s.contains("B mid")));
        view.clipboard = Box::new(|| Ok("desk".into()));
        keys(&mut view, "c-v a-y esc c-c");
        assert_eq!(view.copied.as_deref(), Some("desk"));
        keys(&mut view, "f1");
        assert!(draw(&mut view, 60, 6).rows[0].contains("Read-only"));
        keys(&mut view, "esc");
        assert_eq!(content(&view), original);
        assert!(!view.ed.changed());
        keys(&mut view, "c-k w c o p y");
        assert!(draw(&mut view, 20, 6).rows[0].contains("File: copy"));
        keys(&mut view, "enter");
        assert!(scratch.dir.join("copy.OTL").is_file());
        assert_eq!(fs::read(&scratch.path).unwrap(), seed);
        assert_eq!(scratch.kept().len(), 1);
        keys(&mut view, "esc");
        assert!(!view.leaving);
        keys(&mut view, "c-4");
        assert!(view.leaving && view.asking.is_none());
        keys(&mut writer, "x c-k d");
        assert_ne!(fs::read(&scratch.path).unwrap(), seed);
    }

    #[test]
    fn a_narrow_window_can_show_a_replace_prompt_with_an_offered_text() {
        let (mut app, _scratch) = app("narrow-offer");
        keys(&mut app, "x c-pgup c-q a x enter enter q c-q a");
        assert!(matches!(app.ed.prompt(), Some(Prompt::Replace { text, .. }) if text.offered()));
        for width in 20..45 {
            draw(&mut app, width, 6);
        }
        assert!(draw(&mut app, 60, 6).rows[0].contains("Search for: x"));
    }

    #[test]
    fn a_paste_while_choosing_a_filter_leaves_the_outline_alone() {
        let (mut app, _scratch) = app("filter-paste");
        let before = app.ed.to_otl();
        keys(&mut app, "a-f");
        for text in ["hidden", "https://example.test"] {
            app.paste(text);
            assert!(app.filters.is_some() && app.asking.is_none());
            assert_eq!(app.ed.to_otl(), before);
            assert!(!app.ed.changed());
        }
    }

    #[test]
    fn a_key_log_is_private_before_the_first_event() {
        let (_app, scratch) = app("keylog-mode");
        let path = scratch.dir.join("events");
        let log = open_keylog(&path).unwrap();
        assert_eq!(log.metadata().unwrap().permissions().mode() & 0o077, 0);
        drop(log);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            open_keylog(&path).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(fs::read(&path).unwrap().is_empty());
    }

    /// WezTerm's own colors, and Solarized Light's.
    const DARK: Colors = Colors {
        text: (0xb2, 0xb2, 0xb2),
        background: (0, 0, 0),
    };
    const LIGHT: Colors = Colors {
        text: (0x65, 0x7b, 0x83),
        background: (0xfd, 0xf6, 0xe3),
    };

    #[test]
    fn the_bar_is_a_band_between_the_terminal_s_two_colors() {
        let (mut app, _scratch) = app("band");
        keys(&mut app, "down kp-");
        let reversed = draw(&mut app, 40, 9).bar;
        assert_eq!(reversed.len(), 35);
        for (colors, band) in [
            (DARK, Color::Rgb(0x27, 0x27, 0x27)),
            (LIGHT, Color::Rgb(0xdc, 0xdb, 0xce)),
        ] {
            app.look = Look::new(Some(colors));
            let (buffer, _) = cells(&mut app, 40, 9);
            // The same cells as the bar in reverse video, and no other cell has
            // a background of its own.
            assert_eq!(where_cells(&buffer, |cell| cell.bg == band), reversed);
            assert_eq!(
                where_cells(&buffer, |cell| cell.bg != Color::Reset),
                reversed
            );
            assert!(
                where_cells(&buffer, |cell| cell.modifier.contains(Modifier::REVERSED)).is_empty()
            );
            // The text on it is the terminal's, as everywhere.
            assert!(reversed.iter().all(|&at| buffer[at].fg == Color::Reset));
        }
    }

    /// The headlines of the marked block have a cyan band, and the bar on one
    /// of them is that band made lighter, not the bar of any other headline.
    #[test]
    fn the_marked_block_is_a_band_of_its_own() {
        let (mut app, _scratch) = app("block");
        // A note on C deep; B mid, C deep and D deepest are the block, and the
        // cursor is on C deep.
        keys(&mut app, "down down f9 x esc up f7 down down f8 up");
        app.look = Look::new(Some(DARK));
        let bar = between(DARK.background, DARK.text, BAR_STRENGTH);
        let (band, bar_in_block) = block_bands(DARK);
        // On a black background the band is a dark cyan, and none of the
        // three is another's color.
        assert_eq!(band, Color::Rgb(0x00, 0x3c, 0x3c));
        assert!(band != bar && bar_in_block != bar && bar_in_block != band);
        let cols = |from: u16, y: u16| (from..40).map(|x| (x, y)).collect::<Vec<_>>();
        let (buffer, _) = cells(&mut app, 40, 9);
        assert_eq!(
            draw(&mut app, 40, 9).rows[2..5],
            ["     B mid", "      ≡C deep", "         D deepest"]
        );
        // Each band starts where its headline's text does.
        let block = [cols(5, 2), cols(9, 4)].concat();
        assert_eq!(where_cells(&buffer, |cell| cell.bg == band), block);
        assert_eq!(
            where_cells(&buffer, |cell| cell.bg == bar_in_block),
            cols(7, 3)
        );
        assert!(where_cells(&buffer, |cell| cell.bg == bar).is_empty());
        // The note's mark is before the text, and not on the band.
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == Color::Cyan),
            [(6, 3)]
        );

        // With the cursor outside the block, its bar is as ever.
        keys(&mut app, "c-pgup");
        let (buffer, _) = cells(&mut app, 40, 9);
        assert_eq!(where_cells(&buffer, |cell| cell.bg == bar), cols(3, 1));
        assert_eq!(
            where_cells(&buffer, |cell| cell.bg == band),
            [cols(5, 2), cols(7, 3), cols(9, 4)].concat()
        );
        // Block Mark Hide/Display takes the band away, and brings it back.
        keys(&mut app, "c-k h");
        let (buffer, _) = cells(&mut app, 40, 9);
        let banded = |cell: &Cell| cell.bg != Color::Reset;
        assert_eq!(where_cells(&buffer, banded), cols(3, 1));
        keys(&mut app, "c-k h down down");

        // A terminal that has not told its colors: reverse video for both, the
        // block's dim.
        app.look = Look::new(None);
        let (buffer, _) = cells(&mut app, 40, 9);
        assert_eq!(
            draw(&mut app, 40, 9).bar,
            [cols(5, 2), cols(7, 3), cols(9, 4)].concat()
        );
        let dim = |cell: &Cell| cell.modifier.contains(Modifier::REVERSED | Modifier::DIM);
        assert_eq!(where_cells(&buffer, dim), block);
    }

    #[test]
    fn the_marks_the_dot_a_refusal_and_the_rules_have_their_styles() {
        let (mut app, _scratch) = app("styles");
        // A note on B mid, which is then closed; the cursor on A top; a refusal.
        keys(&mut app, "down f9 x esc kp- kp- up tab");
        app.look = Look::new(Some(DARK));
        let (buffer, _) = cells(&mut app, 64, 6);
        let Drawn { rows, .. } = draw(&mut app, 64, 6);
        assert_eq!(
            rows[..3],
            [
                "═ T.OTL ═ ● ═ Cannot demote here   ═════════════════════════════",
                "   A top",
                "   ▶≡B mid",
            ]
        );
        let cols = |from: u16, to: u16, y: u16| (from..to).map(|x| (x, y)).collect::<Vec<_>>();
        // The marks of a closed headline and of a note; not the cursor's mark.
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == Color::Cyan),
            cols(3, 5, 2)
        );
        // The dot is amber, and nothing else is. It has no ground: the one
        // ground on the screen is the bar's, on the row below.
        let amber = Color::Rgb(AMBER.0, AMBER.1, AMBER.2);
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == amber),
            cols(10, 11, 0)
        );
        let grounds = where_cells(&buffer, |cell| cell.bg != Color::Reset);
        assert!(grounds.iter().all(|at| at.1 == 1));
        // On a light background the dot is darker, to show there.
        app.look = Look::new(Some(LIGHT));
        let (light, _) = cells(&mut app, 64, 6);
        let dot = &light[(10, 0)];
        assert_eq!(
            (dot.fg, dot.bg),
            (between(AMBER, LIGHT.text, CHANGED_DARKER), Color::Reset)
        );
        app.look = Look::new(Some(DARK));
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == Color::Red),
            cols(14, 32, 0)
        );
        // The rules, halfway from the text's color to the background's. Without
        // the terminal's colors they are dim, as far as the terminal dims them.
        let rules = [cols(0, 1, 0), cols(8, 9, 0), cols(12, 13, 0)].concat();
        let rules = [rules, cols(35, 64, 0)].concat();
        let half = Color::Rgb(0x59, 0x59, 0x59);
        assert_eq!(where_cells(&buffer, |cell| cell.fg == half), rules);
        assert!(where_cells(&buffer, |cell| cell.modifier.contains(Modifier::DIM)).is_empty());
        app.look = Look::new(None);
        let (plain, _) = cells(&mut app, 64, 6);
        assert_eq!(
            where_cells(&plain, |cell| cell.modifier.contains(Modifier::DIM)),
            rules
        );
        // And the dot is the terminal's yellow, with no ground.
        let dot = &plain[(10, 0)];
        assert_eq!((dot.fg, dot.bg), (Color::Yellow, Color::Reset));
        app.look = Look::new(Some(DARK));

        // What is said without a refusal, and what is asked, are plain.
        keys(&mut app, "down c-k d");
        let (buffer, _) = cells(&mut app, 64, 6);
        assert!(draw(&mut app, 64, 6).rows[0].starts_with("═ T.OTL ═ Saved ═"));
        assert!(where_cells(&buffer, |cell| cell.fg == Color::Red).is_empty());
        assert!(where_cells(&buffer, |cell| cell.fg == amber).is_empty());
        keys(&mut app, "x c-k q");
        let (buffer, _) = cells(&mut app, 64, 6);
        assert!(draw(&mut app, 64, 6).rows[0].contains("Abandon changes? (Y/N)"));
        assert!(where_cells(&buffer, |cell| cell.fg == Color::Red).is_empty());
        keys(&mut app, "n f6");
        let (buffer, _) = cells(&mut app, 64, 6);
        assert!(draw(&mut app, 64, 6).rows[0].starts_with("═ T.OTL ═ ● ═ F6 is not a command"));
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == Color::Red),
            cols(14, 49, 0)
        );
    }

    #[test]
    fn tell_inspects_a_sequence_without_saving_or_interrupting_typing() {
        let (mut app, scratch) = app("tell");
        keys(&mut app, "end space @ w e d a-t");
        assert!(draw(&mut app, 80, 6).rows[0].contains("Tell: press a key"));
        app.paste("https://example.org/?x");
        keys(&mut app, "c-k");
        assert!(draw(&mut app, 80, 6).rows[0].contains("c-k  Press the second key"));
        app.paste("ignored");
        keys(&mut app, "c-d");
        assert_eq!(app.message, "c-k d  Save (NOARG)");
        assert!(app.ed.prefix().is_none() && app.asking.is_none());
        keys(&mut app, "a-t c-4");
        assert_eq!(app.message, "c-4  Exit (NOARG)");
        assert!(!app.leaving && scratch.kept().is_empty());
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        assert_eq!(app.ed.headlines()[0].text, b"A top @wed");
        keys(&mut app, "x a-bksp");
        assert!(!app.ed.changed());
    }

    #[test]
    fn tell_reports_all_forms_in_the_current_view() {
        let (mut app, _scratch) = app("tell-views");
        for (key, expected) in [
            (
                "f2",
                "F2  OpenTarget (NOARG+TEXTARG+NULLEOW+BOXSTR)  Save (NULLARG x3)",
            ),
            ("f3", "F3  FindForward (NOARG+TEXTARG+NULLEOW+BOXSTR)"),
            ("a-y", "a-y  ClipText (NOARG+NULLARG)"),
            ("kp+", "kp+  OpenOneLevel (NOARG)  Copy (BOXARG)"),
            ("kp-", "kp-  CloseOneLevel (NOARG)  Cut (BOXARG)"),
            ("as-x", "as-x  Cut (BOXARG)"),
            ("c-x", "c-x  unassigned"),
            ("c-i", "c-i  unassigned"),
            ("c-q u", "c-q u  unassigned"),
            ("c-q y", "c-q y  unassigned"),
            ("home", "home  StartOfLine (NOARG+NULLARG+BOXARG)"),
            ("end", "end  EndOfLine (NOARG+NULLARG+BOXARG)"),
            ("del", "del  DeleteChar (NOARG+BOXARG)"),
            ("c-s", "c-s  Reverse (NOARG+BOXARG)"),
            ("a-t", "a-t  Tell (NOARG)"),
            ("x", "x  type 'x' (NOARG)"),
            ("—", "—  type '-' (NOARG)"),
            ("€", "€  unsupported character (NOARG)"),
            ("f6", "F6  unassigned"),
            ("c-q x", "c-q x  unassigned"),
        ] {
            keys(&mut app, &format!("a-t {key}"));
            assert!(draw(&mut app, 80, 6).rows[0].contains(expected), "{key}");
        }
        assert!(!app.ed.changed());
        keys(&mut app, "f9 a a-t esc");
        assert_eq!(app.message, "esc  CloseNote (NOARG)");
        keys(&mut app, "a-t kp+");
        assert_eq!(
            app.message,
            "kp+  type '+' (NOARG)  Copy (BOXARG+STREAMARG)"
        );
        keys(&mut app, "a-t kp-");
        assert_eq!(app.message, "kp-  type '-' (NOARG)  Cut (BOXARG+STREAMARG)");
        keys(&mut app, "a-t as-x");
        assert_eq!(app.message, "as-x  Cut (BOXARG+STREAMARG)");
        keys(&mut app, "a-t c-x");
        assert_eq!(app.message, "c-x  unassigned");
        keys(&mut app, "a-t c-i");
        assert_eq!(app.message, "c-i  Tab (NOARG)");
        keys(&mut app, "a-t del");
        assert_eq!(app.message, "del  DeleteChar (NOARG+BOXARG+STREAMARG)");
        keys(&mut app, "a-t c-q y");
        assert_eq!(app.message, "c-q y  unassigned");
        keys(&mut app, "a-t c-k d");
        assert_eq!(app.message, "c-k d  unassigned");
        keys(&mut app, "b a-bksp");
        assert!(app.ed.note().is_some() && !app.ed.changed());
    }

    #[test]
    fn a_two_key_tell_binding_preserves_typing_in_both_views() {
        let (mut app, _scratch) = app("tell-prefix");
        for open in ["", "f9"] {
            keys(&mut app, open);
            app.ed
                .rebind(app.ed.view(), EditorCommand::Tell, &[Form::NoArg], "c-p t")
                .unwrap();
            keys(&mut app, "a c-p t c-k q");
            assert!(app.asking.is_none() && app.ed.prefix().is_none());
            assert!(!app.leaving);
            keys(&mut app, "b a-bksp");
            assert!(!app.ed.changed(), "{:?}", app.ed.view());
        }
    }

    #[test]
    fn tell_follows_reassigned_keys_and_argument_forms() {
        use otl::command::{Command as Cmd, View};
        let (mut app, _scratch) = app("tell-remapped");
        app.ed
            .rebind(View::Outline, Cmd::Tell, &[Form::NoArg], "F6")
            .unwrap();
        app.ed
            .rebind(View::Outline, Cmd::Reverse, &[Form::BoxArg], "c-p r")
            .unwrap();
        keys(&mut app, "f6 a-t");
        assert_eq!(app.message, "a-t  unassigned");
        keys(&mut app, "f6 c-s");
        assert_eq!(app.message, "c-s  Reverse (NOARG)");
        keys(&mut app, "f6 c-p R");
        assert_eq!(app.message, "c-p r  Reverse (BOXARG)");
    }

    #[test]
    fn help_and_hints_follow_session_assignments() {
        use otl::command::{Command as Cmd, View};
        let (mut app, scratch) = app("remap-help");
        for (command, form, names) in [
            (Cmd::Save, Form::NullArg3, "F6"),
            (Cmd::Exit, Form::NoArg, "c-5"),
            (Cmd::FindBackward, Form::NullArg, "F11"),
        ] {
            app.ed
                .rebind(View::Outline, command, &[form], names)
                .unwrap();
        }
        keys(&mut app, "esc");
        assert_eq!(app.message, "Ctrl+5 saves changes and exits");
        keys(&mut app, "f1");
        let help = draw(&mut app, 200, 120).rows.join("\n");
        assert!(help.contains("Arg x3 F6") && !help.contains("Arg x3 F2"));
        assert!(help.contains("c-5") && !help.contains("c-4"));
        assert!(help.contains("NULLEOW F11"));
        keys(&mut app, "esc a-t f11");
        assert_eq!(app.message, "F11  FindBackward (NULLEOW)");
        keys(&mut app, "x f10 f10");
        assert!(draw(&mut app, 80, 6).rows[0].contains("F3/F11 use regex"));
        keys(&mut app, "f10");
        assert!(draw(&mut app, 80, 6).rows[0].contains("F6 saves the outline"));
        keys(&mut app, "f6");
        assert_eq!(fs::read(&scratch.path).unwrap(), app.ed.to_otl());
        assert!(!app.leaving);
    }

    #[test]
    fn a_multiline_selection_does_not_offer_regex_find() {
        let (mut app, _scratch) = app("stream-hint");
        keys(&mut app, "f9 a enter b f10 f10 left left");
        assert_eq!(app.ed.argument_form(), Form::StreamArg);
        assert!(draw(&mut app, 80, 6).rows[0].contains("select a single line"));
    }

    #[test]
    fn recovery_takes_a_bound_find_direction_before_the_enter_default() {
        use otl::command::{Command as Cmd, View};
        let (mut app, _scratch) = app("remap-recovery-enter");
        app.ed
            .rebind(View::Outline, Cmd::FindBackward, &[Form::TextArg], "enter")
            .unwrap();
        keys(&mut app, "down down c-y c-k d c-pgdn up c-y c-k d a-h");
        assert!(draw(&mut app, 96, 8).rows[0].contains("F3/enter find"));
        keys(&mut app, "down f10 c l o s e d enter");
        assert_eq!(app.lost.as_ref().unwrap().chosen, 0);
        assert_eq!(app.message, r#"-Found "closed""#);
        assert!(!app.ed.changed());
    }

    #[test]
    fn recovery_search_reports_the_cp437_text_it_actually_matched() {
        let (mut app, _scratch) = app("recovery-query");
        keys(&mut app, "home ? → c-k d c-y c-k d a-h f10");
        app.key(Key::new(Base::Char('€'), false, false, false));
        assert!(draw(&mut app, 80, 8).rows[0].contains("cannot hold the character €"));
        assert_eq!(app.lost.as_ref().unwrap().typing.as_deref(), Some(&[][..]));
        keys(&mut app, "→ f3");
        assert_eq!(app.message, r#"+Found "→""#);
        assert_eq!(app.lost.as_ref().unwrap().find, [cp437_byte('→').unwrap()]);
        keys(&mut app, "f10 d e e p space a b c d e f g h");
        let screen = draw(&mut app, 20, 8);
        assert!(screen.rows[0].contains("abcdefgh"));
        assert!(screen.cursor.0 < 20 && screen.cursor.1 == 0);
    }

    #[test]
    fn recovery_uses_remapped_find_keys_without_running_document_commands() {
        use otl::command::{Command as Cmd, View};
        let (mut app, _scratch) = app("remap-recovery");
        app.ed
            .rebind(
                View::Outline,
                Cmd::Arg,
                &Cmd::Arg.forms(View::Outline),
                "F6",
            )
            .unwrap();
        app.ed
            .rebind(
                View::Outline,
                Cmd::FindForward,
                &Cmd::FindForward.forms(View::Outline),
                "c-p s",
            )
            .unwrap();
        keys(&mut app, "down down c-y c-k d a-h F6 d e e p c-p s");
        assert_eq!(app.lost.as_ref().unwrap().find, b"deep");
        assert_eq!(app.message, r#"+Found "deep""#);
        assert!(!app.ed.argument_active());
        keys(&mut app, "c-p enter");
        assert!(app.lost.is_some());
        keys(&mut app, "esc");
        assert!(app.lost.is_none() && app.ed.prefix().is_none());
        assert!(!app.ed.changed());
    }

    #[test]
    fn f1_lists_the_keys_until_the_next_key() {
        let (mut app, _scratch) = app("keys");
        keys(&mut app, "down f1");
        let Drawn { rows, cursor, bar } = draw(&mut app, 120, 50);
        assert!(rows[0].starts_with("═ Keys, page 1 of 2:"));
        assert!(!rows[0].contains("T.OTL"));
        assert_eq!(cursor.1, 0);
        assert!(bar.is_empty());
        assert_eq!(
            rows[1].split_whitespace().collect::<Vec<_>>(),
            ["Moving", "Headlines"]
        );
        assert!(rows[2].contains("Go to Previous Headline"));
        assert!(rows[2].contains("Headline Open One Level"));
        let (buffer, _) = cells(&mut app, 120, 50);
        let bold = where_cells(&buffer, |cell| cell.modifier.contains(Modifier::BOLD));
        assert_eq!(bold[..6], (0..6).map(|x| (x, 1)).collect::<Vec<_>>());

        keys(&mut app, "pgdn");
        let next = draw(&mut app, 120, 50);
        assert!(next.rows[0].starts_with("═ Keys, page 2 of 2:"));
        let (buffer, _) = cells(&mut app, 120, 50);
        let next_bold = where_cells(&buffer, |cell| cell.modifier.contains(Modifier::BOLD));
        let titles: usize = app
            .ed
            .key_list()
            .iter()
            .map(|g| g.title.chars().count())
            .sum();
        assert_eq!(bold.len() + next_bold.len(), titles);

        // Every command is on a page under its keys.
        let all: Vec<_> = rows.iter().chain(&next.rows).collect();
        for (keys, name) in app.ed.key_list().iter().flat_map(|group| &group.commands) {
            assert!(
                all.iter()
                    .any(|line| line.contains(name) && line.contains(keys)),
                "{keys}: {name}"
            );
        }
        // A key other than a page turn closes the list without editing.
        keys(&mut app, "x");
        let Drawn { rows, .. } = draw(&mut app, 120, 40);
        assert_eq!(rows[1..3], ["   A top", "     B mid"]);
        assert!(!app.ed.changed());
    }

    #[test]
    fn a_list_of_keys_too_long_for_the_window_has_pages() {
        let (mut app, _scratch) = app("pages");
        keys(&mut app, "f1");
        // 20 rows for the list, one column wide: six pages.
        let mut seen = Vec::new();
        let turns = [
            (1, "pgdn"),
            (2, "pgdn"),
            (3, "pgdn"),
            (4, "pgdn"),
            (5, "pgdn"),
            (6, "pgdn"),
            (6, "pgup"),
            (5, "x"),
        ];
        for (page, next) in turns {
            let Drawn { rows, .. } = draw(&mut app, 64, 21);
            let said = format!("Keys, page {page} of 6: pgdn or pgup; any other key goes back");
            assert!(rows[0].contains(&said), "{}", rows[0]);
            if seen.len() < page {
                seen.push(rows[1..].join("\n"));
            }
            keys(&mut app, next);
        }
        assert!(app.help.is_none());
        // Between them the six pages have every command once.
        let seen = seen.join("\n");
        for (keys, name) in app.ed.key_list().iter().flat_map(|group| &group.commands) {
            let lines = seen.lines().filter(|line| line.contains(name)).count();
            assert_eq!(lines, 1, "{keys}: {name}");
        }
        // No page starts with an empty row or ends with a title.
        keys(&mut app, "f1");
        for _ in 0..6 {
            let Drawn { rows, .. } = draw(&mut app, 64, 21);
            assert_ne!(rows[1], "");
            let last = rows.iter().rposition(|row| !row.is_empty()).unwrap();
            assert!(rows[last].starts_with("  "), "{}", rows[last]);
            keys(&mut app, "pgdn");
        }
        // On the first page pgup stays there, on the last pgdn does.
        assert_eq!(app.help, Some(5));
        keys(&mut app, "pgup pgup pgup pgup pgup pgup");
        assert_eq!(app.help, Some(0));
    }

    #[test]
    fn f1_groups_notes_links_and_clipboards_in_both_views() {
        let (mut app, _scratch) = app("help-sections");
        for (view, note_key) in [("f1", "F9, kp*"), ("esc f9 f1", "esc")] {
            keys(&mut app, view);
            let rows = draw(&mut app, 80, 130).rows;
            let section = |title: &str| {
                let start = rows.iter().position(|row| row == title).unwrap();
                rows[start + 1..]
                    .iter()
                    .take_while(|row| row.starts_with("  "))
                    .map(|row| row.trim_start().split_once("  ").unwrap().0)
                    .collect::<Vec<_>>()
            };
            assert_eq!(section("Notes"), [note_key, "c-q w", "c-q z"]);
            assert_eq!(section("Links"), ["F2", "a-left", "a-right"]);
            assert_eq!(section("Arguments"), ["kp-center, F10", "a-d", "a-y"]);
            assert_eq!(
                section("OTL text ↔ session clipboard"),
                ["kp+, as-c", "kp-, as-x", "ins"]
            );
            assert_eq!(
                section("Session clipboard ↔ desktop clipboard"),
                ["c-c", "c-v"]
            );
        }
    }

    #[test]
    fn note_help_fits_argument_names_and_aliases_in_eighty_columns() {
        use otl::command::View;
        let (mut app, _scratch) = app("help-arg-aliases");
        app.ed
            .rebind(View::Note, EditorCommand::Arg, &[Form::NoArg], "F6")
            .unwrap();
        keys(&mut app, "f9 f1");
        let help = draw(&mut app, 80, 80).rows.join("\n");
        assert!(help.contains("NULLARG+TEXTARG+BOXARG+STREAMARG kp-center, F10"));
        for (_, description) in app.ed.key_list().iter().flat_map(|group| &group.commands) {
            assert!(help.contains(description), "{description}");
        }
    }

    #[test]
    fn f1_in_a_note_lists_the_note_s_keys() {
        let (mut app, _scratch) = app("note-keys");
        keys(&mut app, "down f9 o n e f1");
        let Drawn { rows, cursor, .. } = draw(&mut app, 120, 40);
        assert!(
            rows[0].starts_with("═ ● ═ Keys in a note: any key goes back   ═"),
            "{}",
            rows[0]
        );
        // Nor the note's headline; the dot stays.
        assert!(!rows[0].contains("B mid"), "{}", rows[0]);
        assert_eq!(cursor.1, 0);
        assert!(rows[1].starts_with("Moving in a note"), "{}", rows[1]);
        assert!(rows
            .iter()
            .any(|row| row.contains("esc") && row.contains("Close the note")));
        assert!(rows
            .iter()
            .any(|row| row.contains("a-bksp") && row.contains("Undo last change")));
        // The note is as it was, and still open.
        keys(&mut app, "x");
        let Drawn { rows, cursor, .. } = draw(&mut app, 120, 40);
        assert_eq!(rows[1], "one");
        assert_eq!(cursor, (3, 1));
        keys(&mut app, "x");
        assert_eq!(draw(&mut app, 120, 40).rows[1], "onex");
    }

    #[test]
    fn the_mark_of_a_closed_headline_is_drawn_as_a_full_triangle() {
        let (mut app, _scratch) = app("triangle");
        // B mid closed, and code page 437's pointer typed into its text.
        keys(&mut app, "down kp- kp- ►");
        let Drawn { rows, .. } = draw(&mut app, 40, 6);
        assert_eq!(rows[2], "   ▶ ►B mid");
        // The library's row has SKPlus's character in both places.
        assert_eq!(app.ed.window()[1].text, "   ►▌►B mid");
    }

    /// SKPlus has a half block before the text of the cursor's headline, as
    /// its mark, and starts the bar there. otled draws none: its bar starts
    /// at the text, and is all that says where the cursor is.
    #[test]
    fn the_cursor_s_headline_has_its_bar_and_no_mark_before_the_text() {
        let (mut app, _scratch) = app("nomark");
        // On B mid, and code page 437's half block typed into its text.
        keys(&mut app, "down ▌");
        let Drawn { rows, bar, .. } = draw(&mut app, 40, 6);
        assert_eq!(rows[2], "     ▌B mid");
        assert_eq!(bar, (5..40).map(|x| (x, 2)).collect::<Vec<_>>());
        // The library's row has SKPlus's mark, and says where it is.
        let row = &app.ed.window()[1];
        assert_eq!(row.text, "    ▌▌B mid");
        assert_eq!(row.cursor_mark, Some(4));
        // A note's mark is in that column, on the cursor's headline too,
        // and the bar starts behind it.
        keys(&mut app, "kp* n esc");
        let Drawn { rows, bar, .. } = draw(&mut app, 40, 6);
        assert_eq!(rows[2], "    ≡▌B mid");
        assert_eq!(bar[0], (5, 2));
        assert_eq!(app.ed.window()[1].cursor_mark, None);
    }

    /// A window that a long headline has moved sideways has text in its first
    /// column, and the bar starts there: a half block there is the text's.
    #[test]
    fn a_half_block_in_the_text_is_drawn_where_the_window_has_moved_sideways() {
        let (mut app, _scratch) = app("nomark-wide");
        keys(&mut app, &"▌ ".repeat(30));
        let Drawn { rows, bar, .. } = draw(&mut app, 20, 6);
        let row = &app.ed.window()[0];
        assert_eq!(row.cursor_mark, None);
        assert_eq!(rows[1], "▌".repeat(18) + "A");
        assert_eq!(rows[1], row.text);
        assert_eq!(bar, (0..20).map(|x| (x, 1)).collect::<Vec<_>>());
    }

    #[test]
    fn a_note_s_mark_has_its_color_before_the_bar_and_in_the_status_line() {
        let (mut app, _scratch) = app("mark");
        keys(&mut app, "down f9 x esc");
        app.look = Look::new(Some(DARK));
        let (buffer, _) = cells(&mut app, 50, 6);
        assert_eq!(draw(&mut app, 50, 6).rows[2], "    ≡B mid");
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == Color::Cyan),
            [(4, 2)]
        );
        // The bar starts at the text, behind the mark.
        assert_eq!(buffer[(4, 2)].bg, Color::Reset);
        assert_eq!(buffer[(5, 2)].bg, Color::Rgb(0x27, 0x27, 0x27));
        // So it does where the bar is reverse video.
        app.look = Look::new(None);
        let (buffer, _) = cells(&mut app, 50, 6);
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == Color::Cyan),
            [(4, 2)]
        );
        assert_eq!(draw(&mut app, 50, 6).bar[0], (5, 2));
        // With the note open, its mark is before the headline's text at the top.
        keys(&mut app, "f9");
        let (buffer, _) = cells(&mut app, 50, 6);
        assert!(draw(&mut app, 50, 6).rows[0].starts_with("═ ≡ B mid ═ ● ═"));
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == Color::Cyan),
            [(2, 0)]
        );
    }

    #[test]
    fn a_mark_the_window_has_moved_past_colors_nothing() {
        let (mut app, _scratch) = app("moved");
        app.look = Look::new(Some(DARK));
        // A note on B mid, closed; then A top made longer than the window is
        // wide, with the cursor at its end.
        keys(&mut app, "down f9 x esc kp- kp- up end");
        for _ in 0..60 {
            keys(&mut app, "≡");
        }
        let (buffer, _) = cells(&mut app, 40, 6);
        let Drawn { rows, .. } = draw(&mut app, 40, 6);
        assert!(rows[1].chars().all(|c| c == '≡'), "{}", rows[1]);
        assert_eq!(rows[2], "");
        assert!(where_cells(&buffer, |cell| cell.fg == Color::Cyan).is_empty());
    }

    #[test]
    fn the_screen_is_skplus_s_without_its_frame_and_legend() {
        let (mut app, _scratch) = app("screen");
        keys(&mut app, "down kp-");
        let Drawn { rows, cursor, bar } = draw(&mut app, 40, 9);
        assert_eq!(
            rows,
            [
                "═ T.OTL ════════════════════════════════",
                "   A top",
                "     B mid",
                "     ▶ C deep",
                "     B2 mid leaf",
                "   E closed leaf",
                "   F open leaf",
                "",
                "",
            ]
        );
        assert_eq!(cursor, (5, 2));
        // The bar runs from where the text starts to the edge of the screen.
        assert_eq!(bar, (5..40).map(|x| (x, 2)).collect::<Vec<_>>());
    }

    #[test]
    fn the_window_is_as_tall_as_the_screen_allows() {
        let (mut app, _scratch) = app("small");
        keys(&mut app, "c-pgdn");
        let Drawn { rows, cursor, .. } = draw(&mut app, 30, 6);
        // Five rows of outline; the cursor keeps off the last of them, as in SKPlus.
        assert_eq!(
            rows[1..6],
            [
                "         D deepest",
                "     B2 mid leaf",
                "   E closed leaf",
                "   F open leaf",
                ""
            ]
        );
        assert_eq!(cursor, (14, 4));
    }

    #[test]
    fn a_key_that_is_not_a_command_is_named_on_the_status_line() {
        let (mut app, _scratch) = app("unknown");
        keys(&mut app, "f6");
        let Drawn { rows, .. } = draw(&mut app, 80, 6);
        assert!(
            rows[0].starts_with("═ T.OTL ═ F6 is not a command in this version ═"),
            "{}",
            rows[0]
        );
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        keys(&mut app, "down");
        let Drawn { rows, .. } = draw(&mut app, 80, 6);
        assert!(rows[0].starts_with("═ T.OTL ═══"), "{}", rows[0]);
        // The first key of a two-key command shows until the second comes.
        keys(&mut app, "c-k");
        let Drawn { rows, .. } = draw(&mut app, 80, 6);
        assert!(rows[0].starts_with("═ T.OTL ═ c-k ═"), "{}", rows[0]);
    }

    #[test]
    fn in_a_narrow_window_the_name_gives_way() {
        let (mut app, _scratch) = app("narrow");
        keys(&mut app, "f6");
        // Of a path, as much of its end as there is room for.
        app.name = "some/where/T.OTL".to_string();
        assert_eq!(
            draw(&mut app, 58, 4).rows[0],
            "═ some/where/T.OTL ═ F6 is not a command in this version ═"
        );
        assert_eq!(
            draw(&mut app, 50, 4).rows[0],
            "═ re/T.OTL ═ F6 is not a command in this version ═"
        );
        assert_eq!(
            draw(&mut app, 47, 4).rows[0],
            "═ T.OTL ═ F6 is not a command in this version ═"
        );
        // The file's own name shows whole or not at all.
        assert_eq!(
            draw(&mut app, 46, 4).rows[0],
            "═ F6 is not a command in this version ════════"
        );
        // Then the message is cut.
        assert_eq!(draw(&mut app, 21, 4).rows[0], "═ F6 is not a command");
        // Without a message there is room.
        keys(&mut app, "down");
        assert_eq!(draw(&mut app, 20, 4).rows[0], "═ some/where/T.OTL ═");
    }

    /// A file in the user's home folder is named as a shell names it.
    #[test]
    fn a_path_in_the_home_folder_starts_with_a_tilde() {
        assert_eq!(
            shown_name("/home/me/SKPLUS/A.OTL", "/home/me"),
            "~/SKPLUS/A.OTL"
        );
        assert_eq!(shown_name("/home/me/A.OTL", "/home/me/"), "~/A.OTL");
        // Not another user's folder, a path that only starts alike, a
        // relative path, or a home that is not known.
        for (name, home) in [
            ("/home/men/A.OTL", "/home/me"),
            ("/srv/home/me/A.OTL", "/home/me"),
            ("SKPLUS/A.OTL", "/home/me"),
            ("/home/me/A.OTL", ""),
            ("/A.OTL", "/"),
        ] {
            assert_eq!(shown_name(name, home), name, "{home}");
        }
        let (mut app, _scratch) = app("home");
        app.home = "/home/someone".to_string();
        app.name = "/home/someone/notes/of/the/year/T.OTL".to_string();
        assert_eq!(
            draw(&mut app, 40, 4).rows[0],
            "═ ~/notes/of/the/year/T.OTL ════════════"
        );
        // In a narrow window its end is kept, as of any path.
        assert_eq!(draw(&mut app, 24, 4).rows[0], "═ es/of/the/year/T.OTL ═");
    }

    #[test]
    fn headlines_are_made_moved_and_joined() {
        let (mut app, _scratch) = app("shape");
        // A new first child alongside B mid.
        keys(&mut app, "end a-enter n e w");
        let Drawn { rows, cursor, .. } = draw(&mut app, 60, 8);
        assert_eq!(rows[1..4], ["   A top", "     new", "     B mid"]);
        assert_eq!(cursor, (8, 2));
        assert!(rows[0].starts_with("═ T.OTL ═ ● ═══"), "{}", rows[0]);
        // enter in the middle of a text cuts the headline in two; bksp at the
        // start of the lower one joins them again.
        keys(&mut app, "left enter");
        let Drawn { rows, .. } = draw(&mut app, 40, 8);
        assert_eq!(rows[1..4], ["   A top", "     ne", "     w"]);
        keys(&mut app, "bksp");
        let Drawn { rows, cursor, .. } = draw(&mut app, 40, 8);
        assert_eq!(rows[1..4], ["   A top", "     new", "     B mid"]);
        assert_eq!(cursor, (7, 2));
        // After deleting the new child, move B mid below B2 mid
        // leaf with all that is under it; s-tab then takes B2 mid leaf a level
        // up, and B mid is under it.
        keys(&mut app, "c-y c-down up s-tab");
        let Drawn { rows, .. } = draw(&mut app, 40, 8);
        assert_eq!(rows[1..4], ["   A top", "   B2 mid leaf", "     B mid"]);
        assert_eq!(app.ed.line_and_level(), Some((2, 1)));
    }

    #[test]
    fn a_command_that_cannot_be_done_says_so_and_takes_the_next_key() {
        let (mut app, _scratch) = app("cannot");
        keys(&mut app, "tab");
        let Drawn { rows, cursor, .. } = draw(&mut app, 62, 6);
        assert_eq!(
            rows[0],
            "═ T.OTL ═ Cannot demote here   ═══════════════════════════════"
        );
        // The cursor is after the message, a space apart.
        assert_eq!(cursor, (29, 0));
        // As in SKPlus the key that takes the message away does nothing else.
        keys(&mut app, "down");
        let Drawn { rows, cursor, .. } = draw(&mut app, 62, 6);
        assert!(rows[0].starts_with("═ T.OTL ═══"), "{}", rows[0]);
        assert_eq!(cursor, (3, 1));
        assert!(!app.ed.changed());
    }

    #[test]
    fn deleting_a_closed_headline_asks_about_those_under_it() {
        let (mut app, _scratch) = app("delete");
        keys(&mut app, "down c-kp- c-y");
        let Drawn { rows, cursor, .. } = draw(&mut app, 80, 8);
        assert!(
            rows[0].starts_with("═ T.OTL ═ Delete hidden headlines (Y/N)?   ═"),
            "{}",
            rows[0]
        );
        assert_eq!(cursor, (41, 0));
        // Only an answer is taken; esc is a No, as at otled's own questions.
        keys(&mut app, "x esc");
        assert_eq!(app.ed.headlines().len(), 7);
        assert!(!app.leaving);
        assert!(!app.ed.changed());
        keys(&mut app, "c-y y");
        let Drawn { rows, .. } = draw(&mut app, 80, 8);
        assert_eq!(rows[1..3], ["   A top", "     B2 mid leaf"]);
        assert_eq!(app.ed.headlines().len(), 4);
    }

    #[test]
    fn deleting_a_noted_headline_asks_once_and_names_what_will_be_lost() {
        let (mut app, _scratch) = app("delete-note");
        keys(&mut app, "down f9 x esc c-y");
        assert!(draw(&mut app, 80, 8).rows[0].contains("Delete headline and attached note (Y/N)?"));
        for width in [20, 30, 40] {
            assert!(draw(&mut app, width, 8).rows[0].contains("Del line+note? Y/N"));
        }
        let before = app.ed.to_otl();
        app.paste("yes");
        keys(&mut app, "c-y enter n");
        assert_eq!(app.ed.to_otl(), before);
        assert!(app.ed.notice().is_none());
        keys(&mut app, "c-kp- c-y");
        assert!(draw(&mut app, 80, 8).rows[0]
            .contains("Delete headline, note and hidden headlines (Y/N)?"));
        for width in [20, 30, 40] {
            assert!(draw(&mut app, width, 8).rows[0].contains("Del branch+note? Y/N"));
        }
        keys(&mut app, "y");
        assert!(app.ed.notice().is_none());
        assert_eq!(app.ed.headlines().len(), 4);
        keys(&mut app, "a-bksp");
        assert_eq!(app.ed.headlines().len(), 7);
        assert_eq!(app.ed.headlines()[1].note.as_deref(), Some(&b"x"[..]));
    }

    #[test]
    fn typing_changes_the_headline_and_ctrl_4_then_saves() {
        let (mut app, scratch) = app("type");
        keys(&mut app, "N o t e space");
        let Drawn { rows, cursor, .. } = draw(&mut app, 60, 6);
        assert_eq!(rows[1], "   Note A top");
        assert_eq!(cursor, (8, 1));
        // The dot says the outline has changed since it was saved.
        assert!(rows[0].starts_with("═ T.OTL ═ ● ═"), "{}", rows[0]);
        // An empty internal clipboard leaves the edit where it was.
        keys(&mut app, "ins");
        let Drawn { rows, .. } = draw(&mut app, 80, 6);
        let said = "═ T.OTL ═ ● ═ The internal clipboard is empty ═";
        assert!(rows[0].starts_with(said), "{}", rows[0]);
        keys(&mut app, "c-k d");
        let Drawn { rows, .. } = draw(&mut app, 60, 6);
        assert!(rows[0].starts_with("═ T.OTL ═ Saved ═"), "{}", rows[0]);
        keys(&mut app, "! c-4");
        assert!(app.leaving);
        let saved = fs::read(&scratch.path).unwrap();
        assert_eq!(saved, app.ed.to_otl());
        assert_eq!(
            Editor::from_otl(&saved).unwrap().headlines()[0].text,
            b"Note !A top"
        );
    }

    #[test]
    fn a_note_takes_the_outline_s_place() {
        let (mut app, scratch) = app("note");
        keys(&mut app, "down f9 o n e enter t w o");
        let Drawn { rows, cursor, bar } = draw(&mut app, 50, 6);
        // The note's mark and its headline, and the cursor's line and column.
        assert_eq!(
            rows,
            [
                "═ ≡ B mid ═ ● ════════════════════════════════════",
                "one",
                "two",
                "",
                "",
                "",
            ]
        );
        assert_eq!(cursor, (3, 2));
        assert!(bar.is_empty());
        // In a narrow window the headline is cut, then left out. (Here what
        // otled says takes the room: F6 is no command.)
        keys(&mut app, "f6");
        for (width, top) in [
            (54, "═ ≡ B mid ═ ● ═ F6 is not a command in this version ══"),
            (53, "═ ≡ B mid ═ ● ═ F6 is not a command in this version ═"),
            (52, "═ ≡ B mi ═ ● ═ F6 is not a command in this version ═"),
            (50, "═ ≡ B ═ ● ═ F6 is not a command in this version ══"),
            (49, "═ ≡ B ═ ● ═ F6 is not a command in this version ═"),
            (48, "═ ● ═ F6 is not a command in this version ══════"),
        ] {
            assert_eq!(draw(&mut app, width, 6).rows[0], top, "{width} wide");
        }
        // esc closes the note's window: the outline is back, the headline has
        // the mark of a note, and nothing is saved yet.
        keys(&mut app, "esc");
        let Drawn { rows, cursor, .. } = draw(&mut app, 50, 6);
        assert!(rows[0].starts_with("═ T.OTL ═ ● ═"), "{}", rows[0]);
        assert_eq!(rows[2], "    ≡B mid");
        assert_eq!(cursor, (5, 2));
        assert!(!app.leaving);
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        keys(&mut app, "esc esc");
        assert!(!app.leaving && app.ed.changed());
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        assert!(draw(&mut app, 60, 6).rows[0].contains("Ctrl+4 saves changes and exits"));
        keys(&mut app, "c-4");
        assert!(app.leaving);
        let saved = Editor::from_otl(&fs::read(&scratch.path).unwrap()).unwrap();
        assert_eq!(
            saved.headlines()[1].note.as_deref(),
            Some(&b"one\r\ntwo"[..])
        );
    }

    #[test]
    fn what_a_note_does_not_take_is_said_on_the_status_line() {
        let (mut app, _scratch) = app("note-refused");
        keys(&mut app, "f9 f6");
        assert_eq!(app.message, "F6 is not a command in this version");
        app.key(Key::new(Base::Char('€'), false, false, false));
        assert_eq!(app.message, "An .OTL file cannot hold the character €");
        assert!(!app.ed.changed());
        // The first key of a two-key command shows while it waits for the second.
        keys(&mut app, "c-q");
        let Drawn { rows, .. } = draw(&mut app, 60, 6);
        assert!(rows[0].starts_with("═ ≡ A top ═ c-q ═"), "{}", rows[0]);
        keys(&mut app, "d");
        for _ in 0..300 {
            keys(&mut app, "x");
        }
        assert_eq!(app.message, "A line of a note holds 248 characters");
        assert_eq!(app.ed.headlines()[0].note.as_ref().unwrap().len(), 248);
    }

    /// `c-k w` writes a part of the outline to a new .OTL file, which SKPlus
    /// does not do: the status line asks for the file's name and says which
    /// part it is, the file goes beside the outline's, one that is there is
    /// not written over and the name is asked for again, and the outline and
    /// its own file stay as they were.
    #[test]
    fn c_k_w_writes_a_part_to_a_new_file() {
        let (mut app, scratch) = app("write-part");
        let read = |name: &str| fs::read(scratch.dir.join(name)).unwrap();
        let texts = |otl: &[u8]| -> Vec<String> {
            let lines = Editor::from_otl(otl).unwrap();
            let text = |h: &Headline| format!("{} {}", h.level, String::from_utf8_lossy(&h.text));
            lines.headlines().iter().map(text).collect()
        };
        let status = |app: &mut App| draw(app, 78, 6).rows[0].clone();

        // No block shows and no headline is hoisted: the whole outline.
        keys(&mut app, "c-k w");
        let row = status(&mut app);
        assert!(
            row.starts_with("═ T.OTL ═ Write the whole outline to: "),
            "{row}"
        );
        keys(&mut app, "c o p y");
        let row = status(&mut app);
        assert!(
            row.starts_with("═ T.OTL ═ Write the whole outline to: copy "),
            "{row}"
        );
        keys(&mut app, "enter");
        assert_eq!(app.message, "Wrote 7 headlines to copy.OTL");
        assert!(!app.refused && app.ed.prompt().is_none() && !app.ed.changed());
        let copy = read("copy.OTL");
        assert_eq!(copy, app.ed.to_otl());

        // A file that is there is not written over. The status line says so,
        // and the name is asked for again, there to change.
        keys(&mut app, "down c-k w c o p y enter");
        assert_eq!(app.message, "copy.OTL is there already: give another name");
        assert!(app.refused);
        let row = status(&mut app);
        assert!(
            row.starts_with("═ T.OTL ═ copy.OTL is there already: give another name "),
            "{row}"
        );
        assert_eq!(read("copy.OTL"), copy);
        keys(&mut app, "2");
        let row = status(&mut app);
        assert!(
            row.starts_with("═ T.OTL ═ Write the whole outline to: copy2 "),
            "{row}"
        );
        keys(&mut app, "enter");
        assert_eq!(app.message, "Wrote 7 headlines to copy2.OTL");
        assert_eq!(read("copy2.OTL"), app.ed.to_otl());

        // A hoisted headline: it and those under it. A folder that is not
        // there is not made: the name is asked for again.
        keys(&mut app, "a-[ c-k w");
        let row = status(&mut app);
        assert!(row.contains("═ Write the hoisted headlines to: "), "{row}");
        keys(&mut app, "s u b / m i d enter");
        assert!(
            app.message.starts_with("Not written: sub/mid.OTL: "),
            "{}",
            app.message
        );
        assert!(app.refused && app.ed.prompt().is_some());
        keys(&mut app, "esc c-k w m i d enter");
        assert_eq!(app.message, "Wrote 3 headlines to mid.OTL");
        assert_eq!(
            texts(&read("mid.OTL")),
            ["0 B mid", "1 C deep", "2 D deepest"]
        );
        // None of this has changed the outline.
        assert!(!app.ed.changed());
        keys(&mut app, "a-]");

        // A block that shows: the block, and one headline is "1 headline".
        keys(&mut app, "down c-k l c-k w");
        let row = status(&mut app);
        assert!(row.contains("═ Write the block to: "), "{row}");
        keys(&mut app, "b l k enter");
        assert_eq!(app.message, "Wrote 2 headlines to blk.OTL");
        assert_eq!(texts(&read("blk.OTL")), ["0 C deep", "1 D deepest"]);
        keys(&mut app, "c-k l down c-k l c-k w o n e enter");
        assert_eq!(app.message, "Wrote 1 headline to one.OTL");
        assert_eq!(texts(&read("one.OTL")), ["0 D deepest"]);

        // A file that is elsewhere is named with its folder, and `~/` is
        // the home folder, in the name given and in what is said.
        let home = scratch.dir.with_extension("home");
        let _ = fs::remove_dir_all(&home);
        fs::create_dir(&home).unwrap();
        app.home = home.to_string_lossy().to_string();
        keys(&mut app, "c-k w ~ / f a r enter");
        assert_eq!(app.message, "Wrote 1 headline to ~/far.OTL");
        let far = fs::read(home.join("far.OTL")).unwrap();
        let _ = fs::remove_dir_all(&home);
        assert_eq!(texts(&far), ["0 D deepest"]);

        // The outline's own file is as it was.
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
    }

    /// A paste has its characters that an .OTL file cannot hold made plain,
    /// as far as the tool that is asked knows their plain forms, and the
    /// status line says how many. One without a plain form becomes `?`.
    /// Without the tool, or without a usable form, the paste is refused for
    /// the character, as it was before.
    #[test]
    fn a_paste_makes_plain_what_the_file_cannot_hold() {
        let (mut app, _scratch) = app("paste-plain");
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = asked.clone();
        app.plainer = Box::new(move |chars| {
            seen.borrow_mut().push(chars.to_vec());
            let form = |c: &char| match c {
                '\u{20ac}' => "EUR",
                '\u{2022}' => "o",
                '\u{2010}' => "-",
                '\u{2026}' => "...",
                '\u{200b}' => "",
                '\u{2028}' => "\u{1b}",
                _ => "?",
            };
            Some(chars.iter().map(|c| form(c).to_string()).collect())
        });
        // The curly quotes and the long dash are the editor's own to make
        // plain, and what code page 437 has is kept: the tool is asked about
        // the others, each once.
        app.paste("\u{201c}x\u{201d} \u{2014} 5\u{20ac} \u{2022} \u{20ac} \u{e9} \u{1f600} ");
        assert_eq!(*asked.borrow(), [vec!['\u{2022}', '\u{20ac}', '\u{1f600}']]);
        let text: String = app.ed.headlines()[0]
            .text
            .iter()
            .map(|&b| screen_char(b))
            .collect();
        assert_eq!(text, "\"x\" - 5EUR o EUR \u{e9} ? A top");
        assert_eq!(app.message, "3 characters made plain, 1 became ?");
        assert!(!app.refused);

        // A quote, a dash, a space or an ellipsis that became the plain one
        // is not told of, nor a character without width, which goes. The
        // low quote, the marks of feet and inches, the space that does not
        // break and the soft hyphen are otled's own to make plain.
        asked.borrow_mut().clear();
        app.paste("one \u{201e}two\u{200b}\u{a0}soft\u{ad}hy 5\u{2032} 2\u{2033} \u{2010} \u{2026}\nthree");
        assert_eq!(app.message, "Pasted 2 lines into the note");
        assert_eq!(*asked.borrow(), [vec!['\u{200b}', '\u{2010}', '\u{2026}']]);
        let note = app.ed.headlines()[0].note.clone().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&note),
            "one \"two softhy 5' 2\" - ...\r\nthree"
        );
        // Behind what the paste says of itself.
        app.paste("a\u{1f600}b\nc");
        assert_eq!(
            app.message,
            "Pasted 2 lines into the note; 1 character became ?"
        );

        // Nothing to make plain: the tool is not asked, and nothing is said.
        asked.borrow_mut().clear();
        app.paste("plain \u{e9}");
        assert!(asked.borrow().is_empty());
        assert_eq!(app.message, "");

        // In an address a character is written as the address has it, and
        // the tool is not asked: any other character would lead elsewhere.
        app.paste("at https://ex.org/\u{160}koda?q=5\u{20ac} \u{2022}\nmore");
        keys(&mut app, "k");
        assert_eq!(*asked.borrow(), [vec!['\u{2022}']]);
        assert_eq!(
            app.message,
            "Pasted 2 lines into the note; 3 characters made plain"
        );
        let note = app.ed.headlines()[0].note.clone().unwrap();
        assert!(
            note.ends_with(b"at https://ex.org/%C5%A0koda?q=5%E2%82%AC o\r\nmore"),
            "{}",
            String::from_utf8_lossy(&note)
        );

        // A form that the file cannot hold either is no form: refused, as a
        // paste is when there is no tool to ask.
        let before = app.ed.headlines()[0].clone();
        app.paste("a\u{2028}b");
        assert_eq!(
            app.message,
            "Not pasted: an .OTL file cannot hold the character \u{2028}"
        );
        assert!(app.refused);
        app.plainer = Box::new(|_| None);
        app.paste("5\u{20ac}");
        assert_eq!(
            app.message,
            "Not pasted: an .OTL file cannot hold the character \u{20ac}"
        );
        assert!(app.refused && app.ed.headlines()[0] == before);
        // Standalone addresses are encoded before being appended to the note.
        app.paste("https://ex.org/\u{160}");
        assert_eq!(app.ed.urls().last().unwrap(), "https://ex.org/%C5%A0");
        assert!(app.asking.is_none());
    }

    /// The tool that is asked is `iconv`: here is what it answers for a
    /// quote, the euro sign and a space without width, and that it says `?`
    /// for what it has no plain form of. A machine without it has no test.
    #[test]
    fn iconv_knows_the_plain_forms() {
        let asked = ['\u{ff02}', '\u{20ac}', '\u{200b}', '\u{2713}'];
        let Some(forms) = iconv_plain(&asked) else {
            return;
        };
        assert_eq!(forms, ["\"", "EUR", "", "?"]);
        assert_eq!(iconv_plain(&[]), Some(vec![]));
    }

    /// A paste says what went where when the outline does not show it, and what
    /// cannot go in is refused whole, with the reason.
    #[test]
    fn a_paste_says_what_went_where() {
        let (mut app, _scratch) = app("paste");
        // One line goes into the text: it shows, and nothing is said.
        app.paste("X");
        assert_eq!(app.message, "");
        assert_eq!(app.ed.headlines()[0].text, b"XA top");
        // Several lines on a headline with text go into its note.
        app.paste("one\ntwo\nthree");
        assert_eq!(app.message, "Pasted 3 lines into the note");
        assert!(!app.refused);
        let Drawn { rows, .. } = draw(&mut app, 80, 6);
        assert!(
            rows[0].starts_with("═ T.OTL ═ ● ═ Pasted 3 lines into the note ═"),
            "{}",
            rows[0]
        );
        // The headline has the mark of a note now.
        assert_eq!(rows[1], "  ≡XA top");
        // The next key takes the message away, as any.
        keys(&mut app, "end");
        assert_eq!(app.message, "");
        keys(&mut app, "enter");
        // On a headline without text the first line is its text.
        app.paste("Title\nbody");
        assert_eq!(
            app.message,
            "Pasted: the headline, and 1 line into its note"
        );
        assert_eq!(app.ed.current().unwrap().text, b"Title");
        // A line too long for the headline.
        app.paste(&"word ".repeat(60));
        assert_eq!(
            app.message,
            "Too long for the headline: pasted 5 lines into its note"
        );
        assert!(!app.refused);
        // What cannot go in.
        let note = app.ed.current().unwrap().note.clone();
        for (text, said) in [
            ("a€", "Not pasted: an .OTL file cannot hold the character €"),
            (
                "a\u{1b}[0m",
                "Not pasted: an .OTL file cannot hold the character U+001B",
            ),
            (
                &"w".repeat(300)[..],
                "Not pasted: a word is longer than a note's line, 248 characters",
            ),
            (
                &"words and words\n".repeat(5000)[..],
                "Not pasted: a note holds 65535 bytes",
            ),
        ] {
            app.paste(text);
            assert_eq!(app.message, said);
            assert!(app.refused);
        }
        assert_eq!(app.ed.current().unwrap().text, b"Title");
        assert_eq!(app.ed.current().unwrap().note, note);
        // Beyond what SKPlus's Notepad holds, it says so with the rest.
        app.paste(&"words and words\n".repeat(500));
        assert_eq!(
            app.message,
            "Pasted 500 lines into the note (over 8192 bytes: SKPlus would cut it there)"
        );
        // While the list of keys is up, or a question is open, a paste does nothing.
        let before = app.ed.to_otl();
        keys(&mut app, "f1");
        app.paste("zzz");
        assert_eq!(app.help, Some(0));
        keys(&mut app, "x c-k q");
        assert_eq!(app.asking, Some(Asking::Abandon));
        app.paste("y");
        assert_eq!(app.asking, Some(Asking::Abandon));
        assert!(!app.leaving);
        assert_eq!(app.ed.to_otl(), before);
        // With a note's window open it goes in at the cursor, and shows.
        keys(&mut app, "n f9");
        app.paste("in the note\n");
        assert_eq!(app.message, "");
        assert!(draw(&mut app, 80, 6).rows[1].starts_with("in the note"));
    }

    /// The URLs a test's app was asked to open, in place of the desktop.
    fn opened(app: &mut App) -> std::rc::Rc<std::cell::RefCell<Vec<String>>> {
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let list = opened.clone();
        app.opener = Box::new(move |url| {
            list.borrow_mut().push(url.to_string());
            Ok(())
        });
        opened
    }

    #[test]
    fn find_reports_the_original_term_and_the_direction_used_for_each_repeat() {
        let (mut app, _scratch) = app("find-message");
        keys(&mut app, "f4");
        assert_eq!(app.message, "No search text");
        keys(&mut app, "f10 f10 m . D f3");
        assert!(draw(&mut app, 40, 8).rows[0].contains("═ +Found /m.D/ ═"));
        assert!(!app.refused);
        keys(&mut app, "f4");
        assert!(draw(&mut app, 40, 8).rows[0].contains("═ -Not found /m.D/ ═"));
        assert!(app.refused);
        // An invalid pattern and a canceled Arg leave the last valid term intact.
        keys(&mut app, "f10 f10 [ f3");
        assert!(app.message.starts_with("Invalid regex"));
        keys(&mut app, "esc f3");
        assert_eq!(app.message, "+Found /m.D/");
        assert!(!app.refused);
        keys(&mut app, "f4");
        assert_eq!(app.message, "-Found /m.D/");
        // An empty Arg takes the whole word. A selection keeps its spaces.
        keys(&mut app, "right f10 f3");
        assert_eq!(app.message, r#"+Found "mid""#);
        keys(&mut app, "home f10 right right right f4");
        assert_eq!(app.message, r#"-Not found "B2 ""#);
        keys(&mut app, "left");
        assert!(app.message.is_empty());
    }

    #[test]
    fn a_long_search_shows_the_result_and_start_of_the_term_in_a_narrow_window() {
        let (mut app, _scratch) = app("find-long");
        keys(&mut app, "f10");
        app.paste(&format!("café{}", "x".repeat(200)));
        keys(&mut app, "f4");
        assert!(draw(&mut app, 24, 6).rows[0].starts_with("═ -Not found \"café"));
        assert!(draw(&mut app, 250, 6).rows[0].contains(&app.message));
    }

    /// Arg and Search Replace take text on the status line.
    #[test]
    fn searching_asks_on_the_status_line() {
        // The column where a text starts in a row.
        fn col(row: &str, what: &str) -> u16 {
            let at = row
                .find(what)
                .unwrap_or_else(|| panic!("no {what:?} in {row:?}"));
            row[..at].chars().count() as u16
        }
        let chosen = |app: &mut App| -> Vec<u16> {
            let reversed = |cell: &Cell| cell.modifier.contains(Modifier::REVERSED);
            let all = where_cells(&cells(app, 60, 6).0, reversed);
            all.into_iter()
                .filter(|at| at.1 == 0)
                .map(|at| at.0)
                .collect()
        };
        let (mut app, _scratch) = app("search");
        keys(&mut app, "f10 m i x bksp");
        let Drawn { rows, cursor, .. } = draw(&mut app, 60, 6);
        assert!(rows[0].contains("═ Arg: mi   ═"), "{}", rows[0]);
        assert_eq!(cursor, (col(&rows[0], "mi") + 2, 0));
        assert!(rows[1].ends_with(" A top"), "{}", rows[1]);
        // A character that no file holds is refused, and the box is back with
        // the next key.
        app.key(Key::new(Base::Char('€'), false, false, false));
        let row = &draw(&mut app, 60, 6).rows[0];
        assert!(
            row.contains("═ An .OTL file cannot hold the character €   ═"),
            "{row}"
        );
        assert!(app.refused);
        keys(&mut app, "d");
        assert!(draw(&mut app, 60, 6).rows[0].contains("═ Arg: mid   ═"));
        // Found: the cursor is on it, here and at the next place.
        keys(&mut app, "f3");
        let Drawn { rows, cursor, .. } = draw(&mut app, 60, 8);
        assert!(rows[0].contains("═ +Found \"mid\" ═"));
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        assert_eq!(cursor, (7, 2));
        keys(&mut app, "f3");
        assert_eq!(draw(&mut app, 60, 8).cursor, (8, 5));
        // No match is shown as a refusal in the status line.
        keys(&mut app, "f3");
        let (buffer, cursor) = cells(&mut app, 60, 8);
        let row: String = (0..60).map(|x| buffer[(x, 0)].symbol()).collect();
        assert!(row.contains(r#"═ +Not found "mid" ═"#), "{row}");
        let said = col(&row, "+Not found");
        assert_eq!(Some(buffer[(said, 0)].fg), app.look.refusal.fg);
        assert_eq!(cursor, (8, 5));
        keys(&mut app, "f4");
        assert_eq!(draw(&mut app, 60, 8).cursor, (7, 2));
        keys(&mut app, "c-pgup f10 l");
        // A paste goes into the box, a URL too; `esc` closes it.
        app.paste("ea");
        assert!(draw(&mut app, 60, 6).rows[0].contains("═ Arg: lea   ═"));
        app.paste("http://a.example");
        assert!(app.asking.is_none());
        assert!(draw(&mut app, 60, 6).rows[0].contains("═ Arg: leahttp://a.example   ═"));
        keys(&mut app, "esc");
        assert!(!draw(&mut app, 60, 6).rows[0].contains("Arg:"));
        assert!(!app.leaving);
        // Of a text longer than the window its end shows.
        keys(&mut app, "f10");
        app.paste(&"0123456789".repeat(9));
        let Drawn { rows, cursor, .. } = draw(&mut app, 40, 6);
        assert_eq!(rows[0], "═ Arg: 012345678901234567890123456789");
        assert_eq!(cursor, (37, 0));
        // The dot takes four of its cells.
        app.ed.set_changed(true);
        let Drawn { rows, cursor, .. } = draw(&mut app, 40, 6);
        assert_eq!(rows[0], "═ ● ═ Arg: 45678901234567890123456789");
        assert_eq!(cursor, (37, 0));
        app.ed.set_changed(false);
        keys(&mut app, "esc");

        // Search Replace asks for two texts, then at each place.
        keys(&mut app, "c-q a m i d enter enter q c-pgup c-q a");
        let row = draw(&mut app, 60, 6).rows[0].clone();
        assert!(row.contains("═ Search for: mid   ═"), "{row}");
        assert_eq!(chosen(&mut app).len(), 3);
        keys(&mut app, "t o p enter");
        let Drawn { rows, cursor, .. } = draw(&mut app, 60, 6);
        assert!(rows[0].contains("═ Replace with:   ═"), "{}", rows[0]);
        assert_eq!(cursor, (col(&rows[0], "Replace") + 14, 0));
        keys(&mut app, "x enter");
        let Drawn { rows, cursor, .. } = draw(&mut app, 64, 6);
        assert_eq!(
            rows[0],
            "═ T.OTL ═ Replace (Y/N/A/Q)?   ═════════════════════════════════"
        );
        assert_eq!(cursor, (29, 0));
        // The text it asks about is set off from the bar it is on: where the
        // bar is reverse video, those cells are not, and are bold.
        let top = col(&rows[1], "top");
        let plain = |cell: &Cell| !cell.modifier.contains(Modifier::REVERSED);
        let bold = |cell: &Cell| cell.modifier.contains(Modifier::BOLD);
        let bar = where_cells(&cells(&mut app, 64, 6).0, |cell| !plain(cell));
        let on_row_1 = |x: u16| bar.contains(&(x, 1));
        assert!(on_row_1(top - 1) && !on_row_1(top) && !on_row_1(top + 2) && on_row_1(top + 3));
        let set_off = where_cells(&cells(&mut app, 64, 6).0, bold);
        assert_eq!(set_off, [(top, 1), (top + 1, 1), (top + 2, 1)]);
        // On the soft band it is the reverse video.
        app.look = Look::new(Some(DARK));
        let set_off = where_cells(&cells(&mut app, 64, 6).0, |cell| !plain(cell));
        assert_eq!(set_off, [(top, 1), (top + 1, 1), (top + 2, 1)]);
        app.look = Look::new(None);
        // There is no other place: the command ends, and the status line
        // says in how many places it replaced.
        keys(&mut app, "y");
        let Drawn { rows, cursor, .. } = draw(&mut app, 70, 6);
        let said = "═ T.OTL ═ ● ═ Replaced in 1 place ═";
        assert!(rows[0].starts_with(said), "{}", rows[0]);
        assert!(!app.refused);
        assert!(rows[1].ends_with(" A x"), "{}", rows[1]);
        assert_eq!(cursor, (6, 1));
        assert!(where_cells(&cells(&mut app, 64, 6).0, bold).is_empty());

        // A replaces at this place and at all after it, and the status line
        // says in how many; Q ends the command.
        keys(&mut app, "c-q a m i d enter n o o n enter");
        assert!(draw(&mut app, 64, 8).rows[0].contains("Replace (Y/N/A/Q)?"));
        keys(&mut app, "a");
        let rows = draw(&mut app, 64, 8).rows;
        assert!(rows[0].contains("═ Replaced in 2 places ═"), "{}", rows[0]);
        assert!(rows[2].ends_with("B noon"), "{}", rows[2]);
        assert!(rows[5].ends_with("B2 noon leaf"), "{}", rows[5]);
        assert!(!app.refused);
        keys(&mut app, "c-q a l e a f enter x enter q");
        let rows = draw(&mut app, 64, 8).rows;
        assert!(!rows[0].contains("Replace"), "{}", rows[0]);
        assert!(rows[5].ends_with("B2 noon leaf"), "{}", rows[5]);
    }

    /// Search Options are a list in the outline's place.
    #[test]
    fn search_options_are_a_list() {
        let (mut app, _scratch) = app("search-options");
        keys(&mut app, "c-q o");
        let Drawn { rows, cursor, bar } = draw(&mut app, 70, 12);
        assert_eq!(
            rows[0],
            "═ Search Options: up, down; enter changes, esc goes back ═════════════"
        );
        // Six rows: SKPlus's Ask Before Replace, Sound alike Words and Number
        // of Times are not among them, and Notes is otled's own.
        assert_eq!(
            rows[1..8],
            [
                "  Ignore Case           YES",
                "  Global Search         YES",
                "  Notes                 YES",
                "  Whole Words Only      NO",
                "  Open Headlines        NO",
                "  Marked Headlines      NO",
                ""
            ]
        );
        assert_eq!(cursor, (2, 1));
        assert_eq!(bar, (1..70).map(|x| (x, 1)).collect::<Vec<_>>());
        keys(&mut app, "enter down down down enter");
        let Drawn { rows, cursor, .. } = draw(&mut app, 70, 12);
        assert_eq!(rows[1], "  Ignore Case           NO");
        assert_eq!(rows[4], "  Whole Words Only      YES");
        assert_eq!(cursor, (2, 4));
        // In a window too low the list moves up as far as it must.
        keys(&mut app, "down down");
        let Drawn { rows, cursor, .. } = draw(&mut app, 70, 4);
        assert_eq!(
            rows[1..],
            [
                "  Whole Words Only      YES",
                "  Open Headlines        NO",
                "  Marked Headlines      NO",
            ]
        );
        assert_eq!(cursor, (2, 3));
        // `down` on the last row goes to the first.
        keys(&mut app, "down");
        assert_eq!(draw(&mut app, 70, 12).cursor, (2, 1));
        // A paste does nothing here, nor does a digit, and f1 is not a key of
        // the list; `esc` gives the outline back, not changed.
        app.paste("7");
        keys(&mut app, "5 f1 esc");
        let Drawn { rows, .. } = draw(&mut app, 70, 12);
        assert!(rows[1].ends_with(" A top"), "{}", rows[1]);
        assert!(!app.ed.changed() && !app.leaving);
        assert!(app.message.is_empty());
    }

    /// A search shows a place in a note in the note's window, and Search
    /// Replace asks there with the place set off.
    #[test]
    fn a_search_shows_a_place_in_a_note() {
        let reversed = |app: &mut App| -> Vec<(u16, u16)> {
            let is = |cell: &Cell| cell.modifier.contains(Modifier::REVERSED);
            where_cells(&cells(app, 64, 8).0, is)
        };
        let (mut app, _scratch) = app("search-note");
        keys(&mut app, "f9 a space m i d d l e enter n o n e enter");
        keys(&mut app, "t h e space m i d esc f10 m i d f3");
        // The note's window is open, the cursor on the place in it.
        let Drawn { rows, cursor, .. } = draw(&mut app, 64, 8);
        assert_eq!(
            rows[0],
            "═ ≡ A top ═ ● ═ +Found \"mid\" ═══════════════════════════════════"
        );
        assert_eq!(rows[1..4], ["a middle", "none", "the mid"]);
        assert_eq!(cursor, (2, 1));
        // `f3` inside the note goes on in it, and from it to the outline.
        keys(&mut app, "f3");
        let Drawn { cursor, .. } = draw(&mut app, 64, 8);
        assert_eq!(app.ed.note().unwrap().line_and_col(), (3, 5));
        assert_eq!(cursor, (4, 3));
        keys(&mut app, "f3");
        let Drawn { rows, cursor, .. } = draw(&mut app, 64, 8);
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        assert!(rows[2].ends_with(" B mid"), "{}", rows[2]);
        assert_eq!(cursor, (7, 2));
        // After `esc` the search goes on behind the place in the note.
        keys(&mut app, "c-pgup f3 esc f3");
        let Drawn { cursor, .. } = draw(&mut app, 64, 8);
        assert_eq!(app.ed.note().unwrap().line_and_col(), (3, 5));
        assert_eq!(cursor, (4, 3));
        assert!(reversed(&mut app).is_empty());

        // Search Replace asks with the note open, and the text it asks about
        // is reverse video there.
        keys(&mut app, "esc c-q a m i d enter x enter");
        let Drawn { rows, cursor, .. } = draw(&mut app, 64, 8);
        let asks = "═ Replace (Y/N/A/Q)?   ═";
        assert!(rows[0].contains(asks), "{}", rows[0]);
        assert_eq!(app.ed.note().unwrap().line_and_col(), (1, 3));
        assert_eq!(rows[1], "a middle");
        let before = rows[0].split(asks).next().unwrap();
        let question = before.chars().count() + 2;
        assert_eq!(cursor, (question as u16 + 19, 0));
        assert_eq!(reversed(&mut app), [(2, 1), (3, 1), (4, 1)]);
        // Y replaces, and it asks on at the next place, here in the same
        // note.
        keys(&mut app, "y");
        let rows = draw(&mut app, 64, 8).rows;
        assert_eq!(rows[1..4], ["a xdle", "none", "the mid"]);
        assert!(rows[0].contains("Replace (Y/N/A/Q)?"), "{}", rows[0]);
        assert_eq!(reversed(&mut app), [(4, 3), (5, 3), (6, 3)]);
        // Q ends it, and the status line says in how many places it replaced.
        keys(&mut app, "q");
        let Drawn { rows, cursor, .. } = draw(&mut app, 64, 8);
        assert!(rows[0].contains("═ Replaced in 1 place ═"), "{}", rows[0]);
        assert_eq!(cursor, (4, 3));
        assert!(reversed(&mut app).is_empty());
        // The note's undo takes it back.
        keys(&mut app, "a-bksp");
        assert_eq!(draw(&mut app, 64, 8).rows[1], "a middle");

        // A replacement that the note's line has no room for is not made.
        keys(&mut app, "esc c-pgdn f9");
        let url = format!("https://a.example/{}", "x".repeat(230));
        app.paste(&url);
        keys(&mut app, "esc c-q a x x x enter z z z z enter");
        assert!(draw(&mut app, 64, 8).rows[0].contains("Replace (Y/N/A/Q)?"));
        keys(&mut app, "y");
        let Drawn { rows, cursor, .. } = draw(&mut app, 100, 8);
        let said = "═ Not replaced: a line of a note holds 248 characters ═";
        assert!(rows[0].contains(said), "{}", rows[0]);
        assert!(app.refused);
        assert_eq!(rows[1], url[..100]);
        assert_eq!(cursor, (18, 1));
        let note = app.ed.current().and_then(|h| h.note.clone());
        assert_eq!(note, Some(url.into_bytes()));

        // With Notes NO the notes are left out.
        keys(
            &mut app,
            "esc c-q o down down enter esc c-pgup f10 m i d f3",
        );
        let Drawn { cursor, .. } = draw(&mut app, 64, 8);
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        assert_eq!(cursor, (7, 2));
    }

    /// A headline whose note holds a URL has the link's mark where the note's
    /// is, and in the open note the URL is underlined.
    #[test]
    fn a_url_shows_in_the_outline_and_in_the_note() {
        let (mut app, _scratch) = app("url-marks");
        keys(&mut app, "f9 x esc down f9");
        app.paste("see https://a.example/x.");
        app.look = Look::new(Some(DARK));
        let (buffer, _) = cells(&mut app, 40, 9);
        let Drawn { rows, .. } = draw(&mut app, 40, 9);
        assert_eq!(rows[0], "═ ↗ B mid ═ ● ══════════════════════════");
        assert_eq!(buffer[(2, 0)].fg, Color::Cyan);
        assert_eq!(rows[1], "see https://a.example/x.");
        let underlined = where_cells(&buffer, |cell| cell.modifier.contains(Modifier::UNDERLINED));
        assert_eq!(underlined, (4..23).map(|x| (x, 1)).collect::<Vec<_>>());
        keys(&mut app, "esc");
        let (buffer, _) = cells(&mut app, 40, 9);
        let Drawn { rows, .. } = draw(&mut app, 40, 9);
        assert_eq!(rows[1..3], ["  ≡A top", "    ↗B mid"]);
        // Both marks have the marks' color, and the bar on B mid starts
        // behind its mark.
        assert_eq!(
            where_cells(&buffer, |cell| cell.fg == Color::Cyan),
            [(2, 1), (4, 2)]
        );
        assert_eq!(
            where_cells(&buffer, |cell| cell.bg != Color::Reset),
            (5..40).map(|x| (x, 2)).collect::<Vec<_>>()
        );
        // The library's row has SKPlus's mark for both.
        assert_eq!(app.ed.window()[1].text, "    ≡B mid");
    }

    #[test]
    fn f2_uses_the_note_for_prose_but_arg_f2_names_a_target() {
        let (mut app, _scratch) = app("open-prose");
        let opened = opened(&mut app);
        app.ed.paste_url("https://example.org").unwrap();
        keys(&mut app, "home f2");
        assert_eq!(*opened.borrow(), ["https://example.org"]);
        keys(&mut app, "f10 f2");
        assert_eq!(app.message, "No such file: A");
        assert!(!app.ed.argument_active());
        keys(&mut app, "end space @ w e d f2");
        assert_eq!(app.ed.current().unwrap().text, b"A top @wed");
        assert_eq!(*opened.borrow(), ["https://example.org"; 2]);
        keys(&mut app, "space / space B left left left f2");
        assert_eq!(*opened.borrow(), ["https://example.org"; 3]);
    }

    #[test]
    fn f2_prefers_a_defined_wikiword_then_a_file_then_note_links_then_creation() {
        let (mut app, scratch) = app("open-priority");
        let opened = opened(&mut app);
        keys(&mut app, "end space W i k i W o r d left f2");
        assert_eq!(app.asking, Some(Asking::MakeHeadline));
        keys(&mut app, "n");
        app.ed.paste_url("https://note.example").unwrap();
        keys(&mut app, "f2");
        assert!(app.asking.is_none());
        assert_eq!(*opened.borrow(), ["https://note.example"]);
        let path = scratch.dir.join("WikiWord");
        fs::write(&path, "content").unwrap();
        keys(&mut app, "f2");
        assert_eq!(opened.borrow()[1], path.to_str().unwrap());
        keys(&mut app, "down home W i k i W o r d space up end left f2");
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        keys(&mut app, "a-left");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        assert_eq!(opened.borrow().len(), 2);
    }

    #[test]
    fn f2_opens_the_whole_reference_under_the_cursor_in_either_view() {
        let (mut app, scratch) = app("open-references");
        let opened = opened(&mut app);
        let file = scratch.dir.join("two words.txt");
        fs::write(&file, "content").unwrap();
        let link = "https://site.example/WikiWord";
        app.ed.paste_url("https://other.example").unwrap();
        keys(&mut app, "down home W i k i W o r d space up home");
        let text = format!("see \"{link}\", \"two words.txt\" ");
        for view in ["", "f9 enter up home"] {
            keys(&mut app, view);
            app.ed.paste(&text).unwrap();
            keys(&mut app, "left left left left left f2");
            assert_eq!(opened.borrow_mut().pop().as_deref(), file.to_str());
            keys(&mut app, "home");
            for _ in 0..text.find("WikiWord").unwrap() + 2 {
                keys(&mut app, "right");
            }
            keys(&mut app, "f2");
            assert_eq!(opened.borrow_mut().pop().as_deref(), Some(link));
            assert!(app.choices.is_none());
        }
    }

    #[test]
    fn alt_u_is_unassigned_in_both_views_even_with_an_argument() {
        let (mut app, _scratch) = app("no-alt-u");
        app.ed.paste_url("https://example.org").unwrap();
        for view in ["", "f9"] {
            keys(&mut app, view);
            keys(&mut app, "a-t a-u");
            assert_eq!(app.message, "a-u  unassigned");
            keys(&mut app, "a-u");
            assert!(app.message.contains("not a command"));
            keys(&mut app, "f10 x a-u");
            assert!(app.refused && app.ed.argument_active());
            keys(&mut app, "esc");
        }
    }

    /// F2 opens a single link in the note or lists several for selection.
    #[test]
    fn f2_opens_a_url() {
        let (mut app, _scratch) = app("url-open");
        let opened = opened(&mut app);
        // No note, and a note without a URL.
        keys(&mut app, "f2");
        assert_eq!(app.message, "No link or file here");
        assert!(app.refused);
        keys(&mut app, "f9 x f2");
        assert_eq!(app.message, "No link or file here");
        assert!(opened.borrow().is_empty());
        // One URL: it opens, from the note and from the outline.
        app.paste(" https://a.example/x ");
        keys(&mut app, "f2");
        assert_eq!(app.message, "Opened https://a.example/x");
        assert!(!app.refused);
        keys(&mut app, "esc f2");
        assert_eq!(
            *opened.borrow(),
            ["https://a.example/x", "https://a.example/x"]
        );
        assert!(draw(&mut app, 70, 6).rows[0].contains("═ Opened https://a.example/x ═"));

        // Several: with the cursor on one in the note, that one opens.
        keys(&mut app, "f9 end");
        app.paste(" and http://b.example/y\nhttps://c.example");
        keys(&mut app, "up end left f2");
        assert_eq!(opened.borrow().last().unwrap(), "http://b.example/y");
        // Otherwise they are listed in the outline's place, the first chosen.
        keys(&mut app, "esc f2");
        assert_eq!(opened.borrow().len(), 3);
        let Drawn { rows, cursor, bar } = draw(&mut app, 70, 6);
        assert_eq!(
            rows[0],
            "═ ● ═ URLs: up, down; enter opens, c-c copies, esc goes back ═════════"
        );
        assert_eq!(
            rows[1..5],
            [
                "  https://a.example/x",
                "  http://b.example/y",
                "  https://c.example",
                ""
            ]
        );
        assert_eq!(cursor, (2, 1));
        assert_eq!(bar, (1..70).map(|x| (x, 1)).collect::<Vec<_>>());
        // down and up choose, and stop at the ends; other keys do nothing.
        keys(&mut app, "down down down");
        assert_eq!(draw(&mut app, 70, 6).cursor, (2, 3));
        keys(&mut app, "up x f2 c-y");
        assert_eq!(draw(&mut app, 70, 6).cursor, (2, 2));
        assert!(app.choices.is_some());
        // c-c copies the chosen one, and the list stays.
        keys(&mut app, "c-c");
        assert_eq!(app.copied.take().as_deref(), Some("http://b.example/y"));
        assert_eq!(app.message, "Copied the URL");
        assert!(app.choices.is_some());
        // A paste does nothing here.
        app.paste("https://d.example");
        assert!(app.asking.is_none());
        // enter opens it and the outline is back.
        keys(&mut app, "enter");
        assert_eq!(opened.borrow().len(), 4);
        assert_eq!(opened.borrow().last().unwrap(), "http://b.example/y");
        assert_eq!(app.message, "Opened http://b.example/y");
        assert_eq!(draw(&mut app, 70, 6).rows[1], "  ↗A top");
        // esc leaves the list with nothing opened.
        keys(&mut app, "f2 down esc");
        assert!(app.choices.is_none());
        assert_eq!(opened.borrow().len(), 4);
        assert_eq!(app.message, "");

        // A list longer than the window moves with the chosen one.
        keys(&mut app, "f9 c-pgdn");
        app.paste("\nhttps://d.example\nhttps://e.example\nhttps://f.example");
        keys(&mut app, "esc f2 down down down down down");
        let Drawn { rows, cursor, .. } = draw(&mut app, 70, 5);
        assert_eq!(
            rows[1..5],
            [
                "  https://c.example",
                "  https://d.example",
                "  https://e.example",
                "  https://f.example"
            ]
        );
        assert_eq!(cursor, (2, 4));
        // Nothing but what otled takes for a URL is ever handed over.
        keys(&mut app, "esc");
        for not_one in [
            "ftp://a.example",
            "javascript:alert(1)",
            "notes.txt",
            "x; rm -rf /",
        ] {
            app.open(not_one);
            assert!(app.refused, "{not_one}");
            assert_eq!(app.message, "Not opened: not an address or a path");
        }
        assert_eq!(opened.borrow().len(), 4);
    }

    /// `c-d` types the time and date at the cursor in a headline or a note.
    #[test]
    fn c_d_types_the_time_and_date() {
        let (mut app, _scratch) = app("date");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        // `date` knows this machine's clock by another road.
        let date = Command::new("date")
            .env("LC_ALL", "C")
            .args(["--date=@1784517945", "+%Y%m%d_%H%M %a "])
            .output()
            .unwrap();
        let date = String::from_utf8(date.stdout).unwrap();
        let date = date.trim_end_matches('\n');
        assert_eq!(date.len(), "20260720_0325 Mon ".len());
        let text =
            |app: &App, n: usize| String::from_utf8(app.ed.headlines()[n].text.clone()).unwrap();
        keys(&mut app, "right c-d");
        assert_eq!(text(&app, 0), format!("A{date} top"));
        let row = &draw(&mut app, 60, 6).rows[1];
        assert!(row.ends_with(&format!("A{date} top")), "{row}");
        assert_eq!(app.message, "");
        // Another timestamp inserts without overwriting.
        keys(&mut app, "home ins c-d");
        assert_eq!(text(&app, 0), format!("{date}A{date} top"));
        // In a note, at the cursor; the note's undo takes it back.
        keys(&mut app, "f9 c-d");
        assert_eq!(app.ed.note().unwrap().window()[0], date.trim_end());
        keys(&mut app, "a-bksp");
        assert_eq!(app.ed.note().unwrap().window()[0], "");
        keys(&mut app, "esc c-pgup home right right");
        assert_eq!(draw(&mut app, 60, 6).cursor, (5, 1));
    }

    /// The day, as a tag has it, that this machine's clock shows so many
    /// seconds after the moment of the tests below: `date` knows it by
    /// another road.
    fn day_after(seconds: u64) -> String {
        let date = Command::new("date")
            .env("LC_ALL", "C")
            .arg(format!("--date=@{}", 1_784_517_945 + seconds))
            .arg("+%y%m%d")
            .output()
            .unwrap();
        String::from_utf8(date.stdout).unwrap().trim().to_string()
    }

    /// A word typed behind `@` becomes the date it stands for by this
    /// machine's clock, when the cursor leaves it, and `a-bksp` gives the
    /// word back until the cursor leaves it again.
    #[test]
    fn a_typed_word_becomes_its_date_by_this_machine_s_clock() {
        let (mut app, _scratch) = app("tag-date");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        let (today, tomorrow) = (day_after(0), day_after(86_400));
        assert!(today.len() == 6 && today < tomorrow, "{today} {tomorrow}");
        let text =
            |app: &App, n: usize| String::from_utf8(app.ed.headlines()[n].text.clone()).unwrap();
        keys(&mut app, "end space @ t o d a y");
        assert_eq!(text(&app, 0), "A top @today");
        keys(&mut app, "space");
        assert_eq!(text(&app, 0), format!("A top @{today}"));
        keys(&mut app, "@ t o m o r r o w down");
        assert_eq!(text(&app, 0), format!("A top @{today} @{tomorrow}"));
        assert_eq!(app.message, "");
        let row = &draw(&mut app, 60, 6).rows[1];
        assert!(
            row.ends_with(&format!("A top @{today} @{tomorrow}")),
            "{row}"
        );
        // The date is a change of its own: `a-bksp` takes it back, with
        // the cursor at the word, which is its date again when the cursor
        // leaves it.
        keys(&mut app, "up a-bksp");
        assert_eq!(text(&app, 0), format!("A top @{today} @tomorrow"));
        keys(&mut app, "down");
        assert_eq!(text(&app, 0), format!("A top @{today} @{tomorrow}"));
        // A paste finds the date made of the word that the cursor is at,
        // and leaves the cursor at the word that it ends with.
        keys(&mut app, "end space @ t o d a y");
        app.paste(" @tomorrow");
        assert_eq!(text(&app, 1), format!("B mid @{today} @tomorrow"));
        keys(&mut app, "up");
        assert_eq!(text(&app, 1), format!("B mid @{today} @{tomorrow}"));
    }

    /// A headline without room for the date keeps the word, and the status
    /// line says so until the next key.
    #[test]
    fn a_date_without_room_is_said_on_the_status_line() {
        let (mut app, _scratch) = app("tag-room");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        keys(&mut app, "end");
        app.paste(&"x".repeat(242));
        assert_eq!(app.ed.headlines()[0].text.len(), 247);
        // The mark that says done has no room either.
        keys(&mut app, "a-x");
        assert_eq!(app.message, "A headline holds 254 characters");
        assert!(app.refused);
        keys(&mut app, "space @ w e d");
        assert_eq!(app.message, "");
        keys(&mut app, "space");
        assert_eq!(
            app.message,
            "No room for the date: a headline holds 254 characters"
        );
        assert!(app.refused);
        assert!(app.ed.headlines()[0].text.ends_with(b"x @wed"));
        keys(&mut app, "f10 m i d f3");
        assert_eq!(app.message, r#"No room for the date. +Found "mid""#);
        assert!(app.refused);
        keys(&mut app, "left");
        assert_eq!(app.message, "");
    }

    /// `a-x` marks the cursor's headline done with today's date, and takes
    /// the mark away again.
    #[test]
    fn a_x_marks_a_headline_done_with_today_s_date() {
        let (mut app, _scratch) = app("tag-done");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        let today = day_after(0);
        keys(&mut app, "down a-x");
        assert_eq!(
            app.ed.headlines()[1].text,
            format!("B mid @!{today}").as_bytes()
        );
        assert!(app.message.is_empty() && app.ed.changed());
        let row = &draw(&mut app, 60, 6).rows[2];
        assert!(row.ends_with(&format!("B mid @!{today}")), "{row}");
        keys(&mut app, "a-x");
        assert_eq!(app.ed.headlines()[1].text, b"B mid");
        assert_eq!(app.message, "");
    }

    /// The day, as the status line names it, that this machine's clock shows
    /// so many seconds after the moment of these tests.
    fn day_named(seconds: u64) -> String {
        let date = Command::new("date")
            .env("LC_ALL", "C")
            .arg(format!("--date=@{}", 1_784_517_945 + seconds))
            .arg("+%a %b %-d")
            .output()
            .unwrap();
        String::from_utf8(date.stdout).unwrap().trim().to_string()
    }

    /// While the cursor is on a time tag, the status line says what the tag
    /// is worth at that moment, unless it has something else to say.
    #[test]
    fn the_status_line_says_what_the_tag_at_the_cursor_is_worth() {
        let (mut app, _scratch) = app("tag-said");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        let status = |app: &mut App| draw(app, 70, 6).rows[0].clone();
        keys(&mut app, "end space @ < t o m o r r o w space");
        // Behind the tag there is nothing to say.
        assert!(status(&mut app).starts_with("═ T.OTL ═ ● ═══"));
        keys(&mut app, "left left");
        let said = format!("deadline {}: 1d away", day_named(86_400));
        let whole = format!("═ T.OTL ═ ● ═ {said} ═══");
        assert!(status(&mut app).starts_with(&whole), "{}", status(&mut app));
        assert_eq!(app.message, "");
        // It is said as long as the cursor is on the tag, at its `@` too.
        keys(&mut app, "left left left left left left left");
        assert!(status(&mut app).contains(&said));
        keys(&mut app, "left");
        assert!(!status(&mut app).contains("deadline"));
        keys(&mut app, "right");
        assert!(status(&mut app).contains(&said));
        // What otled has to say comes first, until the next key.
        keys(&mut app, "a-r");
        let row = status(&mut app);
        assert!(
            row.contains("No filter has run yet") && !row.contains("deadline"),
            "{row}"
        );
        keys(&mut app, "right");
        assert!(status(&mut app).contains(&said));
        // A list in the outline's place has the line to itself.
        keys(&mut app, "a-f");
        assert!(!status(&mut app).contains("deadline"));
        keys(&mut app, "esc");
        assert!(status(&mut app).contains(&said));
        // In a window too narrow for both, the file's name gives way.
        let narrow = draw(&mut app, 38, 6).rows[0].clone();
        assert!(narrow.starts_with(&format!("═ ● ═ {said} ═")), "{narrow}");
        // The day's own tag, and one that is done.
        keys(&mut app, "down end space @ t o d a y space left left");
        let today = day_named(0);
        assert!(status(&mut app).contains(&format!("═ {today}: today ═")));
        keys(&mut app, "a-x end left");
        assert!(status(&mut app).contains(&format!("═ done {today}: today ═")));
    }

    /// A line of the log of the keys: what the terminal sent, the key that
    /// otled took it for, and what the cursor's headline holds after it.
    #[test]
    fn the_log_of_the_keys_has_a_line_for_each_thing_the_terminal_sent() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, ModifierKeyCode};
        let (mut app, _scratch) = app("keylog");
        app.now = || std::time::UNIX_EPOCH + Duration::from_millis(1_784_517_945_678);
        let line = |app: &App, event: Event, key: &str| {
            log_line(&event, Key::parse(key), &app.ed, &app.message, (app.now)())
        };
        let pressed = |code, mods| Event::Key(KeyEvent::new(code, mods));
        // A typed character, with the cursor at a word behind an `@`.
        keys(&mut app, "end space @ < 1 2");
        let two = line(&app, pressed(KeyCode::Char('2'), KeyModifiers::NONE), "2");
        assert!(
            two.contains("Char('2')") && two.contains(" Press "),
            "{two}"
        );
        assert!(
            two.ends_with(r#"  => 2  => "A top @<12|" at the word "@<12"  says """#),
            "{two}"
        );
        // The time of day is this machine's, to the millisecond.
        let time = two.split("  ").next().unwrap();
        assert!(time.len() == 12 && time.ends_with(".678"), "{two}");
        // A modifier alone is no key.
        let shift = pressed(
            KeyCode::Modifier(ModifierKeyCode::LeftShift),
            KeyModifiers::SHIFT,
        );
        let shift = line(&app, shift, "none");
        assert!(
            shift.contains("LeftShift") && shift.contains("  => -  => "),
            "{shift}"
        );
        // A space at the text's end is in no text yet; the cursor has left
        // the word, and what otled said is there.
        keys(&mut app, "space f6");
        let f6 = line(&app, pressed(KeyCode::F(6), KeyModifiers::NONE), "f6");
        assert!(
            f6.ends_with(
                r#"  => F6  => "A top @<12 |" at no word  says "F6 is not a command in this version""#
            ),
            "{f6}"
        );
        // Of a paste the log has the length, and in a note's window there
        // is no headline's text.
        keys(&mut app, "f9");
        let pasted = line(&app, Event::Paste("a secret".to_string()), "none");
        assert!(
            pasted.ends_with(r#"  Paste of 8 characters  => -  => no headline's text  says """#),
            "{pasted}"
        );
    }

    /// A deadline and a date that says "not before": the word typed behind
    /// the sign becomes its date by this machine's clock, the tag is cyan,
    /// and a sign with no date behind it is plain.
    #[test]
    fn a_deadline_is_typed_and_drawn_as_the_other_tags() {
        let (mut app, _scratch) = app("tag-deadline");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        let (today, tomorrow) = (day_after(0), day_after(86_400));
        let text =
            |app: &App, n: usize| String::from_utf8(app.ed.headlines()[n].text.clone()).unwrap();
        keys(
            &mut app,
            "end space @ < t o m o r r o w space @ > t o d a y",
        );
        assert_eq!(text(&app, 0), format!("A top @<{tomorrow} @>today"));
        keys(&mut app, "space @ < b h down");
        let whole = format!("A top @<{tomorrow} @>{today} @<bh");
        assert_eq!(text(&app, 0), whole);
        assert_eq!(app.message, "");
        // The cyan cells of the headline's text are the two tags', and the
        // sign with a word that is no date behind it has none.
        app.look = Look::new(Some(DARK));
        let (buffer, _) = cells(&mut app, 60, 12);
        let cyan = where_cells(&buffer, |cell| cell.fg == Color::Cyan);
        let in_text: Vec<u16> = cyan
            .iter()
            .filter(|&&(x, y)| y == 1 && x >= 5)
            .map(|&(x, _)| x)
            .collect();
        let row = &draw(&mut app, 60, 12).rows[1];
        let at = row.find('@').expect("the row has the tags") as u16;
        let tags: Vec<u16> = (at..at + 8).chain(at + 9..at + 17).collect();
        assert_eq!(in_text, tags, "{row}");
        // The deadline is still ahead, so Today finds the headline, and its
        // tags are green there.
        keys(&mut app, "a-f t");
        let status = draw(&mut app, 60, 12).rows[0].clone();
        assert!(status.contains("Today: 1 part"), "{status}");
        let (buffer, _) = cells(&mut app, 60, 12);
        let green = where_cells(&buffer, |cell| cell.fg == Color::Green);
        assert_eq!(green.len(), 16);
        // Overdue finds nothing: the deadline has not passed.
        keys(&mut app, "a-f o");
        assert_eq!(app.message, "Nothing is overdue");
    }

    /// A time tag that otled knows is cyan, as the marks are, and a word
    /// that is none is plain. On a bar that is reverse video it has no color,
    /// as a mark has none there.
    #[test]
    fn a_time_tag_is_cyan_and_a_word_that_is_none_is_plain() {
        let (mut app, _scratch) = app("tag-cyan");
        keys(
            &mut app,
            "down end space @ b h space @ b h x space @ 2 6 1 2 0 9 space @ ! up",
        );
        assert_eq!(app.ed.headlines()[1].text, b"B mid @bh @bhx @261209 @!");
        // The cyan cells of the headline's text: `@bh`, the date and `@!`.
        let tags = |app: &mut App| -> Vec<u16> {
            let (buffer, _) = cells(app, 60, 12);
            let cyan = where_cells(&buffer, |cell| cell.fg == Color::Cyan);
            let in_text = cyan.iter().filter(|&&(x, y)| y == 2 && x >= 5);
            in_text.map(|&(x, _)| x).collect()
        };
        let known: Vec<u16> = (11..14).chain(20..27).chain(28..30).collect();
        app.look = Look::new(Some(DARK));
        assert_eq!(tags(&mut app), known);
        // On the bar too, which is a band of color there.
        keys(&mut app, "down");
        assert_eq!(tags(&mut app), known);
        // A terminal that has not told its colors: its cyan off the bar,
        // and none on the bar.
        app.look = Look::new(None);
        assert!(tags(&mut app).is_empty());
        keys(&mut app, "up");
        assert_eq!(tags(&mut app), known);
        // A WikiWord inside a tag is the tag's: no amber, and no line.
        keys(&mut app, "end space @ B H");
        app.look = Look::new(Some(DARK));
        let amber = app.look.changed.fg.expect("the dot has a color");
        let (buffer, _) = cells(&mut app, 60, 12);
        let capital = where_cells(&buffer, |cell| cell.symbol() == "H");
        assert_eq!(capital.len(), 1);
        assert_eq!(buffer[capital[0]].fg, Color::Cyan);
        assert!(where_cells(&buffer, |cell| cell.underline_color == amber).is_empty());
    }

    /// `a-f` puts the list of filters in the outline's place: a letter runs
    /// its filter, enter the chosen one, and esc leaves.
    #[test]
    fn a_f_lists_the_filters_and_a_letter_or_enter_runs_one() {
        let (mut app, _scratch) = app("filters");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        keys(&mut app, "a-r");
        assert_eq!(app.message, "No filter has run yet");
        assert!(app.refused);
        keys(&mut app, "a-f");
        let Drawn { rows, cursor, .. } = draw(&mut app, 70, 8);
        assert!(
            rows[0].starts_with("═ Filters: up, down; enter or a letter runs one, esc goes back ═"),
            "{}",
            rows[0]
        );
        assert_eq!(
            rows[1..],
            [
                "  N  Now",
                "  T  Today",
                "  W  This week",
                "  O  Overdue",
                "  D  Done this week",
                "",
                ""
            ]
        );
        assert_eq!(cursor, (2, 1));
        // esc leaves, and nothing has run.
        keys(&mut app, "esc");
        assert!(app.filters.is_none() && app.ed.last_filter().is_none());
        assert!(draw(&mut app, 70, 8).rows[0].starts_with("═ T.OTL ═"));
        // A letter runs its filter. Nothing in this outline has a tag.
        keys(&mut app, "a-f t");
        assert_eq!(app.message, "Nothing for Today");
        assert!(!app.refused && app.filters.is_none() && app.ed.hoisted().is_none());
        // The list starts on the filter that ran last. A key that is none
        // of the list's does nothing; enter runs the chosen one.
        keys(&mut app, "a-f");
        assert_eq!(app.filters, Some(1));
        assert_eq!(draw(&mut app, 70, 8).cursor, (2, 2));
        keys(&mut app, "x down down down down down up f2");
        assert_eq!(app.filters, Some(3));
        assert_eq!(app.message, "");
        keys(&mut app, "enter");
        assert_eq!(app.message, "Nothing is overdue");
        assert!(app.filters.is_none());
        keys(&mut app, "a-f D");
        assert_eq!(app.message, "Nothing was done this week");
        keys(&mut app, "a-f n");
        assert_eq!(app.message, "Nothing for Now");
        keys(&mut app, "a-f w");
        assert_eq!(app.message, "Nothing for This week");
        assert!(!app.ed.changed());
    }

    /// A filter's view is named on the status line, with the number of its
    /// parts and what the cursor's part is under. In it a tag is green if it
    /// holds under the filter and red if it does not, and one that the
    /// filter does not ask about is plain.
    #[test]
    fn a_filter_s_view_names_the_filter_and_colors_the_tags() {
        let (mut app, _scratch) = app("filter-view");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        app.look = Look::new(Some(DARK));
        let today = day_after(0);
        // "B mid" is for today, and "F open leaf" was for a day long ago,
        // typed with its whole year, which is a tag too.
        keys(&mut app, "down end space @ t o d a y space");
        keys(&mut app, "c-pgdn end space @ 2 0 2 0 0 1 0 1 c-pgup");
        keys(&mut app, "a-f t");
        let Drawn { rows, .. } = draw(&mut app, 70, 8);
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ Today: 1 part, under A top ═ ● ═══"),
            "{}",
            rows[0]
        );
        assert_eq!(
            rows[1..5],
            [
                format!("   B mid @{today}"),
                "     C deep".to_string(),
                "       D deepest".to_string(),
                String::new()
            ]
        );
        // The cells of that color that are a tag's: a mark is cyan too.
        let colored = |app: &mut App, color: Color| {
            let (buffer, _) = cells(app, 70, 8);
            let of_tag = |c: char| c.is_ascii_alphanumeric() || c == '@' || c == '!';
            where_cells(&buffer, |cell| {
                cell.fg == color && cell.symbol().chars().all(of_tag)
            })
        };
        let cols = |from: u16, to: u16, y: u16| (from..to).map(|x| (x, y)).collect::<Vec<_>>();
        assert_eq!(colored(&mut app, Color::Green), cols(9, 16, 1));
        assert!(colored(&mut app, Color::Red).is_empty());
        assert!(colored(&mut app, Color::Cyan).is_empty());
        // Marked done, the headline stays until the filter runs again, and
        // its done tag is red at once.
        keys(&mut app, "a-x");
        assert_eq!(colored(&mut app, Color::Green), cols(9, 16, 1));
        assert_eq!(colored(&mut app, Color::Red), cols(17, 25, 1));
        keys(&mut app, "a-r");
        assert_eq!(app.message, "Nothing for Today");
        assert!(app.ed.hoisted().is_none());
        // Outside a view both are tags that otled knows.
        assert_eq!(
            colored(&mut app, Color::Cyan),
            [cols(11, 18, 2), cols(19, 27, 2), cols(15, 24, 7)].concat()
        );
        // Done this week asks the done tag alone: the date is plain.
        keys(&mut app, "a-f d");
        let rows = draw(&mut app, 70, 8).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ Done this week: 1 part, under A top ═ ● ═══"),
            "{}",
            rows[0]
        );
        assert_eq!(colored(&mut app, Color::Green), cols(17, 25, 1));
        assert!(colored(&mut app, Color::Red).is_empty());
        assert!(colored(&mut app, Color::Cyan).is_empty());
        // In a window without room for it, what the part is under gives way.
        let rows = draw(&mut app, 46, 8).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ Done this week: 1 part ═ ● ═══"),
            "{}",
            rows[0]
        );
        // Overdue takes that view's place. Its part is from the top level,
        // and so is under nothing.
        keys(&mut app, "a-f o");
        let rows = draw(&mut app, 70, 8).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ Overdue: 1 part ═ ● ═══"),
            "{}",
            rows[0]
        );
        assert_eq!(rows[1..3], ["   F open leaf @20200101", ""]);
        assert_eq!(colored(&mut app, Color::Green), cols(15, 24, 1));
        // One a-] leaves, to the whole outline.
        keys(&mut app, "a-]");
        assert!(app.ed.hoisted().is_none());
        assert!(draw(&mut app, 70, 8).rows[0].starts_with("═ T.OTL ═ ● ═══"));
    }

    /// The block's view says what the cursor's part is under too.
    #[test]
    fn the_status_line_says_what_the_cursor_s_part_is_under() {
        let (mut app, _scratch) = app("hoist-under");
        // "C deep" with what is under it, and the outline's last headline.
        keys(&mut app, "down down c-k l c-pgdn c-k l c-k [");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ the block: 2 parts ═══"),
            "{}",
            rows[0]
        );
        keys(&mut app, "up");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ the block: 2 parts, under B mid ═══"),
            "{}",
            rows[0]
        );
        let rows = draw(&mut app, 40, 12).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ the block: 2 parts ═══"),
            "{}",
            rows[0]
        );
    }

    /// `a-h` lists what the saves took away, the newest save first, and
    /// `enter` brings the chosen row back.
    #[test]
    fn a_h_lists_what_the_saves_took_away_and_enter_brings_one_back() {
        let (mut app, scratch) = app("lost");
        // No save yet, so no version is kept.
        keys(&mut app, "a-h");
        assert_eq!(
            app.message,
            "No version of this file is kept yet: a save keeps one"
        );
        assert!(app.refused && app.lost.is_none());
        // A save that takes nothing away.
        keys(&mut app, "f9 k e e p enter l o s e esc c-k d a-h");
        assert_eq!(app.message, "The saves have taken nothing away");
        // Four saves that do: C deep (D deepest stays, a level up); E closed
        // leaf; a line of A top's note; B mid with D deepest under it.
        keys(&mut app, "down down c-y c-k d c-pgdn up c-y c-k d");
        keys(
            &mut app,
            "c-pgup f9 down c-y esc c-k d down kp- c-y y c-k d",
        );
        assert_eq!(scratch.kept().len(), 5);
        let outline = |app: &mut App| -> Vec<String> { draw(app, 100, 12).rows[1..].to_vec() };
        let left = ["  ≡A top", "     B2 mid leaf", "   F open leaf"];
        assert_eq!(outline(&mut app)[..3], left);
        keys(&mut app, "a-h");
        let whens: Vec<String> = {
            let rows = &app.lost.as_ref().unwrap().rows;
            rows.iter().map(|row| row.when[..13].to_string()).collect()
        };
        assert_eq!(whens.len(), 4);
        // The date and the time to the minute, as a kept version is named.
        let stamped = |when: &String| {
            let digit = |(at, c): (usize, char)| at == 8 && c == '_' || c.is_ascii_digit();
            when.chars().enumerate().all(digit)
        };
        assert!(whens.iter().all(stamped), "{whens:?}");
        let Drawn { rows, cursor, bar } = draw(&mut app, 100, 8);
        assert!(
            rows[0].starts_with(
                "═ Taken away by a save, 1 of 4: Arg, F3/F4 find, enter restores, esc closes ═"
            ),
            "{}",
            rows[0]
        );
        assert_eq!(
            rows[1..5],
            [
                format!(
                    "  {}   B mid           and 1 below   under: A top",
                    whens[0]
                ),
                format!("  {}   A top           old note      top level", whens[1]),
                format!("  {}   E closed leaf                 top level", whens[2]),
                format!(
                    "  {}   C deep                        under: B mid",
                    whens[3]
                ),
            ]
        );
        assert_eq!(rows[5..], ["", "", ""]);
        // The chosen row is under the bar, with the cursor.
        assert_eq!(cursor, (2, 1));
        assert_eq!(bar.len(), 99);
        assert!(bar.iter().all(|at| at.1 == 1));
        // A narrow window cuts the rows at its edge; the text keeps 10 columns.
        let narrow = draw(&mut app, 40, 8).rows;
        assert_eq!(
            narrow[1],
            format!("  {}   B mid        and 1 bel", whens[0])
        );
        assert_eq!(narrow[3], format!("  {}   E closed l", whens[2]));
        // up and down choose; pgdn and pgup go a window's rows.
        keys(&mut app, "down");
        assert_eq!(draw(&mut app, 100, 8).cursor, (2, 2));
        keys(&mut app, "up up pgdn");
        assert_eq!(draw(&mut app, 100, 8).cursor, (2, 4));
        keys(&mut app, "pgup");
        assert_eq!(draw(&mut app, 100, 8).cursor, (2, 1));
        // In a window too short for all rows, the chosen one shows.
        keys(&mut app, "down down down");
        let short = draw(&mut app, 100, 3);
        assert_eq!(short.rows[1..], rows[3..5]);
        assert_eq!(short.cursor, (2, 2));
        keys(&mut app, "pgup pgup");
        // Arg accepts text to find in a row, including its headlines and notes.
        keys(&mut app, "f3");
        assert_eq!(app.message, "No search text");
        keys(&mut app, "f10 c l o");
        let asking = draw(&mut app, 100, 8);
        assert!(
            asking.rows[0].starts_with("═ Find: clo   ═"),
            "{}",
            asking.rows[0]
        );
        assert_eq!(asking.cursor, (11, 0));
        keys(&mut app, "bksp bksp L enter");
        assert_eq!(draw(&mut app, 100, 8).cursor, (2, 3));
        keys(&mut app, "f3");
        assert_eq!(app.message, r#"+Not found "cL""#);
        assert_eq!(draw(&mut app, 100, 8).cursor, (2, 3));
        keys(&mut app, "up kp-center d e e p f4");
        assert_eq!(app.lost.as_ref().unwrap().chosen, 0);
        keys(&mut app, "f3");
        assert_eq!(app.lost.as_ref().unwrap().chosen, 3);
        keys(&mut app, "f4");
        assert_eq!(app.lost.as_ref().unwrap().chosen, 0);
        // The first row has "deepest" in a headline below, the second "lose"
        // in its old note.
        keys(&mut app, "pgup f10 d e e p e s t enter");
        assert_eq!(app.lost.as_ref().unwrap().chosen, 0);
        keys(&mut app, "f10 l o s e f3");
        assert_eq!(app.lost.as_ref().unwrap().chosen, 1);
        keys(&mut app, "f4");
        assert_eq!(app.message, r#"-Not found "lose""#);
        keys(&mut app, "f10 esc c-q x");
        assert_eq!(app.lost.as_ref().unwrap().chosen, 1);
        // esc closes the list, and nothing has changed.
        keys(&mut app, "esc");
        assert!(app.lost.is_none() && !app.ed.changed());
        assert_eq!(outline(&mut app)[..3], left);
        // enter brings the chosen row back: B mid goes under A top again,
        // with D deepest under it, open as it was in the version that had it,
        // and the cursor is on it.
        keys(&mut app, "c-pgdn a-h enter");
        assert!(app.lost.is_none());
        assert_eq!(app.message, "Brought back under A top");
        assert!(app.ed.changed());
        let drawn = draw(&mut app, 100, 12);
        assert_eq!(
            drawn.rows[1..6],
            [
                "  ≡A top",
                "     B mid",
                "       D deepest",
                "     B2 mid leaf",
                "   F open leaf",
            ]
        );
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        // Its row is paler now: the outline has the text again.
        keys(&mut app, "a-h");
        assert_eq!(
            app.lost.as_ref().unwrap().again,
            [true, false, false, false]
        );
        keys(&mut app, "down");
        let (buffer, _) = cells(&mut app, 100, 8);
        assert_eq!(buffer[(20, 1)].modifier, app.look.pale.add_modifier);
        assert_eq!(buffer[(20, 2)].modifier, app.look.bar.add_modifier);
        assert_eq!(buffer[(20, 3)].modifier, Modifier::empty());
        // Under the bar it is paler too.
        keys(&mut app, "up");
        let (buffer, _) = cells(&mut app, 100, 8);
        let both = app.look.bar.patch(app.look.pale);
        assert_eq!(buffer[(20, 1)].modifier, both.add_modifier);
        // The note that lost a line: the headline as it was comes back after
        // the one that is there, with the old note.
        keys(&mut app, "down enter");
        assert_eq!(app.message, "Brought back after A top");
        let back = app.ed.current().unwrap();
        assert_eq!(back.text, b"A top");
        assert_eq!(back.note.as_deref(), Some(&b"keep\r\nlose"[..]));
        assert_eq!(
            app.ed.headlines()[0].note.as_deref(),
            Some(&b"keep\r\n"[..])
        );
        // C deep was under B mid, the first there: it is so again.
        keys(&mut app, "a-h pgdn enter");
        assert_eq!(app.message, "Brought back under B mid");
        assert_eq!(
            outline(&mut app)[1..4],
            ["     B mid", "       C deep", "       D deepest"]
        );
        // Nothing is saved until a save.
        assert_eq!(scratch.kept().len(), 5);
        keys(&mut app, "c-k d");
        assert_eq!(scratch.kept().len(), 6);
    }

    /// What was under a headline that the outline no longer has goes after the
    /// cursor's headline.
    #[test]
    fn a_headline_whose_place_is_gone_comes_back_after_the_cursor() {
        let (mut app, _scratch) = app("lost-place");
        keys(
            &mut app,
            "down down c-y c-k d up kp- c-y y c-k d c-pgdn a-h pgdn enter",
        );
        assert_eq!(
            app.message,
            "Brought back after the cursor's headline: its old place is gone"
        );
        let rows = draw(&mut app, 100, 8).rows;
        assert_eq!(
            rows[1..6],
            [
                "   A top",
                "     B2 mid leaf",
                "   E closed leaf",
                "   F open leaf",
                "   C deep"
            ]
        );
    }

    /// A version that a save kept is opened as any outline, and not saved over.
    #[test]
    fn a_kept_version_is_not_saved_over() {
        let (mut app, scratch) = app("kept");
        keys(&mut app, "x c-k d");
        let kept = fs::read_dir(scratch.dir.join(".kbackup")).unwrap();
        let kept = kept.map(|entry| entry.unwrap().path()).next().unwrap();
        let (file, bytes) = OutlineFile::open(kept.to_str().unwrap()).unwrap();
        assert_eq!(bytes.as_deref(), Some(OUTLINE));
        let mut old = App::new(bytes.as_deref(), file, "T.OTL.kept").unwrap();
        keys(&mut old, "y c-k d");
        assert_eq!(
            old.message,
            "A kept version is not saved over: c-k q leaves it as it is"
        );
        assert!(old.refused && old.ed.changed());
        keys(&mut old, "c-4");
        assert!(old.refused && !old.leaving);
        assert_eq!(fs::read(&kept).unwrap(), OUTLINE);
        keys(&mut old, "f9 c-4");
        assert!(old.message.contains("esc then c-k q"));
        keys(&mut old, "esc c-k q y");
        assert!(old.leaving);
        assert_eq!(fs::read(&kept).unwrap(), OUTLINE);
        // Unchanged, it is left as any outline is.
        let (file, bytes) = OutlineFile::open(kept.to_str().unwrap()).unwrap();
        let mut old = App::new(bytes.as_deref(), file, "T.OTL.kept").unwrap();
        keys(&mut old, "down c-4");
        assert!(old.leaving);
    }

    /// A file on this computer is a link too, by its `file://` address or by
    /// its path. Whether it is there is looked at when it is opened.
    #[test]
    fn f2_opens_a_file_or_says_that_there_is_none() {
        let (mut app, scratch) = app("file-open");
        let opened = opened(&mut app);
        let dir = scratch.dir.to_str().unwrap().to_string();
        app.home = dir.clone();
        fs::write(scratch.dir.join("my file.txt"), b"x").unwrap();
        keys(&mut app, "f9");
        app.paste(&format!(
            "~/T.OTL\nfile://{dir}/my%20file.txt\nsee {dir}/gone.txt.\n{dir}"
        ));
        // In the note they are underlined, and the headline has the link's mark.
        let underlined = |cell: &Cell| cell.modifier.contains(Modifier::UNDERLINED);
        let links = where_cells(&cells(&mut app, 100, 6).0, underlined);
        assert_eq!(links.iter().filter(|at| at.1 == 1).count(), "~/T.OTL".len());
        assert_eq!(
            links.iter().filter(|at| at.1 == 3).count(),
            dir.len() + "/gone.txt".len()
        );
        keys(&mut app, "esc");
        assert_eq!(draw(&mut app, 100, 6).rows[1], "  ↗A top");
        keys(&mut app, "f2");
        assert_eq!(
            draw(&mut app, 100, 6).rows[1..5],
            [
                "  ~/T.OTL".to_string(),
                format!("  file://{dir}/my%20file.txt"),
                format!("  {dir}/gone.txt"),
                format!("  {dir}"),
            ]
        );
        // A path goes to the desktop whole, with the home folder for its ~.
        keys(&mut app, "enter");
        assert_eq!(app.message, "Opened ~/T.OTL");
        assert_eq!(*opened.borrow(), [format!("{dir}/T.OTL")]);
        // An address goes as it is written.
        keys(&mut app, "f2 down enter");
        assert!(!app.refused);
        assert_eq!(
            opened.borrow().last().unwrap(),
            &format!("file://{dir}/my%20file.txt")
        );
        // A file that is not there: said, and nothing is opened.
        keys(&mut app, "f2 down down enter");
        assert_eq!(app.message, format!("No such file: {dir}/gone.txt"));
        assert!(app.refused);
        assert_eq!(opened.borrow().len(), 2);
        app.open("file:///no/such/file%20here");
        assert_eq!(app.message, "No such file: file:///no/such/file%20here");
        app.open("~/gone.txt");
        assert_eq!(app.message, "No such file: ~/gone.txt");
        assert_eq!(opened.borrow().len(), 2);
        // A folder opens as a file does.
        keys(&mut app, "f2 down down down enter");
        assert_eq!(opened.borrow().last().unwrap(), &dir);
        // A file on another computer cannot be looked for: it is handed over.
        app.open("file://server/share/x");
        assert_eq!(opened.borrow().last().unwrap(), "file://server/share/x");
    }

    #[test]
    fn link_only_pastes_go_straight_to_the_note() {
        let (mut app, _scratch) = app("url-paste");
        app.paste("https://a.example/x\n");
        assert!(app.asking.is_none() && app.query_review.is_none());
        assert_eq!(app.message, "Pasted the URL into the note");
        assert_eq!(app.ed.urls(), ["https://a.example/x"]);
        app.paste("http://b.example");
        assert_eq!(app.ed.urls(), ["https://a.example/x", "http://b.example"]);
        let long = format!("https://e.example/{}", "x".repeat(500));
        app.paste(&long);
        assert_eq!(
            app.message,
            "Pasted the URL into the note, cut into 3 lines"
        );
        assert_eq!(app.ed.urls()[2], long);
        assert_eq!(app.ed.current().unwrap().text, b"A top");
        // The next key edits the headline, with no destination question.
        keys(&mut app, "y");
        assert_eq!(app.ed.current().unwrap().text, b"yA top");
        app.paste("see http://f.example");
        assert_eq!(
            app.ed.current().unwrap().text,
            b"ysee http://f.exampleA top"
        );
        keys(&mut app, "down f9");
        app.paste("http://g.example");
        assert!(app.asking.is_none());
        assert_eq!(app.ed.urls(), ["http://g.example"]);
    }

    #[test]
    fn link_lists_append_as_one_edit_even_on_an_empty_headline() {
        let (mut app, _scratch) = app("url-list");
        app.ed = Editor::new();
        for session in [false, true] {
            let paste = |app: &mut App, text: &str| {
                if session {
                    app.ed.import_clipboard(text).unwrap();
                    keys(app, "ins");
                } else {
                    app.paste(text);
                }
            };
            paste(&mut app, "https://a.example https://b.example\n~/file");
            assert_eq!(
                app.ed.urls(),
                ["https://a.example", "https://b.example", "~/file"]
            );
            assert_eq!(app.ed.current().unwrap().text, b"");
            keys(&mut app, "a-bksp");
            assert!(app.ed.urls().is_empty());
            let links = "https://one.example/x?a=1#top\nhttps://two.example/?b=2";
            paste(&mut app, links);
            keys(&mut app, "s esc");
            assert!(app.ed.urls().is_empty());
            paste(&mut app, links);
            keys(&mut app, "s k");
            assert!(app.asking.is_none() && app.query_review.is_none());
            assert_eq!(
                app.ed.urls(),
                ["https://one.example/x#top", "https://two.example/?b=2"]
            );
            assert_eq!(app.ed.current().unwrap().text, b"");
            keys(&mut app, "a-bksp");
            assert!(app.ed.current().unwrap().note.is_none());
        }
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
        assert_eq!(app.ed.urls(), ["https://example.org/clip/1777#top"]);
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
        assert_eq!(app.ed.urls(), ["https://shop.example/item/123#details"]);
        assert!(app.message.contains("Removed 22 characters"));

        app.paste(shop);
        keys(&mut app, "enter");
        assert_eq!(app.ed.urls()[1], shop);
        app.paste("https://a.example/x?");
        keys(&mut app, "s");
        assert_eq!(app.ed.urls()[2], "https://a.example/x");
        assert_eq!(app.ed.current().unwrap().text, b"A top");
        assert!(
            app.message.contains("Removed 1 character")
                || app.message.contains("1 character removed")
        );

        let long = format!("https://b.example/{}?utm_source=x", "y".repeat(300));
        app.paste(&long);
        let shown = draw(&mut app, 58, 6);
        assert!(shown.rows[1].contains("b.example/"));
        assert!(shown.rows[1].contains("?utm_source=x"));
        keys(&mut app, "s");
        assert!(app.message.contains("cut into 2 lines"));
        assert_eq!(app.ed.urls()[3], long.split_once('?').unwrap().0);

        for whole in [
            "https://c.example/#top?tab=1",
            "file:///tmp/what?.txt",
            "~/notes/what?.txt",
        ] {
            app.paste(whole);
            assert!(app.query_review.is_none());
            assert!(app.asking.is_none());
            assert_eq!(app.ed.urls().last().unwrap(), whole);
        }
        assert_eq!(app.ed.urls().last().unwrap(), "~/notes/what?.txt");
    }

    #[test]
    fn pasted_queries_are_reviewed_in_order_and_the_paste_is_one_edit() {
        let (mut app, _scratch) = app("mixed-queries");
        keys(&mut app, "f9");
        let text = "See (https://a.example/x?a=1#top), https://b.example/x?b=2, and https://c.example/x?c=3.";
        let original = app.ed.to_otl();
        for (answers, expected) in [
            ("s n", "See (https://a.example/x#top), https://b.example/x?b=2, and https://c.example/x?c=3."),
            ("k a", "See (https://a.example/x?a=1#top), https://b.example/x, and https://c.example/x."),
            ("a", "See (https://a.example/x#top), https://b.example/x, and https://c.example/x."),
            ("n", text),
        ] {
            app.paste(text);
            let shown = draw(&mut app, 20, 3);
            assert!(shown.rows[0].contains("S strip  K keep"));
            assert!(shown.rows[1].contains("A all  N none"));
            assert!(shown.rows[2].contains("1/3"));
            assert_eq!(app.ed.to_otl(), original);
            keys(&mut app, answers);
            assert!(app.query_review.is_none());
            let note = app.ed.headlines()[0].note.clone().unwrap();
            let note = String::from_utf8(note).unwrap();
            assert_eq!(note.trim_end_matches("\r\n").replace("\r\n", " "), expected);
            keys(&mut app, "a-bksp");
            assert_eq!(app.ed.to_otl(), original);
        }
        app.paste(text);
        keys(&mut app, "s");
        assert!(draw(&mut app, 80, 6).rows[2].contains("2/3 b.example/x"));
        app.paste("another paste");
        keys(&mut app, "esc");
        assert!(app.query_review.is_none());
        assert_eq!(app.ed.to_otl(), original);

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
        assert_eq!(app.ed.urls(), [url.replace("?q=1", "")]);
        assert_eq!(app.ed.current().unwrap().text, b"A top");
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
        let mut bytes = app.ed.to_otl();
        let at = bytes.windows(3).position(|w| w == b"\x82 h").unwrap();
        bytes[at + 1] = b'\t';
        app.ed = Editor::from_otl(&bytes).unwrap();
        keys(&mut app, "f9 kp-center");
        for _ in 0..original.len() - 1 {
            keys(&mut app, "right");
        }
        keys(&mut app, "kp+ esc down f9 ins n");
        assert_eq!(
            app.ed.current().unwrap().note.as_deref(),
            Some(&original[..])
        );
        keys(&mut app, "a-bksp ins a");
        assert_eq!(
            app.ed.current().unwrap().note.as_deref(),
            Some(&b"\x82\thttps://a.example/\r\nhttps://b.example/"[..])
        );
    }

    #[test]
    fn insert_url_choices_respect_selections_fields_and_cancel() {
        let (mut app, _scratch) = app("insert-choice");
        app.ed.import_clipboard("https://a.example").unwrap();
        keys(&mut app, "kp-center right ins");
        assert!(app.asking.is_none());
        assert_eq!(app.ed.current().unwrap().text, b"A top");
        assert_eq!(app.ed.urls(), ["https://a.example"]);
        assert!(!app.ed.argument_active());
        keys(&mut app, "a-bksp home");
        assert!(app.ed.urls().is_empty());
        let text = "https://b.example/?x=1 and https://c.example/?y=1";
        app.ed.import_clipboard(text).unwrap();
        keys(&mut app, "f10 ins");
        assert_eq!(app.ed.argument_field().unwrap().text, text.as_bytes());
        assert!(app.query_review.is_none());
        keys(&mut app, "esc f10 right ins s esc");
        assert!(app.ed.argument_active());
        assert_eq!(app.ed.current().unwrap().text, b"A top");
        keys(&mut app, "ins a");
        assert_eq!(
            app.ed.current().unwrap().text,
            b"https://b.example/ and https://c.example/ top"
        );
        keys(&mut app, "a-bksp c-c");
        assert_eq!(app.copied.as_deref(), Some(text));
        assert_eq!(app.ed.current().unwrap().text, b"A top");
    }

    #[test]
    fn clipboard_exchange_works_in_both_views_without_editing() {
        let (mut app, _scratch) = app("exchange-views");
        app.clipboard = Box::new(|| Ok("one\r\ntwo".into()));
        keys(&mut app, "c-c");
        assert!(app.refused && app.copied.is_none());
        keys(&mut app, "c-v");
        assert_eq!(app.message, "Imported to the session clipboard");
        keys(&mut app, "f9 c-c");
        assert_eq!(app.copied.take().as_deref(), Some("one\ntwo"));
        assert!(!app.ed.changed());
        keys(&mut app, "ins");
        assert_eq!(
            app.ed.current().unwrap().note.as_deref(),
            Some(&b"one\r\ntwo"[..])
        );
        keys(&mut app, "a-bksp");
        assert!(!app.ed.changed());
        app.clipboard = Box::new(|| Ok("https://a.example/x?q=1".into()));
        keys(&mut app, "c-v esc c-c");
        assert_eq!(
            app.copied.take().as_deref(),
            Some("https://a.example/x?q=1")
        );
        assert!(app.asking.is_none() && app.query_review.is_none() && !app.ed.changed());
        // Direct terminal paste still asks about queries.
        app.paste("https://a.example/x?q=1");
        assert!(app.query_review.is_some());
    }

    #[test]
    fn cliptext_starts_an_editable_argument_without_importing() {
        let (mut app, _scratch) = app("cliptext");
        keys(&mut app, "kp-center right kp+");
        app.clipboard = Box::new(|| Ok("m.d\r\nignored".into()));
        keys(&mut app, "a-y");
        assert_eq!(app.ed.argument_count(), 1);
        assert_eq!(app.ed.argument_field().unwrap().cursor, 3);
        keys(&mut app, "left bksp i esc a-d");
        assert_eq!(app.ed.argument_field().unwrap().text, b"mid");
        keys(&mut app, "esc a-y f3");
        assert_eq!(app.message, r#"+Not found "m.d""#);
        keys(&mut app, "kp-center a-y");
        assert_eq!(app.ed.argument_count(), 2);
        keys(&mut app, "f3");
        assert_eq!(app.ed.current().unwrap().text, b"B mid");
        keys(&mut app, "f9 a-y");
        assert_eq!(app.ed.argument_field().unwrap().text, b"m.d");
        keys(&mut app, "esc c-c");
        assert_eq!(app.copied.take().as_deref(), Some("A"));
        assert!(!app.ed.changed());
    }

    #[test]
    fn cliptext_cannot_answer_a_confirmation() {
        let (mut app, _scratch) = app("confirm");
        keys(&mut app, "x c-k q a-y");
        assert_eq!(app.asking, Some(Asking::Abandon));
        assert!(!app.leaving && app.ed.changed());
        keys(&mut app, "n");
        assert!(app.asking.is_none());
    }

    #[test]
    fn cliptext_resumes_after_the_last_note_match_even_after_a_failed_read() {
        let (mut app, _scratch) = app("resume-cliptext");
        keys(&mut app, "f9 u n i q esc f10 u n i q f3");
        assert!(app.ed.note().is_some());
        app.clipboard = Box::new(|| Err("unavailable".into()));
        keys(&mut app, "esc esc a-y");
        assert!(app.refused);
        app.clipboard = Box::new(|| Ok("uniq".into()));
        keys(&mut app, "a-y f3");
        assert_eq!(app.message, r#"+Not found "uniq""#);
        assert!(app.ed.note().is_none());
    }

    #[test]
    fn one_trailing_line_ending_does_not_make_an_import_multiline() {
        let (mut app, _scratch) = app("import-line");
        app.clipboard = Box::new(|| Ok("abc\r\n".into()));
        keys(&mut app, "c-v ins");
        assert_eq!(app.ed.current().unwrap().text, b"abcA top");
        app.clipboard = Box::new(|| Ok("abc\n\ndef\n".into()));
        keys(&mut app, "c-v c-c");
        assert_eq!(app.copied.take().as_deref(), Some("abc\n\ndef"));
    }

    #[test]
    fn failed_clipboard_reads_keep_session_text_and_arg_state() {
        let (mut app, _scratch) = app("no-clipboard");
        app.clipboard = Box::new(|| Ok("keep".into()));
        keys(&mut app, "c-v");
        app.clipboard = Box::new(|| Err("wl-paste failed".into()));
        keys(&mut app, "c-v");
        assert!(app.refused && app.message.contains("wl-paste failed"));
        keys(&mut app, "a-y");
        assert!(!app.ed.argument_active() && app.refused);
        for empty in ["", "\u{200d}", "\r\n"] {
            app.clipboard = Box::new(move || Ok(empty.into()));
            keys(&mut app, "c-v");
            assert!(app.refused, "{empty:?}");
        }
        app.clipboard = Box::new(|| Ok("\nnext".into()));
        keys(&mut app, "f10 a-y");
        assert!(app.refused && app.ed.argument_count() == 1);
        assert!(app.ed.argument_field().is_none());
        keys(&mut app, "esc c-c");
        assert_eq!(app.copied.take().as_deref(), Some("keep"));
        app.clipboard = Box::new(|| panic!("unexpected desktop read"));
        keys(&mut app, "f1 c-v f1 a-y");
        assert!(app.help.is_none());
        keys(&mut app, "f10 x a-y c-v");
        assert_eq!(app.ed.argument_field().unwrap().text, b"x");
        assert!(!app.ed.changed());
    }

    /// F2 follows a defined WikiWord before opening the note's URLs.
    #[test]
    fn f2_follows_a_wiki_word() {
        let (mut app, _scratch) = app("wiki");
        let opened = opened(&mut app);
        keys(&mut app, "O T L space down end space O T L");
        assert_eq!(app.ed.headlines()[0].text, b"OTL A top");
        assert_eq!(app.ed.headlines()[1].text, b"B mid OTL");
        // The word is in the WikiWords' color where it is a link, and so
        // is the first word of the headline it leads to, since the cursor is
        // behind the link (that one is in reverse video, which has a test of
        // its own). Nothing else in the outline is, and nothing is
        // underlined.
        let color = app.look.wiki.fg.expect("a WikiWord has a color");
        let (buffer, _) = cells(&mut app, 60, 12);
        let underlined = |cell: &Cell| cell.modifier.contains(Modifier::UNDERLINED);
        let mut colored = where_cells(&buffer, |cell| cell.fg == color);
        colored.retain(|at| at.1 > 0);
        let (target, link) = ((3..6).map(|x| (x, 1)), (11..14).map(|x| (x, 2)));
        assert_eq!(colored, target.chain(link).collect::<Vec<_>>());
        assert_eq!(where_cells(&buffer, underlined), []);

        // It comes before a URL in the headline's note: the cursor goes to
        // the word's headline, and nothing is opened.
        app.ed.paste_url("https://a.example/x").unwrap();
        keys(&mut app, "f2");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        assert!(opened.borrow().is_empty() && app.message.is_empty());
        // Back, and with the cursor off the word, `f2` opens the URL.
        keys(&mut app, "c-q p home f2");
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        assert_eq!(opened.borrow()[..], ["https://a.example/x"]);

        // Several headlines begin with the word: they are listed in the
        // outline's place, and `enter` goes to the chosen one.
        keys(&mut app, "c-pgdn home O T L space c-pgup down end f2");
        assert!(app.choices.is_some());
        let rows = draw(&mut app, 70, 12).rows;
        assert!(
            rows[0].starts_with("═ ● ═ Headlines: up, down; enter goes there, esc goes back ═"),
            "{}",
            rows[0]
        );
        assert_eq!(rows[1..4], ["  OTL A top", "  OTL F open leaf", ""]);
        keys(&mut app, "down enter");
        assert!(app.choices.is_none());
        assert_eq!(app.ed.line_and_level(), Some((7, 1)));

        // No headline begins with the word, and the note has no URL: `f2`
        // asks, and Y makes the headline at the outline's end.
        keys(&mut app, "end space P D F f2");
        assert_eq!(app.asking, Some(Asking::MakeHeadline));
        let rows = draw(&mut app, 70, 12).rows;
        assert!(
            rows[0].contains("No headline begins with PDF. Make one? (Y/N)"),
            "{}",
            rows[0]
        );
        keys(&mut app, "y");
        assert_eq!(app.asking, None);
        assert_eq!(app.ed.headlines().len(), 8);
        assert_eq!(app.ed.headlines()[7].text, b"PDF");
        assert_eq!(app.ed.line_and_level(), Some((8, 1)));
        assert_eq!(app.message, "Made the headline PDF, at the outline's end");
        // N makes none.
        keys(&mut app, "space X Y f2 n");
        assert_eq!((app.asking, app.ed.headlines().len()), (None, 8));
        assert_eq!(opened.borrow().len(), 1);
    }

    /// A WikiWord that a headline begins with is drawn in amber, the changed
    /// dot's color. One that no headline begins with has an amber line under
    /// it, and is itself drawn as any text. A terminal that has not told its
    /// colors gives its yellow for both, and another color can be named.
    #[test]
    fn a_wiki_word_is_amber_and_one_without_a_headline_has_an_amber_line() {
        let (mut app, _scratch) = app("wiki-amber");
        keys(&mut app, "O T L space down end space O T L space P D F");
        assert_eq!(app.ed.headlines()[1].text, b"B mid OTL PDF");
        let underlined = |cell: &Cell| cell.modifier.contains(Modifier::UNDERLINED);
        app.look = Look::new(Some(DARK));
        let amber = app.look.changed.fg.expect("the dot has a color");
        let (buffer, _) = cells(&mut app, 60, 12);
        let (link, unmade, plain) = (&buffer[(11, 2)], &buffer[(15, 2)], &buffer[(5, 2)]);
        assert_eq!((link.fg, underlined(link)), (amber, false));
        assert!(underlined(unmade));
        assert_eq!((unmade.underline_color, unmade.fg), (amber, plain.fg));
        assert_ne!(plain.fg, amber);
        let lines = where_cells(&buffer, underlined);
        assert_eq!(lines, (15..18).map(|x| (x, 2)).collect::<Vec<_>>());

        app.look = Look::new(None);
        let (buffer, _) = cells(&mut app, 60, 12);
        assert_eq!(buffer[(11, 2)].fg, Color::Yellow);
        let unmade = &buffer[(15, 2)];
        assert_eq!(
            (underlined(unmade), unmade.underline_color),
            (true, Color::Yellow)
        );

        // Another color, as `OTLED_WIKI_COLOR` names it: for the WikiWords
        // alone, and the dot stays amber.
        app.look = Look::new(Some(DARK)).with_wiki_color(named_color("cyan").unwrap());
        let (buffer, _) = cells(&mut app, 60, 12);
        assert_eq!(
            (buffer[(11, 2)].fg, buffer[(15, 2)].underline_color),
            (Color::Cyan, Color::Cyan)
        );
        assert_eq!(app.look.changed.fg, Some(amber));
        assert_eq!(named_color("#e0a030"), Some(Color::Rgb(0xe0, 0xa0, 0x30)));
        assert_eq!(named_color(" bright blue "), Some(Color::LightBlue));
        assert_eq!(named_color("9"), Some(Color::Indexed(9)));
        assert_eq!(named_color("amberish"), None);
        assert_eq!(named_color(""), None);

        // In a note's window too.
        app.look = Look::new(Some(DARK));
        keys(&mut app, "f9 a space X Y space O T L");
        let (buffer, _) = cells(&mut app, 60, 12);
        let lines = where_cells(&buffer, underlined);
        assert_eq!(lines, (2..4).map(|x| (x, 1)).collect::<Vec<_>>());
        assert_eq!(buffer[(2, 1)].underline_color, amber);
        let link = &buffer[(5, 1)];
        assert_eq!((link.fg, underlined(link)), (amber, false));
    }

    /// While the cursor is in a WikiWord that a headline begins with, that
    /// headline's first word is in reverse video in the WikiWords' color: it
    /// is where `f2` would go.
    #[test]
    fn the_headline_that_a_wiki_word_leads_to_is_set_off() {
        let (mut app, _scratch) = app("wiki-target");
        keys(&mut app, "O T L space down end space O T L");
        assert_eq!(app.ed.headlines()[0].text, b"OTL A top");
        assert_eq!(app.ed.headlines()[1].text, b"B mid OTL");
        app.look = Look::new(Some(DARK));
        let amber = app.look.wiki.fg.expect("a WikiWord has a color");
        let set_off = |app: &mut App, color: Color| {
            let (buffer, _) = cells(app, 60, 12);
            let is = |cell: &Cell| cell.fg == color && cell.modifier.contains(Modifier::REVERSED);
            where_cells(&buffer, is)
        };
        // The cursor is right behind the word in the second headline: the
        // first headline's first word is set off, and nothing else.
        assert_eq!(set_off(&mut app, amber), [(3, 1), (4, 1), (5, 1)]);
        // Away from the word, nothing is.
        keys(&mut app, "home");
        assert_eq!(set_off(&mut app, amber), []);
        keys(&mut app, "end");

        // In the color that is named for the WikiWords, and in a terminal
        // that has not told its colors.
        app.look = Look::new(Some(DARK)).with_wiki_color(Color::Cyan);
        assert_eq!(set_off(&mut app, Color::Cyan), [(3, 1), (4, 1), (5, 1)]);
        // There the cursor's own row is reverse video throughout, the bar,
        // and its WikiWord with it.
        app.look = Look::new(None);
        let mut there = set_off(&mut app, Color::Yellow);
        there.retain(|at| at.1 == 1);
        assert_eq!(there, [(3, 1), (4, 1), (5, 1)]);

        // On the headline itself, after `f2`, nothing is set off: the
        // cursor is in the word that its own headline begins with.
        app.look = Look::new(Some(DARK));
        keys(&mut app, "f2");
        assert_eq!(app.ed.window().iter().position(|row| row.current), Some(0));
        assert_eq!(set_off(&mut app, amber), []);
    }

    /// `a-left` goes back to where `f2` left for a WikiWord's headline, with
    /// the cursor where it was, and `a-right` forward again. With no place to
    /// go to, each says so.
    #[test]
    fn a_left_and_a_right_go_back_and_forward() {
        let (mut app, _scratch) = app("wiki-back");
        keys(&mut app, "a-left");
        assert_eq!(
            (&app.message[..], app.refused),
            ("No place to go back to", true)
        );
        keys(&mut app, "a-right");
        assert_eq!(
            (&app.message[..], app.refused),
            ("No place to go forward to", true)
        );
        keys(&mut app, "O T L space down end space O T L f2");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        keys(&mut app, "a-left");
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        assert_eq!(draw(&mut app, 60, 12).cursor, (14, 2));
        assert!(app.message.is_empty());
        keys(&mut app, "a-right");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        // From a note's window, which opens again on the way back.
        keys(&mut app, "f9 a s k space O T L f2");
        assert!(app.ed.note().is_none());
        keys(&mut app, "a-left");
        let note = app.ed.note().expect("the note's window is open again");
        assert_eq!(note.line_and_col(), (1, 8));
    }

    /// A hoisted headline is all that the window shows, on the top level, and
    /// the status line names it after the file. A save writes the whole
    /// outline all the same.
    #[test]
    fn a_hoist_shows_the_headline_alone_and_names_it() {
        let (mut app, scratch) = app("hoist");
        keys(&mut app, "a-]");
        assert_eq!(app.message, "No headline is hoisted");
        assert!(app.refused);
        keys(&mut app, "down a-[");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(rows[0].starts_with("═ T.OTL ═ ▲ B mid ═══"), "{}", rows[0]);
        assert_eq!(
            rows[1..5],
            ["   B mid", "     C deep", "       D deepest", ""]
        );
        // Nothing is outside it now that it could be hoisted out of.
        keys(&mut app, "a-[");
        assert_eq!(app.message, "Nothing is outside this headline");
        assert!(app.refused && !app.ed.changed());
        // In a window too narrow for all of the line, the hoisted headline's
        // name gives way before the file's.
        let narrow = draw(&mut app, 50, 12).rows;
        assert!(
            narrow[0].starts_with("═ T.OTL ═ Nothing is outside this headline ═"),
            "{}",
            narrow[0]
        );

        // A save writes the whole outline.
        keys(&mut app, "x c-k d");
        let saved = Editor::from_otl(&fs::read(&scratch.path).unwrap()).unwrap();
        assert_eq!(saved.headlines().len(), 7);
        assert_eq!(saved.headlines()[1].text, b"xB mid");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ xB mid ═ Saved ═"),
            "{}",
            rows[0]
        );

        // Left, the outline is whole, and the window is where it was when
        // the headline was hoisted: the headline before it is on the first
        // row again.
        keys(&mut app, "a-]");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(rows[0].starts_with("═ T.OTL ═══"), "{}", rows[0]);
        assert_eq!(
            rows[1..5],
            [
                "   A top",
                "     xB mid",
                "       C deep",
                "         D deepest"
            ]
        );
    }

    /// `c-k [` hoists the marked block: its headlines show alone, each with
    /// those under it, and the status line says how many parts they are. A
    /// command that would cross from one part to another is refused with its
    /// reason, and a save writes the whole outline.
    #[test]
    fn the_hoisted_block_shows_its_parts_and_counts_them() {
        let (mut app, scratch) = app("hoist-block");
        keys(&mut app, "c-k [");
        assert_eq!(app.message, "No block shows");
        assert!(app.refused);
        // "C deep" with what is under it, and the outline's last headline.
        keys(&mut app, "down down c-k l c-pgdn c-k l c-k [");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ the block: 2 parts ═══"),
            "{}",
            rows[0]
        );
        assert_eq!(
            rows[1..5],
            ["   C deep", "     D deepest", "   F open leaf", ""]
        );
        // The last part does not go above the first, nor under it.
        keys(&mut app, "c-up");
        assert_eq!(app.message, "That would cross from one part to another");
        assert!(app.refused);
        keys(&mut app, "c-right");
        assert_eq!(
            app.message,
            "A part's first headline stays on the top level"
        );
        assert!(app.refused);
        assert_eq!(draw(&mut app, 60, 12).rows[1..5], rows[1..5]);

        // What is typed here is typed in the outline, which a save writes
        // whole.
        keys(&mut app, "x c-k d");
        let saved = Editor::from_otl(&fs::read(&scratch.path).unwrap()).unwrap();
        assert_eq!(saved.headlines().len(), 7);
        assert_eq!(saved.headlines()[6].text, b"F open leafx");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(
            rows[0].starts_with("═ T.OTL ═ ▲ the block: 2 parts ═ Saved ═"),
            "{}",
            rows[0]
        );

        // Left, the outline is whole.
        keys(&mut app, "a-]");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(rows[0].starts_with("═ T.OTL ═══"), "{}", rows[0]);
        assert_eq!(rows[1..4], ["   A top", "     B mid", "       C deep"]);
        assert_eq!(rows[7], "   F open leafx");
    }

    #[test]
    fn an_undo_says_when_it_has_nothing() {
        let (mut app, _scratch) = app("note-undo");
        keys(&mut app, "a-bksp");
        assert_eq!(app.message, "No change to take back");
        assert!(app.refused && !app.ed.changed());
        keys(&mut app, "as-bksp");
        assert_eq!(app.message, "Nothing to put back");
        assert!(app.refused && !app.ed.changed());
        // SKPlus's own key for it is no command.
        keys(&mut app, "c-q l");
        assert_eq!(app.message, "l is not a command in this version");
        keys(&mut app, "f9 a-bksp");
        assert_eq!(app.message, "No change to take back");
        assert!(app.refused && !app.ed.changed());
        keys(&mut app, "x y a-bksp");
        assert_eq!(app.message, "");
        assert!(!app.ed.changed());
        assert_eq!(app.ed.current().unwrap().note, None);
        keys(&mut app, "as-bksp");
        assert_eq!(app.message, "");
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"xy"[..]));
        keys(&mut app, "as-bksp");
        assert_eq!(app.message, "Nothing to put back");
        assert!(app.refused);
        // In the outline again, the visit to the note is one change. With it
        // taken back the outline is what the file holds: no dot.
        keys(&mut app, "esc a-bksp");
        assert_eq!(app.message, "");
        assert_eq!(app.ed.current().unwrap().note, None);
        assert!(!app.ed.changed());
        assert!(!draw(&mut app, 40, 6).rows[0].contains(CHANGED));
        keys(&mut app, "as-bksp");
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"xy"[..]));
        assert!(draw(&mut app, 40, 6).rows[0].contains(CHANGED));
    }

    #[test]
    fn a_note_beyond_what_skplus_holds_is_said_once() {
        let (mut app, _scratch) = app("note-beyond-skplus");
        keys(&mut app, "f9");
        let mut said = 0;
        // Lines of 60 characters, until the note has some 9000 bytes.
        for n in 0..9000 {
            keys(&mut app, if n % 61 == 60 { "enter" } else { "x" });
            if !app.message.is_empty() {
                assert_eq!(
                    app.message,
                    "Over 8192 bytes: SKPlus would cut the note there"
                );
                assert!(!app.refused, "the key was taken: it is no refusal");
                said += 1;
            }
        }
        assert_eq!(said, 1);
        assert!(app.ed.headlines()[0].note.as_ref().unwrap().len() > 9000);
    }

    #[test]
    fn a_character_that_cannot_go_in_is_refused_on_the_status_line() {
        let (mut app, _scratch) = app("refused");
        app.key(Key::new(Base::Char('€'), false, false, false));
        assert_eq!(app.message, "An .OTL file cannot hold the character €");
        assert!(!app.ed.changed());
        for _ in 0..300 {
            keys(&mut app, "x");
        }
        assert_eq!(app.message, "A headline holds 254 characters");
        assert_eq!(app.ed.headlines()[0].text.len(), 254);
    }

    #[test]
    fn a_long_headline_moves_the_window_sideways() {
        let (mut app, _scratch) = app("sideways");
        for _ in 0..40 {
            keys(&mut app, "x");
        }
        // 30 columns: the cursor keeps off the last one, and the rest moves left.
        let Drawn { rows, cursor, bar } = draw(&mut app, 30, 6);
        assert_eq!(cursor, (28, 1));
        assert_eq!(rows[1], "xxxxxxxxxxxxxxxxxxxxxxxxxxxxA");
        assert_eq!(rows[2], "");
        assert_eq!(bar, (0..30).map(|x| (x, 1)).collect::<Vec<_>>());
        // Back at the start of the text, the window is back at the left edge.
        keys(&mut app, "home");
        let Drawn { rows, cursor, .. } = draw(&mut app, 30, 6);
        assert_eq!(cursor, (3, 1));
        assert!(rows[1].starts_with("   xxxx"), "{}", rows[1]);
        assert_eq!(rows[2], "     B mid");
    }

    #[test]
    fn desktop_clipboard_and_editable_arg_use_the_selection_and_field_cursor() {
        let (mut app, _scratch) = app("exchange");
        keys(&mut app, "f10 right right c-c");
        assert_eq!(app.copied.take().as_deref(), Some("A "));
        keys(&mut app, "home f10 right right kp+ f10 x y left ins");
        let screen = draw(&mut app, 50, 8);
        assert!(screen.rows[0].contains("Arg: xA y"));
        assert_eq!(
            screen.cursor.0 as usize,
            screen.rows[0].chars().position(|c| c == 'y').unwrap()
        );
        app.clipboard = Box::new(|| Ok("from desktop".into()));
        keys(&mut app, "esc c-v end ins");
        assert_eq!(app.ed.current().unwrap().text, b"A topfrom desktop");
        keys(&mut app, "a-y esc a-d left");
        let screen = draw(&mut app, 20, 5);
        assert_eq!(
            screen.rows[0].chars().nth(screen.cursor.0 as usize),
            Some('p')
        );
        keys(&mut app, "home right");
        let screen = draw(&mut app, 20, 5);
        assert!(screen.rows[0].contains("Arg: fro"));
        assert_eq!(
            screen.cursor.0 as usize,
            screen.rows[0].chars().position(|c| c == 'f').unwrap() + 1
        );
    }

    #[test]
    fn an_overlong_wikiword_cannot_create_a_truncated_target() {
        let (mut app, _scratch) = app("long-word");
        keys(&mut app, "f10");
        let word = "A".repeat(300);
        app.paste(&word);
        keys(&mut app, "f2");
        assert!(app.asking.is_none());
        assert!(app.message.contains("254"));
        assert_eq!(app.ed.make_headline(&word), Outcome::Full);
        assert!(!app.ed.changed());
    }

    #[test]
    fn an_empty_cursor_target_keeps_arg_active_until_esc() {
        let (mut app, _scratch) = app("switch-no-name");
        keys(&mut app, "end f10 c-o");
        assert!(app.refused && app.ed.argument_active());
        keys(&mut app, "esc");
        assert!(!app.leaving && !app.ed.argument_active());
        keys(&mut app, "f9 f10 c-o esc");
        assert!(app.ed.note().is_some());
    }

    #[test]
    fn switching_dates_a_word_at_selection_time_but_cancel_leaves_it_alone() {
        let (mut app, scratch) = app("switch-date");
        fs::write(scratch.dir.join("other.OTL"), OUTLINE).unwrap();
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        keys(&mut app, "end space @ t o d a y c-o esc");
        assert_eq!(app.ed.current().unwrap().text, b"A top @today");
        keys(&mut app, "c-o");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945 + 86_400);
        keys(&mut app, "enter");
        let saved = Editor::from_otl(&fs::read(&scratch.path).unwrap()).unwrap();
        assert_eq!(
            saved.current().unwrap().text,
            format!("A top @{}", day_after(86_400)).as_bytes()
        );
    }

    fn write_outline_at(path: &Path, seconds: u64) {
        fs::write(path, OUTLINE).unwrap();
        fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn outline_picker_toggles_order_without_changing_the_selected_file() {
        let (mut app, scratch) = app("outline-order");
        for (name, time) in [("Z.OTL", 300), ("middle.OtL", 200), ("alpha.otl", 100)] {
            write_outline_at(&scratch.dir.join(name), time);
        }
        keys(&mut app, "c-o");
        let recent = draw(&mut app, 80, 5);
        assert!(recent.rows[0].contains("newest first  Tab A-Z"));
        assert_eq!(
            &recent.rows[1..4],
            ["  Z.OTL", "  middle.OtL", "  alpha.otl"]
        );
        assert_eq!(recent.cursor, (2, 1));
        keys(&mut app, "tab");
        let names = draw(&mut app, 80, 5);
        assert!(names.rows[0].contains("A-Z  Tab newest first"));
        assert_eq!(
            &names.rows[1..4],
            ["  alpha.otl", "  middle.OtL", "  Z.OTL"]
        );
        assert_eq!(names.cursor, (2, 3));
        keys(&mut app, "home tab");
        let recent_again = draw(&mut app, 80, 5);
        assert_eq!(recent_again.rows, recent.rows);
        assert_eq!(recent_again.cursor, (2, 3));
        keys(&mut app, "tab esc c-o");
        let reopened = draw(&mut app, 80, 5);
        assert_eq!(reopened.rows, recent.rows);
        assert_eq!(reopened.cursor, (2, 1));
        keys(&mut app, "tab enter");
        assert!(app.name.ends_with("Z.OTL"));
    }

    #[test]
    fn outline_picker_excludes_aliases_and_cancel_keeps_the_open_note() {
        let (mut app, scratch) = app("outline-picker");
        keys(&mut app, "c-o");
        assert!(app.refused && app.message.contains("No other"));
        fs::write(scratch.dir.join("x.txt"), OUTLINE).unwrap();
        fs::create_dir(scratch.dir.join("folder.OTL")).unwrap();
        std::os::unix::fs::symlink(&scratch.path, scratch.dir.join("alias.OTL")).unwrap();
        fs::hard_link(&scratch.path, scratch.dir.join("hard.otl")).unwrap();
        for name in ["Z.OTL", "alpha.otl", "middle.OtL"] {
            write_outline_at(&scratch.dir.join(name), 100);
        }
        keys(&mut app, "down a-[ f9 x c-o");
        let view = draw(&mut app, 70, 6);
        assert!(view.rows[0].contains("Outlines:"));
        assert_eq!(
            &view.rows[1..5],
            ["  alpha.otl", "  middle.OtL", "  Z.OTL", ""]
        );
        assert_eq!(view.cursor, (2, 1));
        app.paste("ignored");
        keys(&mut app, "end");
        let small = draw(&mut app, 40, 3);
        assert_eq!(small.rows[2], "  Z.OTL");
        keys(&mut app, "esc");
        assert!(app.choices.is_none() && !app.leaving && app.ed.note().is_some());
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"x"[..]));
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        let edited = app.ed.to_otl();
        keys(&mut app, "c-o end home down enter");
        assert!(app.name.ends_with("middle.OtL"));
        assert_eq!(fs::read(&scratch.path).unwrap(), edited);
        assert_eq!(scratch.kept(), [OUTLINE]);
        assert!(app.ed.hoisted().is_none() && app.ed.note().is_none());
        assert!(!app.ed.changed() && !app.leaving);
        keys(&mut app, "a-bksp");
        assert!(app.refused && !app.ed.changed());
    }

    #[test]
    fn switching_preserves_session_text_search_and_indent_and_transfers_the_lock() {
        let (mut app, scratch) = app("switch-session");
        let path = scratch.dir.join("new file.OTL");
        fs::write(&path, OUTLINE).unwrap();
        app.ed.set_indent(5);
        keys(&mut app, "kp-center right kp+ f10 m i d f3 f10");
        app.paste("\"new file.OTL\"");
        keys(&mut app, "c-o");
        assert_eq!(app.name, path.to_str().unwrap());
        assert_eq!(app.ed.current().unwrap().text, b"A top");
        assert!(scratch.kept().is_empty());
        assert!(OutlineFile::open(&scratch.path)
            .unwrap()
            .0
            .read_only_reason()
            .is_none());
        assert!(OutlineFile::open(&path)
            .unwrap()
            .0
            .read_only_reason()
            .is_some());
        keys(&mut app, "a-d");
        assert_eq!(app.ed.argument_field().unwrap().text, b"\"new file.OTL\"");
        keys(&mut app, "esc f3");
        assert_eq!(app.ed.current().unwrap().text, b"B mid");
        assert_eq!(app.ed.cursor_col(), 10);
        keys(&mut app, "end ins c-4");
        assert!(app.leaving);
        assert_eq!(
            Editor::from_otl(&fs::read(&path).unwrap())
                .unwrap()
                .headlines()[1]
                .text,
            b"B midA"
        );
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
    }

    #[test]
    fn outline_names_can_come_from_cursor_selection_home_or_relative_path() {
        let (mut app, scratch) = app("switch-paths");
        app.home = scratch.dir.to_string_lossy().into_owned();
        let subdir = scratch.dir.join("sub");
        fs::create_dir(&subdir).unwrap();
        let other = subdir.join("other.OTL");
        fs::write(&other, OUTLINE).unwrap();
        app.paste("see sub/other.OTL ");
        keys(&mut app, "home right right right right f10 c-o");
        assert_eq!(app.file.folder(), subdir);
        keys(&mut app, "f9");
        app.paste("../T");
        keys(&mut app, "home f10 right right right right c-o");
        assert_eq!(app.file.folder(), scratch.dir);
        assert_eq!(app.ed.current().unwrap().text, b"see sub/other.OTL A top");
        keys(&mut app, "f10");
        app.paste("~/sub/other");
        keys(&mut app, "c-o");
        assert_eq!(app.file.folder(), subdir);
        keys(&mut app, "f10");
        app.paste(scratch.path.to_str().unwrap());
        keys(&mut app, "c-o");
        assert_eq!(app.file.folder(), scratch.dir);
    }

    #[test]
    fn bad_destination_and_failed_save_keep_edits_and_the_original_lock() {
        let (mut app, scratch) = app("switch-failed");
        let target = scratch.dir.join("bad.OTL");
        fs::write(&target, b"invalid").unwrap();
        keys(&mut app, "x");
        let edited = app.ed.to_otl();
        for name in [
            "T.OTL",
            "missing.OTL",
            "bad.OTL",
            "file.txt",
            "https://a.example/x.OTL",
        ] {
            keys(&mut app, "f10");
            app.paste(name);
            keys(&mut app, "c-o");
            assert!(app.refused && app.ed.changed(), "{name}");
            assert_eq!(app.ed.to_otl(), edited);
            assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        }
        assert!(!scratch.dir.join("missing.OTL").exists());
        fs::write(&target, OUTLINE).unwrap();
        fs::write(scratch.dir.join(".kbackup"), b"not a directory").unwrap();
        keys(&mut app, "c-o enter");
        assert!(app.refused && app.message.contains("Not saved"));
        assert!(app.ed.changed() && app.name == "T.OTL");
        assert_eq!(app.ed.to_otl(), edited);
        assert!(OutlineFile::open(&scratch.path)
            .unwrap()
            .0
            .read_only_reason()
            .is_some());
        assert!(OutlineFile::open(&target)
            .unwrap()
            .0
            .read_only_reason()
            .is_none());
    }

    #[test]
    fn switching_rechecks_the_target_after_an_overwrite_question() {
        let (mut app, scratch) = app("switch-conflict");
        let other = scratch.dir.join("other.OTL");
        fs::write(&other, OUTLINE).unwrap();
        fs::write(&scratch.path, b"outside").unwrap();
        keys(&mut app, "x c-o enter");
        assert!(matches!(
            app.asking,
            Some(Asking::Overwrite(AfterSave::Switch(_)))
        ));
        keys(&mut app, "n");
        assert!(!app.leaving && app.ed.changed());
        keys(&mut app, "c-o enter");
        fs::remove_file(&other).unwrap();
        keys(&mut app, "y");
        assert!(app.refused && app.ed.changed());
        assert_eq!(fs::read(&scratch.path).unwrap(), b"outside");
        fs::write(&other, OUTLINE).unwrap();
        keys(&mut app, "c-o enter");
        let mut fresh = Editor::new();
        fresh.paste("new target").unwrap();
        fs::write(&other, fresh.to_otl()).unwrap();
        keys(&mut app, "y");
        assert_eq!(app.ed.current().unwrap().text, b"new target");
        assert_eq!(scratch.kept(), [b"outside".to_vec()]);
        assert_eq!(
            Editor::from_otl(&fs::read(&scratch.path).unwrap())
                .unwrap()
                .current()
                .unwrap()
                .text,
            b"xA top"
        );
    }

    #[test]
    fn switching_to_a_locked_outline_and_back_respects_both_access_modes() {
        let (mut app, scratch) = app("switch-lock");
        let other = scratch.dir.join("other.OTL");
        fs::write(&other, OUTLINE).unwrap();
        let (_writer, _) = OutlineFile::open(&other).unwrap();
        keys(&mut app, "x c-o enter");
        assert!(app.file.read_only_reason().is_some());
        assert!(draw(&mut app, 100, 6).rows[0].contains("Read-only"));
        keys(&mut app, "z");
        assert!(app.refused && !app.ed.changed());
        keys(&mut app, "c-o");
        for key in ["tab", "tab"] {
            keys(&mut app, key);
            let view = draw(&mut app, 80, 6);
            assert!(view.rows[0].contains("Read-only") && view.rows[0].contains("Esc cancel"));
        }
        keys(&mut app, "enter");
        assert!(app.file.read_only_reason().is_none());
        assert_eq!(app.ed.current().unwrap().text, b"xA top");
        keys(&mut app, "z");
        assert!(app.ed.changed());
        assert_eq!(fs::read(other).unwrap(), OUTLINE);
    }

    #[test]
    fn arg_opens_explicit_urls_paths_and_wiki_words() {
        let (mut app, scratch) = app("arg-link");
        let opened = opened(&mut app);
        app.ed.paste_url("https://note.example").unwrap();
        keys(&mut app, "kp-center");
        app.paste("https://other.example/?x=1");
        keys(&mut app, "f2");
        assert_eq!(*opened.borrow(), ["https://other.example/?x=1"]);
        assert!(!app.ed.argument_active());

        app.ed.paste("https://cursor.example/path, ").unwrap();
        keys(&mut app, "home f2 f10 f2");
        assert_eq!(opened.borrow()[1..], ["https://cursor.example/path"; 2]);
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        assert!(app.ed.changed());

        let extensionless = scratch.dir.join("README");
        fs::write(&extensionless, "Read me").unwrap();
        keys(&mut app, "f10 R E A D M E f2");
        assert_eq!(
            opened.borrow().last().unwrap(),
            extensionless.to_str().unwrap()
        );
        assert!(app.asking.is_none());

        keys(&mut app, "down f9");
        app.paste("https://wrapped.example/path, see below");
        keys(&mut app, "home f2 esc");
        assert_eq!(
            opened.borrow().last().unwrap(),
            "https://wrapped.example/path"
        );

        let path = scratch.dir.join("named file.OTL");
        fs::write(&path, OUTLINE).unwrap();
        keys(&mut app, "down f9");
        app.paste("see \"named file.OTL\" for details");
        keys(&mut app, "home right right right right f10 f2");
        assert_eq!(opened.borrow().last().unwrap(), path.to_str().unwrap());
        assert!(app.ed.note().is_some());
        assert_eq!(app.name, "T.OTL");

        keys(&mut app, "esc c-pgup W i k i W o r d space down home");
        app.ed.paste("WikiWord").unwrap();
        keys(&mut app, "f10 left left left left left left left left f2");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        assert_eq!(opened.borrow().len(), 6);
        keys(&mut app, "f10");
        app.paste("\"named file.OTL\"");
        keys(&mut app, "f2");
        assert_eq!(opened.borrow()[6], path.to_str().unwrap());
        let link = format!("https://example.org/{}?foo=123", "q".repeat(270));
        keys(&mut app, "f10");
        app.paste(&link);
        keys(&mut app, "f2");
        assert_eq!(opened.borrow()[7], link);
    }

    #[test]
    fn ctrl_s_only_swaps_or_reverses_and_an_empty_arg_never_saves() {
        let (mut app, scratch) = app("no-save-ctrl-s");
        keys(&mut app, "c-s kp-center c-s");
        assert_eq!(app.ed.current().unwrap().text, b" Atop");
        assert!(app.ed.argument_active() && app.refused);
        keys(&mut app, "esc f9 a b home c-s f10 c-s");
        assert!(app.ed.argument_active() && app.refused);
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"ba"[..]));
        assert!(app.ed.changed());
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        assert!(scratch.kept().is_empty());
        keys(&mut app, "esc a-bksp");
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"ab"[..]));
    }

    #[test]
    fn triple_arg_f2_saves_and_keeps_the_file_from_before() {
        let (mut app, scratch) = app("save");
        keys(&mut app, "c-kp- f10 f10 f10 f2");
        assert!(!app.leaving);
        assert_eq!(app.message, "Saved");
        let first = app.ed.to_otl();
        assert_eq!(fs::read(&scratch.path).unwrap(), first);
        assert_ne!(first, OUTLINE);
        assert_eq!(scratch.kept(), [OUTLINE.to_vec()]);
        // c-k d is the same command. Every save keeps the version it replaces,
        // also one that differs only in where the cursor is.
        keys(&mut app, "down c-k d");
        assert_eq!(fs::read(&scratch.path).unwrap(), app.ed.to_otl());
        assert_eq!(scratch.kept(), [OUTLINE.to_vec(), first.clone()]);
        // Triple Arg + F2 also saves. Identical bytes do not create a backup.
        keys(&mut app, "kp-center kp-center kp-center f2");
        assert_eq!(app.message, "Saved");
        assert_eq!(scratch.kept(), [OUTLINE.to_vec(), first]);
    }

    #[test]
    fn triple_arg_f2_saves_an_open_note_at_its_undo_position() {
        let (mut app, scratch) = app("save-open-note");
        keys(&mut app, "f9 x f10 f10 f10 f2");
        let saved = fs::read(&scratch.path).unwrap();
        assert_ne!(saved, OUTLINE);
        assert_eq!(saved, app.ed.to_otl());
        assert!(!app.ed.changed() && app.ed.note().is_some());

        keys(&mut app, "y a-bksp");
        assert_eq!(app.ed.headlines()[0].note.as_deref(), Some(&b"x"[..]));
        keys(&mut app, "esc a-bksp");
        assert!(app.ed.headlines()[0].note.is_none());
        assert!(app.ed.changed());
        keys(&mut app, "as-bksp");
        assert_eq!(app.ed.to_otl(), saved);
        assert!(!app.ed.changed());
    }

    #[test]
    fn retyping_a_saved_edit_and_more_cannot_lose_the_extra_text() {
        for (name, suffix) in [("redo", "a-bksp as-bksp"), ("undo", "right z a-bksp")] {
            let (mut app, scratch) = app(name);
            keys(&mut app, "home x c-k d a-bksp x y");
            keys(&mut app, suffix);
            let wanted = app.ed.to_otl();
            assert!(app.ed.current().unwrap().text.starts_with(b"xy"));
            keys(&mut app, "c-4");
            assert!(app.leaving);
            assert_eq!(fs::read(&scratch.path).unwrap(), wanted);
        }
    }

    #[test]
    fn undoing_a_note_edit_keeps_unsaved_marks() {
        let (mut app, scratch) = app("note-mark");
        keys(&mut app, "f7 f9 x a-bksp esc");
        assert!(app.ed.changed());
        keys(&mut app, "c-4");
        assert_ne!(fs::read(&scratch.path).unwrap(), OUTLINE);
    }

    #[test]
    fn undoing_a_headline_change_restores_the_latest_note_redo() {
        for hoist in [false, true] {
            let (mut app, _scratch) = app("note-redo");
            if hoist {
                keys(&mut app, "down a-[");
                assert!(app.ed.hoisted().is_some());
            }
            keys(
                &mut app,
                "f9 x f10 f10 f10 f2 y a-bksp esc z a-bksp f9 as-bksp",
            );
            assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"xy"[..]));
        }
    }

    #[test]
    fn note_history_and_dot_survive_an_open_note_save() {
        let (mut app, _scratch) = app("note-dot");
        keys(&mut app, "f9 x f10 f10 f10 f2 y a-bksp");
        assert!(!app.ed.changed());
        keys(&mut app, "as-bksp esc a-bksp f9 a-bksp");
        assert!(app.ed.current().unwrap().note.is_none());
        assert!(app.ed.changed());
        keys(&mut app, "as-bksp esc");
        assert!(!app.ed.changed());
        keys(&mut app, "f9 end a b f10 esc c d a-bksp");
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"xab"[..]));
    }

    #[test]
    fn esc_leaves_an_unfinished_date_alone_and_ctrl_4_saves_the_date() {
        let (mut app, scratch) = app("exit-date");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        keys(&mut app, "end space @ w e d esc esc");
        assert_eq!(app.ed.headlines()[0].text, b"A top @wed");
        assert!(!app.leaving && scratch.kept().is_empty());
        keys(&mut app, "c-4");
        assert!(app.leaving);
        let saved = Editor::from_otl(&fs::read(&scratch.path).unwrap()).unwrap();
        assert_eq!(saved.headlines()[0].text, b"A top @260722");
    }

    #[test]
    fn ctrl_4_saves_an_open_note_but_does_not_exit_during_arg_or_a_prompt() {
        let (mut app, scratch) = app("exit-note");
        keys(&mut app, "f9 x f10 c-4");
        assert!(app.ed.argument_active() && !app.leaving);
        keys(&mut app, "esc c-q a c-4");
        assert!(app.ed.prompt().is_some() && !app.leaving);
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        keys(&mut app, "esc y c-4");
        assert!(app.leaving);
        let saved = Editor::from_otl(&fs::read(&scratch.path).unwrap()).unwrap();
        assert_eq!(saved.headlines()[0].note.as_deref(), Some(&b"xy"[..]));
        assert_eq!(scratch.kept(), [OUTLINE.to_vec()]);
    }

    #[test]
    fn ctrl_4_leaves_and_saves_only_a_changed_outline() {
        // As in SKPlus, a headline closed or a cursor moved is not a change. Nor,
        // other than in SKPlus, is a command that had nothing to do: del at the
        // end of the text, an undo with nothing to take back.
        let (mut clean, scratch) = app("exit-clean");
        let before = fs::metadata(&scratch.path).unwrap().modified().unwrap();
        keys(&mut clean, "c-kp- down end del a-bksp esc");
        assert!(!clean.leaving);
        keys(&mut clean, "c-4");
        assert!(clean.leaving);
        assert_eq!(
            fs::metadata(&scratch.path).unwrap().modified().unwrap(),
            before
        );
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        assert!(scratch.kept().is_empty());

        let (mut changed, scratch) = app("exit-changed");
        keys(&mut changed, "c-kp- x c-4");
        assert!(changed.leaving);
        assert_eq!(fs::read(&scratch.path).unwrap(), changed.ed.to_otl());
        assert_eq!(scratch.kept(), [OUTLINE.to_vec()]);
    }

    #[test]
    fn abandoning_changes_asks_first() {
        let (mut app, scratch) = app("abandon");
        keys(&mut app, "x c-k q");
        assert!(!app.leaving);
        // In 39 columns the question takes the name's place.
        let Drawn { rows, cursor, .. } = draw(&mut app, 39, 6);
        assert_eq!(rows[0], "═ ● ═ Abandon changes? (Y/N)   ════════");
        assert_eq!(cursor, (29, 0));
        // Any other key leaves the question standing; n takes it back.
        keys(&mut app, "down");
        assert!(app.asking.is_some());
        keys(&mut app, "n");
        assert!(app.asking.is_none() && !app.leaving);
        keys(&mut app, "c-k q y");
        assert!(app.leaving);
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);

        // With nothing changed there is nothing to ask.
        let (mut clean, _scratch) = self::app("abandon-clean");
        keys(&mut clean, "c-k q");
        assert!(clean.leaving);
    }

    #[test]
    fn canceling_exit_keeps_the_current_note_typing_run() {
        let (mut app, scratch) = app("cancel-exit");
        fs::write(&scratch.path, b"external change").unwrap();
        keys(&mut app, "f9 a c-4");
        assert_eq!(app.asking, Some(Asking::Overwrite(AfterSave::Leave)));
        keys(&mut app, "esc b a-bksp");
        assert!(app.ed.note().is_some() && !app.ed.changed());
        assert!(app.ed.current().unwrap().note.is_none());
        assert_eq!(fs::read(&scratch.path).unwrap(), b"external change");
    }

    #[test]
    fn a_file_changed_by_someone_else_is_not_overwritten_unasked() {
        let (mut app, scratch) = app("overwrite");
        fs::write(&scratch.path, b"someone else wrote this meanwhile").unwrap();
        keys(&mut app, "c-kp- f10 f10 f10 f2");
        assert_eq!(app.asking, Some(Asking::Overwrite(AfterSave::Stay)));
        assert_eq!(
            fs::read(&scratch.path).unwrap(),
            b"someone else wrote this meanwhile"
        );
        keys(&mut app, "n");
        assert_eq!(
            fs::read(&scratch.path).unwrap(),
            b"someone else wrote this meanwhile"
        );
        // Ctrl+4 asks the same. Esc cancels the exit along with the save.
        app.ed.set_changed(true);
        keys(&mut app, "c-4");
        assert_eq!(app.asking, Some(Asking::Overwrite(AfterSave::Leave)));
        keys(&mut app, "esc esc");
        assert!(!app.leaving && app.asking.is_none() && app.ed.changed());
        keys(&mut app, "c-4 y");
        assert!(app.leaving);
        assert_eq!(fs::read(&scratch.path).unwrap(), app.ed.to_otl());
        // What the other one wrote is kept as the version this save replaced.
        assert_eq!(
            scratch.kept(),
            [b"someone else wrote this meanwhile".to_vec()]
        );
    }
}
