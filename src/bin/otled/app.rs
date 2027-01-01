//! The editor's screen and its loop: draw the window, take a key, do what it says.

use crate::file::{open_keylog, shown_filename, shown_path, OutlineFile, Save};
use crate::term::{self, Colors, Rgb, Session};
use crossterm::event::{self, Event};
use otl::command::{Command as EditorCommand, Form};
use otl::key::{Base, Key, KeyGroup};
use otl::lost::{self, Lost};
use otl::note::{MAX_NOTE_BYTES, SKPLUS_NOTE_BYTES};
use otl::outline::{
    cp437_byte, screen_char, Back, Editor, Headline, Hoisted, NotPasted, Notice, Outcome, Pasted,
    Portion, Prompt, Wiki, MARK_CLOSED, MARK_NOTE, MAX_HEADLINE_CHARS,
};
use otl::search::{self, Direction};
use otl::tag::{self, Clock, Filter};
use otl::url::{self, is_url};
use otl::versions::local;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal};
use std::cmp::Reverse;
use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::io::{self, Write};
use std::ops::Range;
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

mod autosave;
mod display;
mod paste;
mod startup;
mod url_rules;
use autosave::Autosave;
use paste::{PasteSource, QueryReview};
use startup::{PickerView, StartupPicker};

/// Resume the original command after a confirmed overwrite.
#[derive(Debug, PartialEq)]
enum AfterSave {
    Automatic,
    Stay,
    Leave,
    Switch(PathBuf),
}

#[derive(Clone, Copy, PartialEq)]
enum Overlay {
    Help,
    Choices(usize),
    Filters(usize),
    Options(usize),
    Lost(usize),
}

fn usable(width: u16, height: u16) -> bool {
    width >= 20 && height >= 3
}

/// A question on the status line.
enum Asking {
    Export {
        name: String,
        file: Box<OutlineFile>,
    },
    Truncate {
        text: String,
        plain: Plain,
        room: usize,
    },
    /// Tell reads a key or a two-key sequence. Other questions take Y or N.
    Tell { first: Option<Key>, prompt: String },
    /// `c-k q` with changes not saved.
    Abandon,
    /// The save succeeded but displaced a concurrent edit. Keep its
    /// location visible until the user dismisses it with Esc.
    Displaced(String),
    /// The file is no longer what otled read or wrote.
    Overwrite(AfterSave),
    /// `f2` on a WikiWord that no headline begins with:
    /// Y makes the headline, at the outline's end.
    MakeHeadline(String),
}

/// Keep the destination with each row, separate from its display text.
#[derive(Debug, Clone, PartialEq)]
enum Listed {
    Url(String),
    Headline(usize, String),
    Root {
        at: usize,
        text: String,
        follow: bool,
    },
    Outline(PathBuf, String, Option<SystemTime>),
}

impl Listed {
    fn text(&self) -> &str {
        match self {
            Listed::Url(text)
            | Listed::Headline(_, text)
            | Listed::Root { text, .. }
            | Listed::Outline(_, text, _) => text,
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

/// Outline choices from a directory's candidate enumeration, newest first
/// unless `by_name` is set. The picker shares this with Ctrl+O.
fn outline_choices(
    paths: Vec<(PathBuf, Option<SystemTime>)>,
    by_name: bool,
) -> (Vec<Listed>, bool) {
    let mut items: Vec<_> = paths
        .into_iter()
        .map(|(path, modified)| {
            let name = shown_filename(&path);
            Listed::Outline(path, name, modified)
        })
        .collect();
    Listed::sort_outlines(&mut items, by_name);
    (items, by_name)
}

/// Move through an outline picker: the keys shared by startup and Ctrl+O.
/// Returns true when the key changed the chosen row or the order.
fn outline_picker_move(
    key: &Key,
    items: &mut [Listed],
    chosen: &mut usize,
    by_name: &mut bool,
) -> bool {
    match key.base {
        Base::Up => {
            *chosen = chosen.saturating_sub(1);
            true
        }
        Base::Down => {
            *chosen = (*chosen + 1).min(items.len().saturating_sub(1));
            true
        }
        Base::Home => {
            *chosen = 0;
            true
        }
        Base::End => {
            *chosen = items.len().saturating_sub(1);
            true
        }
        Base::Tab if !(key.ctrl || key.alt || key.shift) => {
            let selected = items[*chosen].clone();
            *by_name = !*by_name;
            Listed::sort_outlines(items, *by_name);
            *chosen = items.iter().position(|item| item == &selected).unwrap();
            true
        }
        _ => false,
    }
}

/// What the status line says while an outline picker is open.
fn outline_picker_keys(by_name: bool) -> &'static str {
    if by_name {
        "Outlines: A-Z  Tab newest first  Up/Down  Enter open  Esc cancel"
    } else {
        "Outlines: newest first  Tab A-Z  Up/Down  Enter open  Esc cancel"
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
    warning: String,
    rows: Vec<Lost>,
    widths: LostWidths,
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
struct LostWidths {
    when_width: usize,
    with_width: usize,
    under_width: usize,
    text: usize,
}
impl LostWidths {
    const UNDER: &str = "under: ";
    const TOP: &str = "top level";

    fn text(text: &[u8], width: usize) -> String {
        text.iter().take(width).map(|&b| screen_char(b)).collect()
    }
    fn when(row: &Lost) -> String {
        // Of a kept version's name, the seconds are left out.
        let stamped = row.when.len() >= 15 && row.when.as_bytes()[8] == b'_';
        row.when
            .chars()
            .take(if stamped { 13 } else { 20 })
            .collect()
    }
    fn with(row: &Lost) -> String {
        let count = row.notes();
        let notes = match count {
            1 => "1 note".to_string(),
            notes => format!("{notes} notes"),
        };
        match (row.note_only, row.below(), count) {
            (true, ..) => "old note".to_string(),
            (false, 0, 0) => String::new(),
            (false, 0, _) => "note".to_string(),
            (false, below, 0) => format!("and {below} below"),
            (false, below, _) => format!("and {below} below, {notes}"),
        }
    }
    fn measure(rows: &[Lost]) -> Self {
        let widest = |of: &dyn Fn(&Lost) -> usize| rows.iter().map(of).max().unwrap_or(0);
        let len = |s: String| s.chars().count();
        let when_width = widest(&|row| len(Self::when(row)));
        let with_width = widest(&|row| len(Self::with(row)));
        let under_width = widest(&|row| {
            row.under
                .as_ref()
                .map_or(Self::TOP.len(), |parent| Self::UNDER.len() + parent.len())
        })
        .min(24);
        Self {
            when_width,
            with_width,
            under_width,
            text: widest(&|row| row.lines[0].text.len()),
        }
    }
    fn row(&self, row: &Lost, width: usize) -> String {
        let Self {
            when_width,
            with_width,
            under_width,
            ..
        } = *self;
        // Keep the title usable even in a 20-column window. The date
        // gives way before the first ten characters of the title.
        if width < 2 + when_width + 3 + 10 {
            return format!(
                "  {}",
                Self::text(&row.lines[0].text, width.saturating_sub(2))
            );
        }
        let rest = 2 + when_width + 3 + 3 + with_width + 3 + under_width;
        let text_width = self.text.min(width.saturating_sub(rest)).max(10);

        let said = Self::text(&row.lines[0].text, text_width);
        let under = match &row.under {
            Some(parent) => format!(
                "{}{}",
                Self::UNDER,
                Self::text(
                    parent,
                    width.saturating_sub(rest - under_width + text_width + Self::UNDER.len())
                )
            ),
            None => Self::TOP.to_string(),
        };
        let line = format!(
            "  {:when_width$}   {said:text_width$}   {:with_width$}   {}",
            Self::when(row),
            Self::with(row),
            under
        );
        line.trim_end().to_string()
    }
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
type Opener = Box<dyn FnMut(&OsStr) -> io::Result<()>>;

/// Hand a URL or a file's path to the desktop, which opens it: an address in
/// the browser, a file with the program it has for that kind of file, a folder
/// in its file manager. otled does not wait for that, and nothing of it
/// reaches the terminal.
#[cfg_attr(test, allow(dead_code))]
fn xdg_open(url: &OsStr) -> io::Result<()> {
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

/// What knows the plain forms of characters that an .otl file cannot hold,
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

/// The clipboard provider and iconv share one deadline for all pipe I/O
/// and process exit. A process can close its pipes long before it exits.
const HELPER_WAIT: Duration = Duration::from_secs(2);

fn helper(command: &mut Command, input: Option<&str>, wait: Duration) -> io::Result<Vec<u8>> {
    use rustix::fs::{fcntl_setfl, OFlags};
    use rustix::io::{read, write, Errno};
    use rustix::process::{kill_process_group, Pid, Signal};
    use std::os::fd::AsFd;
    use std::os::unix::process::CommandExt;

    let deadline = Instant::now() + wait;
    let mut child = command
        .process_group(0)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut output = Vec::new();
    let mut errors = Vec::new();
    // A process can leave descendants holding any of the pipes. Service
    // them together without leaving blocked threads behind on a timeout.
    let result: io::Result<_> = (|| {
        let mut input = input.unwrap_or_default().as_bytes();
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        for pipe in [
            Some(stdout.as_fd()),
            Some(stderr.as_fd()),
            stdin.as_ref().map(AsFd::as_fd),
        ]
        .into_iter()
        .flatten()
        {
            fcntl_setfl(pipe, OFlags::NONBLOCK)?;
        }
        let mut readers = [
            (Some(stdout.as_fd()), &mut output),
            (Some(stderr.as_fd()), &mut errors),
        ];
        let mut buffer = [0; 8192];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut progress = false;
            if input.is_empty() {
                stdin = None;
            } else if let Some(writer) = &stdin {
                match write(writer, input) {
                    Ok(n) => {
                        input = &input[n..];
                        progress = true;
                    }
                    Err(Errno::AGAIN | Errno::INTR) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            for (pipe, bytes) in &mut readers {
                let Some(reader) = *pipe else { continue };
                match read(reader, &mut buffer[..]) {
                    Ok(0) => *pipe = None,
                    Ok(n) => {
                        bytes.extend_from_slice(&buffer[..n]);
                        progress = true;
                    }
                    Err(Errno::AGAIN | Errno::INTR) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            // Reap only after EOF. Until then the child's process group
            // number cannot be recycled, even if its leader has exited.
            if stdin.is_none() && readers.iter().all(|(pipe, _)| pipe.is_none()) {
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
            }
            if !progress {
                std::thread::sleep(remaining.min(Duration::from_millis(2)));
            }
        }
    })();
    let status = result.inspect_err(|_| {
        let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
        let _ = child.kill();
        let _ = child.wait();
    })?;
    if !status.success() {
        let why = String::from_utf8_lossy(&errors);
        return Err(io::Error::other(
            why.lines().next().unwrap_or("failed").to_owned(),
        ));
    }
    Ok(output)
}

/// The plain forms of characters, from `iconv`, the C library's own tool,
/// which every Linux has. It is asked to write the characters in ASCII as
/// well as it can (`//TRANSLIT`), one to a line: it answers `"` for each kind
/// of double quote, `EUR` for the euro sign, nothing for a space without
/// width, and `?` where it knows no plain form. Which forms it knows goes by
/// the locale that otled was started in. Nothing if it is not there, gives
/// no answer in time, or answers with other than one line for each.
fn iconv_plain(chars: &[char]) -> Option<Vec<String>> {
    let asked: String = chars.iter().flat_map(|&c| [c, '\n']).collect();
    let text = helper(
        Command::new("iconv").args(["-f", "UTF-8", "-t", "ASCII//TRANSLIT"]),
        Some(&asked),
        HELPER_WAIT,
    )
    .ok()?;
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

/// A line of the log of the keys (`KEYLOG`): the time; what the terminal
/// sent, as crossterm gives it; the key that otled took it for, or `-` for
/// what is none (a modifier alone, a release); and what the editor has after
/// it: the cursor's headline with a `|` at the cursor, the word behind an `@`
/// that the cursor is at, and what the status line says. A paste event gives its length. The resulting headline or message can include pasted text.
fn log_line(
    event: &Event,
    key: Option<Key>,
    ed: Option<&Editor>,
    said: &str,
    time: SystemTime,
) -> String {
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
    let shown = |text: &[u8]| text.iter().map(|&b| screen_char(b)).collect::<String>();
    let has = match ed {
        Some(ed) => match ed.typing() {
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
        },
        None => "no headline's text".to_string(),
    };
    format!(
        "{:02}:{:02}:{:02}.{millis:03}  {sent}  => {key}  => {has}  says {said:?}",
        at.hour, at.minute, at.second
    )
}

/// Desktop text for Ctrl+V and Alt+Y via `wl-paste`, the Wayland desktop's
/// tool for it. A terminal takes a text for the clipboard but does not hand
/// the clipboard over (WezTerm answers no OSC 52 query). The tool reads from
/// the program that owns the clipboard, which may never answer: it gets
/// `HELPER_WAIT` and no more.
#[cfg_attr(test, allow(dead_code))]
fn wl_paste() -> Result<String, String> {
    let bytes = helper(
        Command::new("wl-paste").args(["--no-newline", "--type", "text"]),
        None,
        HELPER_WAIT,
    )
    .map_err(|e| {
        if e.kind() == io::ErrorKind::TimedOut {
            "wl-paste got no answer".to_owned()
        } else {
            format!("wl-paste: {e}")
        }
    })?;
    String::from_utf8(bytes).map_err(|_| "the clipboard holds no text".to_string())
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
/// Blend dim text and triangles 35% of the way toward the background.
const PALE_STRENGTH: f32 = 0.35;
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
    /// A URL in a headline or an open note.
    link: Style,
    /// The part of a pasted URL that S would remove.
    query: Style,
    /// The text that *Search Replace* asks about, on the cursor's headline,
    /// and in a note, where there is no bar.
    asked: Style,
    asked_in_note: Style,
    /// The title of a group in the list of keys.
    title: Style,
    /// Completed headlines, triangles whose children are done, and restored entries.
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

// Compare the resolved outline with the resolved home directory, even when
// HOME names a symbolic link. Keep HOME itself for opening links and files.
fn display_home(home: &str) -> String {
    Path::new(home)
        .canonicalize()
        .map(|path| shown_path(&path))
        .unwrap_or_else(|_| home.to_owned())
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
        for note in group.note.lines() {
            lines.push((format!(" {note}"), false));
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
    /// The list of links, WikiWord targets, roots or outlines and the chosen row.
    choices: Option<(Vec<Listed>, usize)>,
    root_number: Option<usize>,
    outlines_by_name: bool,
    /// The filters, listed in the outline's place for `a-f` to run one of:
    /// the row that is chosen.
    filters: Option<usize>,
    /// What the saves took away, listed in the outline's place for `a-h` to
    /// bring one back; and how many rows the list had when it was last drawn.
    lost: Option<LostList>,
    lost_page: usize,
    query_review: Option<QueryReview>,
    url_rules: Option<PathBuf>,
    /// What opens a URL: the desktop, through xdg-open.
    opener: Opener,
    /// The home folder, for a path that starts with `~/`.
    home: String,
    display_home: String,
    /// What reads the host's clipboard: the desktop, through wl-paste.
    clipboard: Clipboard,
    /// What knows the plain forms of characters: iconv.
    plainer: Plainer,
    autosave: Autosave,
    /// The clock for the time and date that `c-d` types; the tests set it.
    now: fn() -> SystemTime,
    /// The log of the keys, if `OTLED_KEYLOG` named a file for it.
    keylog: Option<std::fs::File>,
    leaving: bool,
}

fn terminal_look(colors: Option<Colors>, no_color: bool) -> Look {
    let mut look = Look::new(if no_color { None } else { colors });
    if no_color {
        look.query = Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }
    look
}

/// Environment settings read once for a run, shared by the startup picker
/// and the outline it opens.
struct Startup {
    wiki: Option<Result<Color, String>>,
    keylog: KeylogStart,
}

enum KeylogStart {
    Off,
    Opened { file: std::fs::File, log: String },
    Failed(String),
}

impl Startup {
    fn from_env(active: Option<&OutlineFile>) -> Self {
        let wiki = std::env::var(WIKI_COLOR).ok().map(|name| {
            named_color(&name).ok_or_else(|| format!("{WIKI_COLOR}: \"{name}\" is no color"))
        });
        let keylog = match std::env::var(KEYLOG) {
            Err(_) => KeylogStart::Off,
            Ok(log) => match open_keylog(Path::new(&log), active) {
                Ok(file) => KeylogStart::Opened { file, log },
                Err(why) => KeylogStart::Failed(format!("{KEYLOG}: {log}: {why}")),
            },
        };
        Self { wiki, keylog }
    }

    /// Show a key-log failure on the picker's status line.
    fn picker_apply(&self, picker: &mut StartupPicker) {
        if let KeylogStart::Failed(why) = &self.keylog {
            picker.refuse(why.clone());
        }
    }

    fn keylog_file(&mut self) -> Option<&mut std::fs::File> {
        match &mut self.keylog {
            KeylogStart::Opened { file, .. } => Some(file),
            KeylogStart::Failed(_) | KeylogStart::Off => None,
        }
    }

    /// Apply the startup settings to the opened outline, handing over the key
    /// log opened for the picker instead of opening it again.
    fn apply(self, app: &mut App) {
        if let Some(wiki) = self.wiki {
            match wiki {
                Ok(color) => app.look = app.look.with_wiki_color(color),
                Err(why) => app.refuse(why),
            }
        }
        match self.keylog {
            KeylogStart::Off => {}
            KeylogStart::Opened { file, log } => {
                app.keylog = Some(file);
                app.say(format!("Logging the keys to {log}"));
            }
            KeylogStart::Failed(why) => app.refuse(why),
        }
        if let Some(reason) = app.file.read_only_reason() {
            if app.message != reason {
                app.message = format!("{reason}. {}", app.message);
            }
        }
    }
}

/// Open the outline chosen in a startup picker.
fn open_selected(path: &Path, indent: usize) -> Result<App, String> {
    let name = shown_filename(path);
    let cannot = |e: io::Error| format!("Cannot open {name}: {e}");
    let (file, bytes) = OutlineFile::open_existing(path).map_err(cannot)?;
    configured_app(Some(&bytes), file, indent).map_err(cannot)
}

fn configured_app(bytes: Option<&[u8]>, file: OutlineFile, indent: usize) -> io::Result<App> {
    let mut app = App::new(bytes, file)?;
    app.ed.set_indent(indent);
    app.url_rules = url_rules::path(
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    );
    Ok(app)
}

/// Validate the argument before taking the terminal. A directory opens
/// no outline until the user chooses one.
pub fn run(name: &str, indent: usize) -> Result<(), String> {
    enum Start {
        File(Box<App>),
        Directory(StartupPicker),
    }
    let path = Path::new(name);
    let cannot_open = |e: io::Error| format!("{}: {e}", shown_path(path));
    let start = if path.is_dir() {
        let paths = crate::file::outlines_in(path).map_err(cannot_open)?;
        if paths.is_empty() {
            return Err("No .otl files in this directory".into());
        }
        Start::Directory(StartupPicker::new(paths))
    } else {
        let (file, bytes) = OutlineFile::open(path).map_err(cannot_open)?;
        let app = configured_app(bytes.as_deref(), file, indent).map_err(cannot_open)?;
        Start::File(Box::new(app))
    };

    let session = Session::start(true)?;
    let (colors, early) = session.colors();
    let mut early = VecDeque::from(early);
    let no_color = crossterm::style::Colored::ansi_color_disabled();
    let look = terminal_look(colors, no_color);
    let mut startup = Startup::from_env(match &start {
        Start::File(app) => Some(&app.file),
        Start::Directory(_) => None,
    });
    let failed = |e: io::Error| format!("the terminal failed: {e}");
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout())).map_err(failed)?;
    let mut app = match start {
        Start::File(app) => app,
        Start::Directory(mut picker) => {
            startup.picker_apply(&mut picker);
            let Some(app) = picker
                .run(
                    &mut terminal,
                    &mut early,
                    PickerView { no_color, look },
                    startup.keylog_file(),
                    |path| open_selected(path, indent),
                )
                .map_err(failed)?
            else {
                return Ok(());
            };
            app
        }
    };
    app.look = look;
    startup.apply(&mut app);
    app.run(&mut terminal, early, no_color).map_err(failed)
}

/// Both the picker and editor drain early input before polling. Some PTYs
/// change size silently, so also check on timeout. Only an open outline
/// has a save deadline. None asks the caller to redraw after a save.
fn next_event(
    terminal: &Terminal<impl Backend<Error = io::Error>>,
    early: &mut VecDeque<Event>,
    drawn: Rect,
    mut app: Option<&mut App>,
) -> io::Result<Option<Event>> {
    if let Some(event) = early.pop_front() {
        return Ok(Some(event));
    }
    let paused = !usable(drawn.width, drawn.height)
        || app
            .as_ref()
            .is_some_and(|app| !app.accepts(None, drawn.width, drawn.height));
    let interval = Duration::from_millis(if paused { 50 } else { 500 });
    loop {
        // Read a queued focus gain before checking whether a save is due.
        let wait = app
            .as_ref()
            .map_or(interval, |app| app.autosave.wait(Instant::now(), interval));
        if event::poll(wait)? {
            return event::read().map(Some);
        }
        if app
            .as_deref_mut()
            .is_some_and(|app| app.autosave_if_due(Instant::now()))
        {
            return Ok(None);
        }
        let size = terminal.size()?;
        if (size.width, size.height) != (drawn.width, drawn.height) {
            return Ok(Some(Event::Resize(size.width, size.height)));
        }
    }
}

impl App {
    fn new(bytes: Option<&[u8]>, file: OutlineFile) -> io::Result<App> {
        let ed = Editor::open(bytes, file.read_only_reason().is_some())?;
        let home = std::env::var("HOME").unwrap_or_default();
        let message = file
            .read_only_reason()
            .unwrap_or(if bytes.is_none() { "New file" } else { "" })
            .to_owned();
        Ok(App {
            ed,
            name: file.display_name(),
            file,
            look: Look::new(None),
            message,
            refused: false,
            asking: None,
            help: None,
            help_pages: 1,
            copied: None,
            choices: None,
            root_number: None,
            outlines_by_name: false,
            filters: None,
            lost: None,
            lost_page: 1,
            query_review: None,
            url_rules: None,
            // No test ever reaches the desktop: each gives its own opener and
            // its own clipboard.
            #[cfg(not(test))]
            opener: Box::new(xdg_open),
            #[cfg(test)]
            opener: Box::new(|url| panic!("a test would have opened {url:?}")),
            display_home: display_home(&home),
            home,
            #[cfg(not(test))]
            clipboard: Box::new(wl_paste),
            #[cfg(test)]
            clipboard: Box::new(|| panic!("a test would have read the clipboard")),
            // Nor does a test run iconv, but for the one that is about it.
            #[cfg(not(test))]
            plainer: Box::new(iconv_plain),
            #[cfg(test)]
            plainer: Box::new(|_| None),
            autosave: Autosave::default(),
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

    fn overlay(&self) -> Option<Overlay> {
        if self.help.is_some() {
            return Some(Overlay::Help);
        }
        if let Some((_, at)) = &self.choices {
            return Some(Overlay::Choices(*at));
        }
        if let Some(at) = self.filters {
            return Some(Overlay::Filters(at));
        }
        if let Some(Prompt::Options { row }) = self.ed.prompt() {
            return Some(Overlay::Options(*row));
        }
        self.lost.as_ref().map(|l| Overlay::Lost(l.chosen))
    }

    /// A clipped question accepts only cancellation or a change to the
    /// proposed rule. None also covers a paste.
    fn accepts(&self, key: Option<Key>, width: u16, height: u16) -> bool {
        if !usable(width, height) {
            return false;
        }
        let base = key.map(|k| k.base);
        if self.overwrite_clipped(width, height) {
            return matches!(base, Some(Base::Esc | Base::Char('n' | 'N')));
        }
        if self.rule_clipped(width, height) {
            return matches!(base, Some(Base::Esc | Base::Tab));
        }
        true
    }

    fn run(
        &mut self,
        terminal: &mut Terminal<impl Backend<Error = io::Error>>,
        mut early: VecDeque<Event>,
        no_color: bool,
    ) -> io::Result<()> {
        while !self.leaving {
            let drawn = terminal
                .draw(|frame| self.draw_terminal(frame, no_color))?
                .area;
            let Some(event) = next_event(terminal, &mut early, drawn, Some(self))? else {
                continue;
            };
            // Focus reports count even while a small window or clipped
            // prompt is suspending keyboard input.
            self.autosave.observe(&event, Instant::now());
            let size = terminal.size()?;
            let key = match &event {
                Event::Key(ev) => term::key_of(ev),
                _ => None,
            };
            if !self.accepts(key, drawn.width, drawn.height)
                || !self.accepts(key, size.width, size.height)
            {
                continue;
            }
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
                let line = log_line(&event, key, Some(&self.ed), &self.message, (self.now)());
                let _ = writeln!(log, "{line}");
            }
            if let Some(text) = self.copied.take() {
                term::copy_out(&text)?;
            }
        }
        Ok(())
    }

    fn destination(&self, file: &OutlineFile) -> String {
        shown_name(&file.display_name(), &self.display_home)
    }

    /// What the status line asks while `asking` is open.
    fn question(&self, asking: &Asking) -> String {
        match asking {
            Asking::Export { file, .. } => {
                format!("{} exists. Overwrite? (Y/N)", self.destination(file))
            }
            Asking::Truncate { room, .. } => {
                format!("Paste too long. {room} fit. T truncate, Esc cancel")
            }
            Asking::Tell { prompt, .. } => prompt.clone(),
            Asking::Abandon => "Abandon changes? (Y/N)".to_string(),
            Asking::Displaced(path) => format!("Saved. Other edit kept at {path}  Esc closes"),
            Asking::Overwrite(_) => format!(
                "{} changed on disk. Overwrite it? (Y/N)",
                self.destination(&self.file)
            ),
            Asking::MakeHeadline(word) => {
                format!("No headline begins with {word}. Make one? (Y/N)")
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
        self.ed.set_clock(Clock::of((self.now)()));
        self.handle_key(key);
        self.report_date_failure();
    }

    // A key can leave a date word through a picker or confirmation as
    // well as through Editor::key. Report it before taking another key.
    fn report_date_failure(&mut self) -> bool {
        if !self.ed.date_unfit() {
            return false;
        }
        if self.message.is_empty() {
            self.refuse(format!(
                "No room for the date: a headline holds {MAX_HEADLINE_CHARS} characters"
            ));
        } else {
            self.refuse(format!("No room for the date. {}", self.message));
        }
        true
    }

    fn handle_key(&mut self, key: Key) {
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
        // One picker for outlines, roots, URLs and WikiWord targets.
        if let Some((items, chosen)) = &mut self.choices {
            let ctrl = key.ctrl && !key.alt && !key.shift;
            let outlines = matches!(items.first(), Some(Listed::Outline(..)));
            self.message.clear();
            if outlines && outline_picker_move(&key, items, chosen, &mut self.outlines_by_name) {
                return;
            }
            let roots = matches!(items.first(), Some(Listed::Root { .. }));
            if roots {
                let number = self.root_number;
                let next = match key.base {
                    Base::Char(c) | Base::Keypad(c)
                        if c.is_ascii_digit() && !key.ctrl && !key.alt =>
                    {
                        Some(
                            number
                                .unwrap_or(0)
                                .saturating_mul(10)
                                .saturating_add(c as usize - '0' as usize),
                        )
                    }
                    Base::Backspace => number.map(|n| n / 10).filter(|&n| n > 0),
                    Base::Up | Base::Down | Base::Home | Base::End | Base::Esc => None,
                    _ => number,
                };
                self.root_number = next;
                if let Some(n) = next {
                    if !(1..=items.len()).contains(&n) {
                        let last = items.len();
                        return self
                            .refuse(format!("Choose 1 to {last} (got {n}). Backspace corrects"));
                    }
                    *chosen = n - 1;
                }
            }
            match key.base {
                Base::Up => *chosen = chosen.saturating_sub(1),
                Base::Down => *chosen = (*chosen + 1).min(items.len().saturating_sub(1)),
                Base::Home if roots => *chosen = 0,
                Base::End if roots => *chosen = items.len().saturating_sub(1),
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
                        Listed::Root { at, text, follow } => {
                            match self.ed.move_under_root(at, follow) {
                                None => self.refuse("Cannot save this move at that depth"),
                                Some(0) => self.say("Already the last child of this root"),
                                Some(n) => {
                                    let what = if n == 1 { "headline" } else { "headlines" };
                                    self.say(format!("Moved {n} {what} under {text}"));
                                }
                            }
                        }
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
            if matches!(self.asking, Some(Asking::Displaced(_))) {
                if key.base == Base::Esc {
                    self.asking = None;
                }
                return;
            }
            if matches!(self.asking, Some(Asking::Truncate { .. })) {
                match key.base {
                    Base::Char('t' | 'T') => {
                        if let Some(Asking::Truncate { text, plain, .. }) = self.asking.take() {
                            let inserted = self.ed.paste_field(&text, true);
                            self.say_pasted(inserted, plain);
                        }
                    }
                    Base::Enter | Base::Esc => self.asking = None,
                    _ => {}
                }
                return;
            }
            let yes = match key.base {
                Base::Char('y' | 'Y') => true,
                Base::Char('n' | 'N') | Base::Esc => false,
                _ => return,
            };
            let asking = self.asking.take().expect("a question is open");
            match (asking, yes) {
                (Asking::Tell { .. } | Asking::Truncate { .. } | Asking::Displaced(_), _) => {
                    unreachable!("handled above")
                }
                (Asking::Export { name, file, .. }, true) => self.export_part(&name, Some(*file)),
                (Asking::Export { name, .. }, false) => self.ed.ask_write(&name),
                (Asking::Abandon, true) => self.leaving = true,
                (Asking::Overwrite(after), true) => self.save(after, true),
                (Asking::MakeHeadline(word), true) => {
                    self.ed.make_headline(&word);
                    self.say(format!("Made the headline {word}, at the outline's end"));
                }
                (_, false) => {}
            }
            return;
        }
        self.message.clear();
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
            Outcome::Leave => self.save(AfterSave::Leave, false),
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
                        let (text, plain) = self.plain(&text, false);
                        let result = self.ed.import_clipboard(&text);
                        if result == Ok(Pasted::Nothing) {
                            return self.refuse("No text to import");
                        }
                        self.say_pasted(result, plain);
                    }
                    Outcome::ClipText => {
                        let first = text.split(['\r', '\n']).next().unwrap_or_default();
                        let (line, plain) = self.plain(first, false);
                        if line.is_empty() {
                            self.refuse("First clipboard line is empty");
                        } else {
                            let result = self.ed.clip_text(&line).map(|()| Pasted::Field);
                            self.say_pasted(result, plain);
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
                if found {
                    self.say(message);
                } else {
                    self.refuse(message);
                }
            }
            Outcome::InvalidRegex(error) => self.refuse(format!("Invalid regex: {error}")),
            Outcome::MultilineSearch => self.refuse("Select one line of text to search"),
            Outcome::MultilineReverse => self.refuse("Select one line of text to reverse"),
            Outcome::MultilineArgument => self.refuse("Select one line of text to open"),
            Outcome::MultilineInHeadline => self.refuse("Paste multiline text into a note"),
            Outcome::OpenTarget(target) => self.follow(target.as_deref()),
            Outcome::OpenOutline(name) => self.open_outline(name.as_deref()),
            Outcome::ChooseRoot { .. } if self.file.is_kept() => {
                self.refuse("Cannot move a branch in a kept version")
            }
            Outcome::ChooseRoot { roots, follow } => {
                let listed = |(at, text)| Listed::Root { at, text, follow };
                self.root_number = None;
                self.choices = Some((roots.into_iter().map(listed).collect(), 0));
            }
            Outcome::MoveInHoist => {
                self.refuse("Leave the hoist or filter before moving to a root")
            }
            Outcome::NoMoveRoot => self.refuse("No other root to move under"),
            Outcome::NoOutlineName => self.refuse("Type an outline filename or press Esc"),
            Outcome::Lost => self.list_lost(),
            Outcome::NoPrevious => self.refuse("No previous position"),
            Outcome::NothingToUndo => self.refuse("Nothing to undo"),
            Outcome::NothingToRedo => self.refuse("Nothing to redo"),
            Outcome::NothingToHoist => self.refuse("Nothing is outside this headline"),
            Outcome::NotHoisted => self.refuse("No headline is hoisted"),
            Outcome::NoBlock => self.refuse("No block shows"),
            Outcome::BlockIsAll => self.refuse("Nothing is outside the block"),
            Outcome::AcrossParts => self.refuse("That would cross from one part to another"),
            Outcome::PartsFirst => self.refuse("A part's first headline stays on the top level"),
            Outcome::NoPlaceBack => self.refuse("No place to go back to"),
            Outcome::NoPlaceAhead => self.refuse("No place to go forward to"),
            Outcome::Full => {
                self.refuse(format!("A headline holds {MAX_HEADLINE_CHARS} characters"))
            }
            Outcome::NoteFull => self.refuse(format!("A note holds {MAX_NOTE_BYTES} bytes")),
            Outcome::NoteBeyondSkplus => self.say(format!(
                "Over {SKPLUS_NOTE_BYTES} bytes: SKPlus would cut the note there"
            )),
            Outcome::NoSuchChar(c) => {
                self.refuse(format!("An .otl file cannot hold the character {c}"))
            }
            Outcome::ReplaceFull => self.refuse(format!(
                "Not replaced: a headline holds {MAX_HEADLINE_CHARS} characters"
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
    }

    fn write_part(&mut self, name: &str) {
        self.export_part(name, None);
    }

    fn export_part(&mut self, name: &str, confirmed: Option<OutlineFile>) {
        let path = match self.file.beside(name, &self.home) {
            Ok(path) => path,
            Err(e) => {
                self.ed.ask_write(name);
                return self.refuse(format!("Not written: {name}: {e}"));
            }
        };
        let shown = match path.strip_prefix(self.file.folder()) {
            Ok(beside) => shown_path(beside),
            Err(_) => shown_name(&shown_path(&path), &self.home),
        };
        let (otl, headlines) = match self.ed.portion_otl() {
            Ok(part) => part,
            Err(e) => {
                self.ed.ask_write(name);
                return self.refuse(format!("Not written: {shown}: {e}"));
            }
        };
        let mut confirmed = confirmed;
        let result = match &mut confirmed {
            Some(file) => self.file.overwrite_export(&path, file, &otl),
            None => match self.file.write_new(&path, &otl) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(Save::Changed),
                other => other.map(|()| Save::Saved),
            },
        };
        let error = match result {
            Ok(Save::Changed) => match confirmed.map_or_else(|| self.file.export_target(&path), Ok)
            {
                Ok(file) => {
                    self.asking = Some(Asking::Export {
                        name: name.into(),
                        file: Box::new(file),
                    });
                    return;
                }
                Err(e) => e,
            },
            Ok(Save::SavedWithConcurrentVersion(kept)) => return self.displaced(&kept),
            Ok(Save::Saved) => {
                let count = if headlines == 1 {
                    "1 headline".into()
                } else {
                    format!("{headlines} headlines")
                };
                return self.say(format!("Wrote {count} to {shown}"));
            }
            Err(e) => e,
        };
        self.ed.ask_write(name);
        self.refuse(format!("Not written: {shown}: {error}"));
    }

    fn list_lost(&mut self) {
        let versions = match self.file.versions() {
            Ok(versions) => versions,
            Err(e) => return self.refuse(format!("The kept versions cannot be read: {e}")),
        };
        let (rows, skipped) = lost::from_versions(&versions.entries);
        let mut warning = String::new();
        if skipped > 0 {
            warning = format!("{skipped} unreadable of {}. ", versions.entries.len());
        }
        if !versions.current && !versions.entries.is_empty() {
            warning.push_str("Current file missing. ");
        }
        if rows.is_empty() {
            if !warning.is_empty() {
                return self.refuse(format!("{warning}No losses to show"));
            }
            return self.refuse(match versions.entries.len() {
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
            widths: LostWidths::measure(&rows),
            warning,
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

    /// F2 with Arg names an exact target. With NOARG, a reference under the
    /// cursor has priority. Otherwise, while a note's window is open, only
    /// the open note's links are offered and its headline's links are
    /// ignored; in the outline, the cursor headline's links are offered, or
    /// else its attached note's links.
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
            let path = match self.file.reference(name, &self.home) {
                Ok(path) => path,
                Err(e) => return self.refuse(format!("Not opened: {e}")),
            };
            if path.exists() {
                return self.open_target(name, path.as_os_str());
            }
            if let Some(parent) = url::wildcard_parent(&path) {
                return self.open_target(name, parent.as_os_str());
            }
        }
        // Ordinary words need not be filenames. Only NOARG can fall back
        // to the offered links, before offering to create an undefined WikiWord.
        if argument.is_none() {
            let mut urls = self.ed.openable_links();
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
            [] if wiki.word.chars().count() > MAX_HEADLINE_CHARS => {
                self.refuse(format!("A headline holds {MAX_HEADLINE_CHARS} characters"))
            }
            [] => {
                self.asking = Some(Asking::MakeHeadline(wiki.word));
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
            let path = match self.file.beside(name, &self.home) {
                Ok(path) => path,
                Err(e) => return self.refuse(format!("Cannot open {name}: {e}")),
            };
            // The suffix filters the picker. An explicit path is checked by Editor::open.
            return self.save(AfterSave::Switch(path), false);
        }
        match self.file.other_outlines() {
            Err(e) => self.refuse(format!("Cannot list outlines: {e}")),
            Ok(paths) if paths.is_empty() => self.refuse("No other .otl files in this directory"),
            Ok(paths) => {
                let (items, by_name) = outline_choices(paths, false);
                self.outlines_by_name = by_name;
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
        let path = url::is_path(url);
        let file = if path {
            match self.file.reference(url, &self.home) {
                Ok(file) => Some(file),
                Err(e) => return self.refuse(format!("Not opened: {e}")),
            }
        } else {
            url::local_path(url, &self.home).map(PathBuf::from)
        };
        if file.as_ref().is_some_and(|file| !file.exists()) {
            let parent = file.as_deref().and_then(url::wildcard_parent);
            if let Some(parent) = parent {
                return self.open_target(url, parent.as_os_str());
            }
            return self.refuse(format!("No such file: {url}"));
        }
        // Keep file:// URLs as URLs. Only local paths need ~/ expanded.
        let handed = match &file {
            Some(file) if path => file.as_os_str(),
            _ => OsStr::new(url),
        };
        self.open_target(url, handed);
    }

    fn open_target(&mut self, url: &str, handed: &OsStr) {
        match (self.opener)(handed) {
            Ok(()) => self.say(format!("Sent to opener {url}")),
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

    fn displaced(&mut self, path: &Path) {
        self.message.clear();
        let relative = path.strip_prefix(self.file.folder()).unwrap_or(path);
        let shown = shown_path(relative);
        self.asking = Some(Asking::Displaced(shown));
    }

    fn saved(&mut self, automatic: bool, displaced: Option<&Path>) {
        self.ed.set_changed(false);
        self.autosave.reset_file();
        if self.file.read_only_reason().is_some() {
            self.ed.make_read_only();
        }
        if let Some(path) = displaced {
            self.displaced(path);
        } else if self.file.read_only_reason().is_some() {
            self.say("Saved with read-only permissions");
        } else if !automatic {
            self.say("Saved");
        }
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
                    Some(next)
                }
                Err(e) => {
                    let name = shown_filename(path);
                    return self
                        .refuse(format!("Cannot open {name}: {e}").replace(char::is_control, "?"));
                }
            }
        } else {
            None
        };

        if self.report_date_failure() {
            return;
        }
        // Like Ctrl+4, switching writes only an edited outline. Explicit saves
        // also write cursor and fold changes, even with no changed dot.
        if matches!(after, AfterSave::Stay) || self.ed.changed() {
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
            let automatic = after == AfterSave::Automatic;
            let result = self
                .ed
                .to_otl()
                .and_then(|bytes| self.file.save(&bytes, confirmed && !automatic));
            match result {
                Ok(Save::Changed) if automatic => {
                    return self.pause_autosave("File changed on disk");
                }
                Ok(Save::Changed) => {
                    self.asking = Some(Asking::Overwrite(after));
                    return;
                }
                Err(e) if automatic => return self.pause_autosave(&e.to_string()),
                Err(e) => return self.refuse(format!("Not saved: {e}")),
                Ok(Save::SavedWithConcurrentVersion(path)) => {
                    return self.saved(automatic, Some(&path));
                }
                Ok(Save::Saved) => self.saved(automatic, None),
            }
        }
        match after {
            AfterSave::Automatic | AfterSave::Stay => {}
            AfterSave::Leave => self.leaving = true,
            AfterSave::Switch(_) => {
                let (file, editor) = next.expect("validated destination");
                self.autosave.reset_file();
                self.ed.switch_to(editor);
                self.name = file.display_name();
                self.say(file.read_only_reason().unwrap_or(""));
                self.file = file;
            }
        }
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
    pub(super) const OUTLINE: &[u8] = include_bytes!("../../../testdata/new_format/basic.otl");

    pub(super) struct Scratch {
        pub(super) dir: crate::support::ScratchDir,
        pub(super) path: PathBuf,
    }

    impl Scratch {
        /// The old versions that the saves have kept, the oldest first.
        pub(super) fn kept(&self) -> Vec<Vec<u8>> {
            let Ok(dir) = fs::read_dir(self.dir.join(".kbackup")) else {
                return Vec::new();
            };
            let mut names: Vec<_> = dir.map(|e| e.unwrap().path()).collect();
            names.sort();
            names.iter().map(|name| fs::read(name).unwrap()).collect()
        }
    }

    /// An app on a copy of the outline in a folder of its own.
    pub(super) fn app(test: &str) -> (App, Scratch) {
        let dir = crate::support::scratch(test);
        let path = dir.join("T.otl");
        fs::write(&path, OUTLINE).unwrap();
        let (file, bytes) = OutlineFile::open(path.to_str().unwrap()).unwrap();
        let mut app = App::new(bytes.as_deref(), file).unwrap();
        // Keep screen layouts independent of the temporary directory.
        app.name = "T.otl".into();
        app.url_rules = url_rules::path(Some(dir.join("config")), None);
        (app, Scratch { dir, path })
    }

    pub(super) fn keys(app: &mut App, keys: &str) {
        for name in keys.split_whitespace() {
            app.key(Key::parse(name).unwrap_or_else(|| panic!("{name}: not a key")));
        }
    }

    /// Put a URL in the current headline's note without disturbing the cursor.
    pub(super) fn note_url(app: &mut App, url: &str) {
        keys(app, "f9");
        app.paste(url);
        keys(app, "esc");
    }

    /// The screen as rows of text, the cursor's place, and the cells of the bar.
    pub(super) struct Drawn {
        pub(super) rows: Vec<String>,
        pub(super) cursor: (u16, u16),
        pub(super) bar: Vec<(u16, u16)>,
    }

    /// The screen's cells, and the cursor's place.
    pub(super) fn cells(app: &mut App, width: u16, height: u16) -> (Buffer, (u16, u16)) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let at = terminal.get_cursor_position().unwrap();
        (terminal.backend().buffer().clone(), (at.x, at.y))
    }

    /// Where on the screen a cell is as `is` says, row by row.
    pub(super) fn where_cells(buffer: &Buffer, is: impl Fn(&Cell) -> bool) -> Vec<(u16, u16)> {
        let area = buffer.area;
        let all = (0..area.height).flat_map(|y| (0..area.width).map(move |x| (x, y)));
        all.filter(|&at| is(&buffer[at])).collect()
    }

    pub(super) fn draw(app: &mut App, width: u16, height: u16) -> Drawn {
        let (buffer, cursor) = cells(app, width, height);
        let mut rows = Vec::new();
        let mut bar = Vec::new();
        for y in 0..height {
            let mut row = String::new();
            let mut next = 0;
            for x in 0..width {
                let cell = &buffer[(x, y)];
                // A wide glyph occupies its following cell too.
                if x >= next {
                    row.push_str(cell.symbol());
                    next = x.saturating_add(Span::raw(cell.symbol()).width() as u16);
                }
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
        let seed = writer.ed.to_otl().unwrap();
        assert_eq!(writer.file.save(&seed, false).unwrap(), Save::Saved);
        let (file, bytes) = OutlineFile::open(scratch.path.to_str().unwrap()).unwrap();
        let mut view = App::new(bytes.as_deref(), file).unwrap();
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
        assert!(scratch.dir.join("copy.otl").is_file());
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
    fn a_paste_while_choosing_a_filter_leaves_the_outline_alone() {
        let (mut app, _scratch) = app("filter-paste");
        let before = app.ed.to_otl().unwrap();
        keys(&mut app, "a-f");
        for text in ["hidden", "https://example.test"] {
            app.paste(text);
            assert!(app.filters.is_some() && app.asking.is_none());
            assert_eq!(app.ed.to_otl().unwrap(), before);
            assert!(!app.ed.changed());
        }
    }

    #[test]
    fn a_helper_timeout_stops_descendants_that_hold_its_pipes_open() {
        let (_, scratch) = app("helper-pipes");
        let lock = scratch.dir.join("busy");
        let mut command = Command::new("sh");
        // The child inherits both the lock and pipes. The shell can
        // already have exited by the time the deadline is reached.
        command
            .args(["-c", r#"exec 3>"$1"; flock 3; sleep 4 &"#, "helper"])
            .arg(&lock);
        assert_eq!(
            helper(&mut command, None, Duration::from_millis(300))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        let file = fs::File::open(lock).unwrap();
        let until = Instant::now() + Duration::from_secs(1);
        while file.try_lock().is_err() {
            assert!(Instant::now() < until, "helper still holds a lock");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_retry_that_preserves_read_only_permissions_also_changes_the_session() {
        let (mut app, scratch) = app("read-only-retry");
        let mode =
            |bits| fs::set_permissions(&scratch.path, fs::Permissions::from_mode(bits)).unwrap();
        keys(&mut app, "x");
        mode(0o400);
        keys(&mut app, "c-k d");
        assert!(app.ed.changed() && app.refused);
        assert!(app.file.read_only_reason().is_none());
        mode(0o600);
        keys(&mut app, "c-k d");
        if app.asking.is_some() {
            keys(&mut app, "y");
        }
        assert!(!app.ed.changed());
        assert_eq!(
            fs::metadata(&scratch.path).unwrap().permissions().mode() & 0o777,
            0o400
        );
        assert_eq!(fs::read(&scratch.path).unwrap(), app.ed.to_otl().unwrap());
        assert!(app.file.read_only_reason().is_some());
        assert!(draw(&mut app, 80, 10).rows[0].contains("Read-only"));
        keys(&mut app, "z");
        assert!(app.refused && !app.ed.changed());
        mode(0o600);
        assert!(OutlineFile::open(&scratch.path)
            .unwrap()
            .0
            .read_only_reason()
            .is_none());
    }

    #[test]
    fn helpers_drain_both_pipes_check_exit_status_and_time_out_after_eof() {
        let run = |script: &str, wait| helper(Command::new("sh").args(["-c", script]), None, wait);
        let input = "x".repeat(262144);
        assert_eq!(
            helper(
                Command::new("sh").args(["-c", "head -c 262144 /dev/zero >&2; cat"]),
                Some(&input),
                HELPER_WAIT
            )
            .unwrap(),
            input.as_bytes()
        );
        assert_eq!(
            run("head -c 262144 /dev/zero >&2; printf ok", HELPER_WAIT).unwrap(),
            b"ok"
        );
        assert_eq!(
            run(r"printf '\377' >&2; printf ok", HELPER_WAIT).unwrap(),
            b"ok"
        );
        assert!(run("printf ok; exit 1", HELPER_WAIT).is_err());
        assert_eq!(
            run("exec 1>&- 2>&-; exec sleep 3", Duration::from_millis(100))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn a_key_log_never_appends_to_an_outline_or_a_backup() {
        let (_app, scratch) = app("keylog-outline");
        fs::set_permissions(&scratch.path, fs::Permissions::from_mode(0o600)).unwrap();
        let alias = scratch.dir.join("events");
        fs::hard_link(&scratch.path, &alias).unwrap();
        for path in [&scratch.path, &alias] {
            assert!(open_keylog(path, None).is_err(), "{path:?}");
        }
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);

        let new = scratch.dir.join("extensionless");
        let (active, _) = OutlineFile::open(&new).unwrap();
        assert!(open_keylog(&new, Some(&active)).is_err());
        assert!(!new.exists());

        let folder = scratch.dir.join(otl::versions::KEPT_DIR);
        fs::create_dir(&folder).unwrap();
        let backup = folder.join("old");
        assert!(open_keylog(&backup, None).is_err());
        assert!(!backup.exists());
    }

    #[test]
    fn the_key_log_cannot_claim_or_append_to_an_outline_lock() {
        let (app, scratch) = app("log-lock");
        let sidecar = scratch.dir.join(".T.otl.lock");
        fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(open_keylog(&sidecar, Some(&app.file)).is_err());
        let alias = scratch.dir.join("log");
        fs::hard_link(&sidecar, &alias).unwrap();
        assert!(open_keylog(&alias, None).is_err());
        assert_eq!(fs::metadata(&sidecar).unwrap().len(), 0);
        let future = scratch.dir.join(".other.otl.lock");
        assert!(open_keylog(&future, None).is_err());
        assert!(!future.exists());
        let no_ext = scratch.dir.join("file");
        fs::write(&no_ext, OUTLINE).unwrap();
        fs::set_permissions(&no_ext, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(open_keylog(&no_ext, None).is_err());
        drop(app);
        assert!(OutlineFile::open(&scratch.path)
            .unwrap()
            .0
            .read_only_reason()
            .is_none());
    }

    #[test]
    fn recovery_and_the_picker_distinguish_control_bytes_from_literal_names() {
        let (mut app, _scratch) = app("recovery-name");
        for (name, expected) in [
            ("a?b.otl", "a?b.otl"),
            ("a\nb.otl", "\"a\\nb.otl\""),
            ("a\tb.otl", "\"a\\tb.otl\""),
        ] {
            let path = app.file.folder().join(name);
            app.displaced(&path);
            assert!(draw(&mut app, 100, 5).rows[0].contains(expected));
            assert_eq!(shown_filename(&path), expected);
            keys(&mut app, "esc");
        }
    }

    #[test]
    fn opening_a_relative_name_preserves_the_folders_raw_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let dir = crate::support::scratch("raw-path");
        let folder = dir.join(std::ffi::OsStr::from_bytes(b"raw-\xff"));
        fs::create_dir(&folder).unwrap();
        let path = folder.join("chosen.otl");
        fs::write(&path, OUTLINE).unwrap();
        let mut app = open_selected(&path, 2).unwrap();
        let target = app.file.folder().join("doc.txt");
        fs::write(&target, "test").unwrap();
        let opened = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = opened.clone();
        app.opener = Box::new(move |arg| {
            assert_eq!(Path::new(arg), target);
            flag.set(true);
            Ok(())
        });
        app.follow(Some("doc.txt"));
        assert!(opened.get());
        app.displaced(&folder.join(OsStr::from_bytes(b"raw-\xff.tmp")));
        assert!(draw(&mut app, 100, 4).rows[0].contains("raw-\\xFF"));
    }

    #[test]
    fn home_references_share_the_same_root_and_never_guess_a_missing_home() {
        let (mut app, scratch) = app("home-path");
        let opened = opened(&mut app);
        let home = scratch.dir.join("home");
        fs::create_dir(&home).unwrap();
        app.home = home.to_str().unwrap().to_owned();
        fs::write(home.join("a b"), b"local").unwrap();
        app.follow(Some("~//a b"));
        assert_eq!(*opened.borrow(), [home.join("a b").to_string_lossy()]);
        app.home.clear();
        app.open("~/other");
        assert!(app.refused && app.message.contains("HOME"));
        app.open_outline(Some("~/other"));
        assert!(app.refused && app.message.contains("HOME"));
        app.write_part("~/never-created/other");
        assert!(app.refused && app.message.contains("HOME"));
        assert!(matches!(app.ed.prompt(), Some(Prompt::Write { .. })));
    }

    #[test]
    fn a_key_log_is_private_before_the_first_event() {
        let (_app, scratch) = app("keylog-mode");
        let path = scratch.dir.join("events");
        let log = open_keylog(&path, None).unwrap();
        assert_eq!(log.metadata().unwrap().permissions().mode() & 0o077, 0);
        drop(log);
        let link = scratch.dir.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_keylog(&link, None).is_err());
        let fifo = scratch.dir.join("fifo");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        assert!(open_keylog(&fifo, None).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            open_keylog(&path, None).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(fs::read(&path).unwrap().is_empty());
    }

    /// WezTerm's own colors, and Solarized Light's.
    pub(super) const DARK: Colors = Colors {
        text: (0xb2, 0xb2, 0xb2),
        background: (0, 0, 0),
    };
    pub(super) const LIGHT: Colors = Colors {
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
                "═ T.otl ═ ● ═ Cannot demote here   ═════════════════════════════",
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
        assert!(draw(&mut app, 64, 6).rows[0].starts_with("═ T.otl ═ Saved ═"));
        assert!(where_cells(&buffer, |cell| cell.fg == Color::Red).is_empty());
        assert!(where_cells(&buffer, |cell| cell.fg == amber).is_empty());
        keys(&mut app, "x c-k q");
        let (buffer, _) = cells(&mut app, 64, 6);
        assert!(draw(&mut app, 64, 6).rows[0].contains("Abandon changes? (Y/N)"));
        assert!(where_cells(&buffer, |cell| cell.fg == Color::Red).is_empty());
        keys(&mut app, "n f6");
        let (buffer, _) = cells(&mut app, 64, 6);
        assert!(draw(&mut app, 64, 6).rows[0].starts_with("═ T.otl ═ ● ═ F6 is not a command"));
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
        assert_eq!(fs::read(&scratch.path).unwrap(), app.ed.to_otl().unwrap());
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
        assert!(!rows[0].contains("T.otl"));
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
        // 20 rows for the list, one column wide: seven pages.
        let mut seen = Vec::new();
        let turns = [
            (1, "pgdn"),
            (2, "pgdn"),
            (3, "pgdn"),
            (4, "pgdn"),
            (5, "pgdn"),
            (6, "pgdn"),
            (7, "pgdn"),
            (7, "pgup"),
            (6, "x"),
        ];
        for (page, next) in turns {
            let Drawn { rows, .. } = draw(&mut app, 64, 21);
            let said = format!("Keys, page {page} of 7: pgdn or pgup; any other key goes back");
            assert!(rows[0].contains(&said), "{}", rows[0]);
            if seen.len() < page {
                seen.push(rows[1..].join("\n"));
            }
            keys(&mut app, next);
        }
        assert!(app.help.is_none());
        // Between them the seven pages have every command once.
        let seen = seen.join("\n");
        for (keys, name) in app.ed.key_list().iter().flat_map(|group| &group.commands) {
            let lines = seen.lines().filter(|line| line.contains(name)).count();
            assert_eq!(lines, 1, "{keys}: {name}");
        }
        // No page starts with an empty row or ends with a title.
        keys(&mut app, "f1");
        for _ in 0..7 {
            let Drawn { rows, .. } = draw(&mut app, 64, 21);
            assert_ne!(rows[1], "");
            let last = rows.iter().rposition(|row| !row.is_empty()).unwrap();
            assert!(
                !app.ed
                    .key_list()
                    .iter()
                    .any(|group| rows[last].trim_end() == group.title),
                "{}",
                rows[last]
            );
            keys(&mut app, "pgdn");
        }
        // On the first page pgup stays there, on the last pgdn does.
        assert_eq!(app.help, Some(6));
        keys(&mut app, "pgup pgup pgup pgup pgup pgup pgup");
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
            assert_eq!(
                section("Links"),
                ["F2", "a-u", "a-e", "a-v", "a-left", "a-right"]
            );
            assert!(rows
                .iter()
                .any(|row| row.contains("Hidden link: [label] URL shows [label].")));
            assert!(rows
                .iter()
                .any(|row| row.contains("a-e edits URL; a-v reveals.")));
            assert!(!section("Notes")
                .iter()
                .any(|line| line.contains("Hidden link")));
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
        let mut help = String::new();
        loop {
            let rows = draw(&mut app, 80, 80).rows;
            help.push_str(&rows.join("\n"));
            help.push('\n');
            if app.help == Some(app.help_pages - 1) {
                break;
            }
            keys(&mut app, "pgdn");
        }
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
    fn only_the_triangle_dims_when_the_direct_children_are_done() {
        let (mut app, _scratch) = app("dim-triangle");
        // B mid has a note and a literal pointer. Its child is done and
        // its grandchild is still unfinished.
        keys(&mut app, "down f9 n esc ► down a-x up c-kp-");
        let closed = app.ed.to_otl().unwrap();
        for colors in [Some(DARK), Some(LIGHT), None] {
            app.look = Look::new(colors);
            let (buffer, _) = cells(&mut app, 50, 10);
            let at = |x| &buffer[(x, 2)];
            assert_eq!(at(3).symbol(), "▶");
            assert_eq!(at(3).fg, app.look.pale.fg.unwrap_or(Color::Reset));
            assert_eq!(at(3).modifier.contains(Modifier::DIM), colors.is_none());
            assert_eq!(at(4).symbol(), "≡");
            assert_eq!(at(4).fg, Color::Cyan);
            assert!(!at(4).modifier.contains(Modifier::DIM));
            assert_eq!(at(5).symbol(), "►");
            assert_eq!(at(5).fg, Color::Reset);
            assert!(!at(5).modifier.contains(Modifier::DIM));
            assert_eq!(app.ed.to_otl().unwrap(), closed);
        }
        keys(&mut app, "up");
        let (buffer, _) = cells(&mut app, 50, 10);
        assert!(buffer[(3, 2)].modifier.contains(Modifier::DIM));
        assert!(!buffer[(6, 2)].modifier.contains(Modifier::DIM));

        // Under NO_COLOR a tag ending the previous row must not cause
        // a color reset on the triangle.
        keys(&mut app, "a-x down down");
        let mut terminal = Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|frame| app.draw_terminal(frame, true))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert!(buffer.content.iter().all(|cell| cell.fg == Color::Reset));
        assert_eq!(buffer[(3, 2)].symbol(), "▶");
        assert!(buffer[(3, 2)].modifier.contains(Modifier::DIM));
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
                "═ T.otl ════════════════════════════════",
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
            rows[0].starts_with("═ T.otl ═ F6 is not a command in this version ═"),
            "{}",
            rows[0]
        );
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        keys(&mut app, "down");
        let Drawn { rows, .. } = draw(&mut app, 80, 6);
        assert!(rows[0].starts_with("═ T.otl ═══"), "{}", rows[0]);
        // The first key of a two-key command shows until the second comes.
        keys(&mut app, "c-k");
        let Drawn { rows, .. } = draw(&mut app, 80, 6);
        assert!(rows[0].starts_with("═ T.otl ═ c-k ═"), "{}", rows[0]);
    }

    #[test]
    fn in_a_narrow_window_the_name_gives_way() {
        let (mut app, _scratch) = app("narrow");
        keys(&mut app, "f6");
        // Of a path, as much of its end as there is room for.
        app.name = "some/where/T.otl".to_string();
        assert_eq!(
            draw(&mut app, 58, 4).rows[0],
            "═ some/where/T.otl ═ F6 is not a command in this version ═"
        );
        assert_eq!(
            draw(&mut app, 50, 4).rows[0],
            "═ re/T.otl ═ F6 is not a command in this version ═"
        );
        assert_eq!(
            draw(&mut app, 47, 4).rows[0],
            "═ T.otl ═ F6 is not a command in this version ═"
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
        assert_eq!(draw(&mut app, 20, 4).rows[0], "═ some/where/T.otl ═");
    }

    #[test]
    fn status_shows_the_resolved_path_on_open_and_switch() {
        let (writer, scratch) = app("status-path");
        drop(writer);
        let alias = scratch.dir.join("alias.otl");
        std::os::unix::fs::symlink("T.otl", &alias).unwrap();
        let (file, bytes) = OutlineFile::open(&alias).unwrap();
        let mut app = App::new(bytes.as_deref(), file).unwrap();
        let home = scratch.dir.join("home");
        std::os::unix::fs::symlink(".", &home).unwrap();
        app.display_home = display_home(home.to_str().unwrap());
        assert!(draw(&mut app, 60, 4).rows[0].starts_with("═ ~/T.otl ═"));

        fs::create_dir(scratch.dir.join("sub")).unwrap();
        fs::write(scratch.dir.join("sub/other.otl"), OUTLINE).unwrap();
        std::os::unix::fs::symlink("sub/other.otl", scratch.dir.join("next.otl")).unwrap();
        keys(&mut app, "f10 n e x t c-o");
        assert!(draw(&mut app, 60, 4).rows[0].starts_with("═ ~/sub/other.otl ═"));
    }

    /// A file in the user's home folder is named as a shell names it.
    #[test]
    fn a_path_in_the_home_folder_starts_with_a_tilde() {
        assert_eq!(
            shown_name("/home/me/SKPLUS/A.otl", "/home/me"),
            "~/SKPLUS/A.otl"
        );
        assert_eq!(shown_name("/home/me/A.otl", "/home/me/"), "~/A.otl");
        // Not another user's folder, a path that only starts alike, a
        // relative path, or a home that is not known.
        for (name, home) in [
            ("/home/men/A.otl", "/home/me"),
            ("/srv/home/me/A.otl", "/home/me"),
            ("SKPLUS/A.otl", "/home/me"),
            ("/home/me/A.otl", ""),
            ("/A.otl", "/"),
        ] {
            assert_eq!(shown_name(name, home), name, "{home}");
        }
        let (mut app, _scratch) = app("home");
        app.display_home = "/home/someone".to_string();
        app.name = "/home/someone/notes/of/the/year/T.otl".to_string();
        assert_eq!(
            draw(&mut app, 40, 4).rows[0],
            "═ ~/notes/of/the/year/T.otl ════════════"
        );
        // In a narrow window its end is kept, as of any path.
        assert_eq!(draw(&mut app, 24, 4).rows[0], "═ es/of/the/year/T.otl ═");
    }

    #[test]
    fn root_picker_stays_or_follows_and_cancel_leaves_the_branch_alone() {
        let (mut app, scratch) = app("root-picker");
        keys(&mut app, "a-t a-m");
        assert!(
            app.message.contains("MoveUnderRoot (NOARG+NULLARG)"),
            "{}",
            app.message
        );
        keys(&mut app, "down right right a-m");
        let picker = draw(&mut app, 80, 6);
        assert!(picker.rows[0].contains("Move and stay"));
        assert_eq!(
            &picker.rows[1..4],
            [" 1  A top", " 2  E closed leaf", " 3  F open leaf"]
        );
        app.paste("ignored");
        keys(&mut app, "down esc");
        assert!(!app.ed.changed());
        assert_eq!(app.ed.current().unwrap().text, b"B mid");
        keys(&mut app, "a-m 2 enter");
        assert!(app
            .message
            .contains("Moved 3 headlines under E closed leaf"));
        assert_eq!(app.ed.current().unwrap().text, b"B2 mid leaf");
        assert!(!app.ed.headlines()[2].open);
        keys(&mut app, "a-bksp kp-center a-m");
        let picker = draw(&mut app, 80, 6);
        assert!(picker.rows[0].contains("Move and follow"));
        keys(&mut app, "down enter");
        assert_eq!(app.ed.current().unwrap().text, b"B mid");
        assert_eq!(app.ed.typing().unwrap().pos, 2);
        assert!(app.ed.headlines()[2].open);
        keys(&mut app, "c-k d");
        assert_eq!(fs::read(&scratch.path).unwrap(), app.ed.to_otl().unwrap());
        assert!(!app.ed.changed());
    }

    #[test]
    fn root_picker_omits_self_and_validates_multidigit_numbers() {
        let (mut app, _scratch) = app("root-numbers");
        app.ed = Editor::new();
        keys(&mut app, "s");
        keys(&mut app, &"end enter t ".repeat(12));
        keys(&mut app, "c-pgup a-m");
        let picker = draw(&mut app, 40, 4);
        assert_eq!(picker.rows[1], "  1  t");
        assert_eq!(app.choices.as_ref().unwrap().0.len(), 12);
        keys(&mut app, "1 3 enter");
        assert!(app.choices.is_some() && app.refused);
        keys(&mut app, "bksp kp2");
        assert_eq!(app.choices.as_ref().unwrap().1, 11);
        assert!(draw(&mut app, 40, 4).rows.iter().any(|r| r == " 12  t"));
        keys(&mut app, "enter");
        let heads = app.ed.headlines();
        assert_eq!(heads[12].text, b"s");
        assert_eq!(heads[12].level, 1);
        assert_eq!(app.ed.current().unwrap().text, b"t");
    }

    #[test]
    fn root_picker_does_not_expand_a_date_on_cancel_or_no_op() {
        let (mut app, _scratch) = app("root-date");
        keys(&mut app, "down down down down end space @ w e d");
        let before = app.ed.to_otl().unwrap();
        keys(&mut app, "a-m esc");
        assert_eq!(app.ed.to_otl().unwrap(), before);
        keys(&mut app, "a-m enter");
        assert!(app.message.contains("Already"));
        assert_eq!(app.ed.to_otl().unwrap(), before);
    }

    #[test]
    fn root_picker_uses_the_clock_at_confirmation_and_reports_failed_expansion() {
        let (mut app, _scratch) = app("root-confirm-date");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        keys(&mut app, "down end space @ t o d a y f10 a-m 2");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945 + 86_400);
        keys(&mut app, "enter");
        assert_eq!(
            app.ed.current().unwrap().text,
            format!("B mid @{}", day_after(86_400)).as_bytes()
        );
        keys(&mut app, "a-bksp a-bksp esc");
        assert!(app.ed.current().unwrap().text.ends_with(b"@today"));
        app.ed = Editor::from_otl(OUTLINE).unwrap();
        keys(&mut app, "end");
        app.paste(&"x".repeat(MAX_HEADLINE_CHARS - 12));
        keys(&mut app, "space @ w e d a-m 1 enter");
        assert!(
            app.message
                .contains("No room for the date. Moved 5 headlines"),
            "{}",
            app.message
        );
        keys(&mut app, "c-4");
        assert!(app.leaving);
    }

    #[test]
    fn canceling_the_root_picker_keeps_the_note_find_position() {
        let (mut app, _scratch) = app("root-find");
        keys(&mut app, "f9 x space x esc f10 x f3");
        assert_eq!(app.ed.note().unwrap().line_and_col(), (1, 1));
        keys(&mut app, "esc a-m esc f3");
        assert_eq!(app.ed.note().unwrap().line_and_col(), (1, 3));
    }

    #[test]
    fn headlines_are_made_moved_and_joined() {
        let (mut app, _scratch) = app("shape");
        // A new first child alongside B mid.
        keys(&mut app, "end a-enter n e w");
        let Drawn { rows, cursor, .. } = draw(&mut app, 60, 8);
        assert_eq!(rows[1..4], ["   A top", "     new", "     B mid"]);
        assert_eq!(cursor, (8, 2));
        assert!(rows[0].starts_with("═ T.otl ═ ● ═══"), "{}", rows[0]);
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
            "═ T.otl ═ Cannot demote here   ═══════════════════════════════"
        );
        // The cursor is after the message, a space apart.
        assert_eq!(cursor, (29, 0));
        // As in SKPlus the key that takes the message away does nothing else.
        keys(&mut app, "down");
        let Drawn { rows, cursor, .. } = draw(&mut app, 62, 6);
        assert!(rows[0].starts_with("═ T.otl ═══"), "{}", rows[0]);
        assert_eq!(cursor, (3, 1));
        assert!(!app.ed.changed());
    }

    #[test]
    fn deleting_a_closed_headline_asks_about_those_under_it() {
        let (mut app, _scratch) = app("delete");
        keys(&mut app, "down c-kp- c-y");
        let Drawn { rows, cursor, .. } = draw(&mut app, 80, 8);
        assert!(
            rows[0].starts_with("═ T.otl ═ Delete hidden headlines (Y/N)?   ═"),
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
        let before = app.ed.to_otl().unwrap();
        app.paste("yes");
        keys(&mut app, "c-y enter n");
        assert_eq!(app.ed.to_otl().unwrap(), before);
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
        assert!(rows[0].starts_with("═ T.otl ═ ● ═"), "{}", rows[0]);
        // An empty internal clipboard leaves the edit where it was.
        keys(&mut app, "ins");
        let Drawn { rows, .. } = draw(&mut app, 80, 6);
        let said = "═ T.otl ═ ● ═ The internal clipboard is empty ═";
        assert!(rows[0].starts_with(said), "{}", rows[0]);
        keys(&mut app, "c-k d");
        let Drawn { rows, .. } = draw(&mut app, 60, 6);
        assert!(rows[0].starts_with("═ T.otl ═ Saved ═"), "{}", rows[0]);
        keys(&mut app, "! c-4");
        assert!(app.leaving);
        let saved = fs::read(&scratch.path).unwrap();
        assert_eq!(saved, app.ed.to_otl().unwrap());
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
        assert!(rows[0].starts_with("═ T.otl ═ ● ═"), "{}", rows[0]);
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
        assert_eq!(app.message, "An .otl file cannot hold the character €");
        assert!(!app.ed.changed());
        // The first key of a two-key command shows while it waits for the second.
        keys(&mut app, "c-q");
        let Drawn { rows, .. } = draw(&mut app, 60, 6);
        assert!(rows[0].starts_with("═ ≡ A top ═ c-q ═"), "{}", rows[0]);
        keys(&mut app, "d");
        for _ in 0..300 {
            keys(&mut app, "x");
        }
        assert_eq!(app.message, "");
        assert_eq!(app.ed.headlines()[0].note.as_ref().unwrap().len(), 300);
        // A note at its byte limit refuses another typed character.
        let (mut full, _scratch) = self::app("note-full-typed");
        keys(&mut full, "f9");
        full.paste(&"x".repeat(MAX_NOTE_BYTES));
        keys(&mut full, "x");
        assert_eq!(full.message, "A note holds 131071 bytes");
    }

    /// Export leaves the active outline alone. Declining an overwrite
    /// restores the destination field so the user can edit the name.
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
            row.starts_with("═ T.otl ═ Write the whole outline to: "),
            "{row}"
        );
        keys(&mut app, "c o p y");
        let row = status(&mut app);
        assert!(
            row.starts_with("═ T.otl ═ Write the whole outline to: copy "),
            "{row}"
        );
        keys(&mut app, "enter");
        assert_eq!(app.message, "Wrote 7 headlines to copy.otl");
        assert!(!app.refused && app.ed.prompt().is_none() && !app.ed.changed());
        let copy = read("copy.otl");
        assert_eq!(copy, app.ed.to_otl().unwrap());

        // Declining leaves the original file intact and restores the field.
        keys(&mut app, "down c-k w c o p y enter");
        assert!(status(&mut app).contains("copy.otl exists. Overwrite? (Y/N)"));
        keys(&mut app, "n");
        assert_eq!(read("copy.otl"), copy);
        keys(&mut app, "2");
        let row = status(&mut app);
        assert!(
            row.starts_with("═ T.otl ═ Write the whole outline to: copy2 "),
            "{row}"
        );
        keys(&mut app, "enter");
        assert_eq!(app.message, "Wrote 7 headlines to copy2.otl");
        assert_eq!(read("copy2.otl"), app.ed.to_otl().unwrap());

        // A hoisted headline: it and those under it. A folder that is not
        // there is not made: the name is asked for again.
        keys(&mut app, "a-[ c-k w");
        let row = status(&mut app);
        assert!(row.contains("═ Write the hoisted headlines to: "), "{row}");
        keys(&mut app, "s u b / m i d enter");
        assert!(
            app.message.starts_with("Not written: sub/mid.otl: "),
            "{}",
            app.message
        );
        assert!(app.refused && app.ed.prompt().is_some());
        keys(&mut app, "esc c-k w m i d enter");
        assert_eq!(app.message, "Wrote 3 headlines to mid.otl");
        assert_eq!(
            texts(&read("mid.otl")),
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
        assert_eq!(app.message, "Wrote 2 headlines to blk.otl");
        assert_eq!(texts(&read("blk.otl")), ["0 C deep", "1 D deepest"]);
        keys(&mut app, "c-k l down c-k l c-k w o n e enter");
        assert_eq!(app.message, "Wrote 1 headline to one.otl");
        assert_eq!(texts(&read("one.otl")), ["0 D deepest"]);

        // A file that is elsewhere is named with its folder, and `~/` is
        // the home folder, in the name given and in what is said.
        let home = crate::support::scratch("export-home");
        app.home = home.to_string_lossy().to_string();
        keys(&mut app, "c-k w ~ / f a r enter");
        assert_eq!(app.message, "Wrote 1 headline to ~/far.otl");
        let far = fs::read(home.join("far.otl")).unwrap();
        assert_eq!(texts(&far), ["0 D deepest"]);

        // The outline's own file is as it was.
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
    }

    /// A paste has its characters that an .otl file cannot hold made plain,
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
            "Not pasted: an .otl file cannot hold the character \u{2028}"
        );
        assert!(app.refused);
        app.plainer = Box::new(|_| None);
        app.paste("5\u{20ac}");
        assert_eq!(
            app.message,
            "Not pasted: an .otl file cannot hold the character \u{20ac}"
        );
        assert!(app.refused && app.ed.headlines()[0] == before);
        // Standalone addresses are encoded before placement.
        app.paste("https://ex.org/\u{160}");
        let text = String::from_utf8_lossy(&app.ed.current().unwrap().text);
        assert!(text.contains("https://ex.org/%C5%A0"), "{text:?}");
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
            rows[0].starts_with("═ T.otl ═ ● ═ Pasted 3 lines into the note ═"),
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
        // A line too long for the headline, when its room is nearly gone.
        let long = "x".repeat(MAX_HEADLINE_CHARS - 7);
        app.paste(&long);
        let headline = format!("Title{long}");
        assert_eq!(app.ed.current().unwrap().text, headline.as_bytes());
        app.paste(&"word ".repeat(60));
        assert_eq!(
            app.message,
            "Too long for the headline: pasted 5 lines into its note"
        );
        assert!(!app.refused);
        // What cannot go in.
        let note = app.ed.current().unwrap().note.clone();
        for (text, said) in [
            ("a€", "Not pasted: an .otl file cannot hold the character €"),
            (
                "a\u{1b}[0m",
                "Not pasted: an .otl file cannot hold the character U+001B",
            ),
            (
                &"w".repeat(MAX_HEADLINE_CHARS + 1)[..],
                "Not pasted: a note holds 131071 bytes",
            ),
            (
                &"words and words\n".repeat(10_000)[..],
                "Not pasted: a note holds 131071 bytes",
            ),
        ] {
            app.paste(text);
            assert_eq!(app.message, said);
            assert!(app.refused);
        }
        assert_eq!(app.ed.current().unwrap().text, headline.as_bytes());
        assert_eq!(app.ed.current().unwrap().note, note);
        // Beyond what SKPlus's Notepad holds, it says so with the rest.
        app.paste(&"words and words\n".repeat(500));
        assert_eq!(
            app.message,
            "Pasted 500 lines into the note (over 8192 bytes: SKPlus would cut it there)"
        );
        // While the list of keys is up, or a question is open, a paste does nothing.
        let before = app.ed.to_otl().unwrap();
        keys(&mut app, "f1");
        app.paste("zzz");
        assert_eq!(app.help, Some(0));
        keys(&mut app, "x c-k q");
        assert!(matches!(app.asking, Some(Asking::Abandon)));
        app.paste("y");
        assert!(matches!(app.asking, Some(Asking::Abandon)));
        assert!(!app.leaving);
        assert_eq!(app.ed.to_otl().unwrap(), before);
        // With a note's window open it goes in at the cursor, and shows.
        keys(&mut app, "n f9");
        app.paste("in the note\n");
        assert_eq!(app.message, "");
        assert!(draw(&mut app, 80, 6).rows[1].starts_with("in the note"));
    }

    /// The URLs a test's app was asked to open, in place of the desktop.
    pub(super) fn opened(app: &mut App) -> std::rc::Rc<std::cell::RefCell<Vec<String>>> {
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let list = opened.clone();
        app.opener = Box::new(move |url| {
            list.borrow_mut().push(url.to_str().unwrap().to_owned());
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
            row.contains("═ An .otl file cannot hold the character €   ═"),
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
            "═ T.otl ═ Replace (Y/N/A/Q)?   ═════════════════════════════════"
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
        let said = "═ T.otl ═ ● ═ Replaced in 1 place ═";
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
        assert_eq!(
            rows[1..6],
            [
                "  Ignore Case           YES",
                "  Global Search         YES",
                "  Include Notes         YES",
                "  Whole Words Only      NO",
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
        let Drawn { rows, cursor, .. } = draw(&mut app, 70, 4);
        assert_eq!(
            rows[1..],
            [
                "  Global Search         YES",
                "  Include Notes         YES",
                "  Whole Words Only      YES",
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

        // A replacement can grow a note line past 248 characters.
        keys(&mut app, "esc c-pgdn f9");
        let line = "x".repeat(248);
        app.paste(&line);
        keys(&mut app, "esc c-q a x x x enter z z z z enter");
        assert!(draw(&mut app, 64, 8).rows[0].contains("Replace (Y/N/A/Q)?"));
        keys(&mut app, "y");
        assert!(draw(&mut app, 64, 8).rows[0].contains("Replace (Y/N/A/Q)?"));
        keys(&mut app, "q");
        let rows = draw(&mut app, 100, 8).rows;
        assert!(rows[0].contains("Replaced in 1 place"), "{}", rows[0]);
        assert!(!app.refused);
        let note = app.ed.current().and_then(|h| h.note.clone());
        let expected = format!("zzzz{}", "x".repeat(245));
        assert_eq!(note.as_deref(), Some(expected.as_bytes()));

        // Turning off Include Notes excludes note text.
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

    /// URLs and local paths in headlines are underlined as in notes, on the
    /// current headline's bar and on a dimmed done headline too.
    #[test]
    fn urls_and_paths_in_headlines_are_underlined_like_notes() {
        let (mut app, _scratch) = app("headline-links");
        let url = "https://a.example/x";
        keys(&mut app, "end space");
        app.paste(&format!("see {url}."));
        keys(&mut app, "down end space");
        app.paste("file:///tmp/a.b and ~/notes/a.txt.");

        let spans = |row: &str, words: &[&str]| -> Vec<u16> {
            let mut xs = Vec::new();
            for word in words {
                let at = row
                    .find(word)
                    .unwrap_or_else(|| panic!("{word:?} in {row:?}"))
                    as u16;
                xs.extend(at..at + word.len() as u16);
            }
            xs
        };
        // On the current headline's bar, with and without terminal colors.
        let mid = ["file:///tmp/a.b", "~/notes/a.txt"];
        for colors in [Some(DARK), None] {
            app.look = Look::new(colors);
            let (buffer, _) = cells(&mut app, 90, 9);
            let drawn = draw(&mut app, 90, 9);
            let mid_want = spans(&drawn.rows[2], &mid);
            let want: Vec<(u16, u16)> = mid_want.iter().map(|&x| (x, 2)).collect();
            let underlined =
                where_cells(&buffer, |cell| cell.modifier.contains(Modifier::UNDERLINED));
            let on_this_row: Vec<(u16, u16)> =
                underlined.into_iter().filter(|&(_, y)| y == 2).collect();
            assert_eq!(on_this_row, want);
            for &x in &mid_want {
                let cell = &buffer[(x, 2)];
                match colors {
                    Some(_) => {
                        assert_eq!(cell.bg, between(DARK.background, DARK.text, BAR_STRENGTH))
                    }
                    None => assert!(cell.modifier.contains(Modifier::REVERSED)),
                }
            }
        }

        // Off the bar they match the same URL in an open note.
        keys(&mut app, "down");
        app.look = Look::new(Some(DARK));
        let (buffer, _) = cells(&mut app, 90, 9);
        let drawn = draw(&mut app, 90, 9);
        let top_want = spans(&drawn.rows[1], &[url]);
        let mid_want = spans(&drawn.rows[2], &mid);
        let mut want: Vec<(u16, u16)> = top_want.iter().map(|&x| (x, 1)).collect();
        want.extend(mid_want.iter().map(|&x| (x, 2)));
        assert_eq!(
            where_cells(&buffer, |cell| cell.modifier.contains(Modifier::UNDERLINED)),
            want
        );
        let headline_mod = buffer[(top_want[0], 1)].modifier;
        keys(&mut app, "f9");
        app.paste(&format!("{url} file:///tmp/a.b ~/notes/a.txt."));
        keys(&mut app, "esc f9");
        let (note, _) = cells(&mut app, 90, 9);
        let note_row = draw(&mut app, 90, 9).rows[1].clone();
        let note_want = spans(&note_row, &[url, "file:///tmp/a.b", "~/notes/a.txt"]);
        assert_eq!(
            where_cells(&note, |cell| cell.modifier.contains(Modifier::UNDERLINED)),
            note_want.iter().map(|&x| (x, 1)).collect::<Vec<_>>()
        );
        assert!(note_want
            .iter()
            .all(|&x| note[(x, 1)].modifier == headline_mod));

        // Abandoned to the last place, and done, the URL keeps its underline.
        keys(&mut app, "esc up a-x up");
        app.look = Look::new(None);
        assert!(app.ed.window()[1].dimmed);
        let (buffer, _) = cells(&mut app, 90, 9);
        let drawn = draw(&mut app, 90, 9);
        for word in mid {
            let at = drawn.rows[2]
                .find(word)
                .unwrap_or_else(|| panic!("{word:?} in {:?}", drawn.rows[2]))
                as u16;
            for x in at..at + word.len() as u16 {
                let cell = &buffer[(x, 2)];
                assert!(cell.modifier.contains(Modifier::UNDERLINED));
                assert!(!cell.modifier.contains(Modifier::DIM));
            }
        }
    }

    /// Search Replace skips a link target, and a URL's underline yields to a
    /// selection.
    #[test]
    fn search_replace_skips_a_url_while_a_selection_yields_its_underline() {
        let (mut app, _scratch) = app("url-asked");
        let url = "https://a.example/x";
        keys(&mut app, "end space");
        app.paste(url);
        app.look = Look::new(Some(DARK));
        let row = draw(&mut app, 64, 6).rows[1].clone();
        let at = row.find(url).unwrap() as u16;
        let span = at..at + url.len() as u16;

        // Search Replace leaves link targets alone, so it finds nothing here.
        keys(&mut app, "c-q a h t t p s enter z enter");
        assert!(draw(&mut app, 64, 6).rows[0].contains("Search string not found"));
        assert_eq!(
            app.ed.current().unwrap().text,
            format!("A top {url}").as_bytes()
        );
        let (buffer, _) = cells(&mut app, 64, 6);
        for x in span.clone() {
            let cell = &buffer[(x, 1)];
            assert!(cell.modifier.contains(Modifier::UNDERLINED));
        }
        keys(&mut app, "x home");
        let asked = at..at + 5;
        let moves = format!("{}kp-center {}", "right ".repeat(6), "right ".repeat(5));
        keys(&mut app, &moves);
        let (buffer, _) = cells(&mut app, 64, 6);
        for x in asked.clone() {
            let cell = &buffer[(x, 1)];
            assert!(cell.modifier.contains(Modifier::REVERSED));
            assert!(!cell.modifier.contains(Modifier::UNDERLINED));
        }
        keys(&mut app, "esc");
    }

    /// A URL's underline survives the marked-block band and sits alongside
    /// time tags, WikiWord links and the target headline's first word.
    #[test]
    fn a_url_underline_composes_with_the_block_tag_and_wikiword_styles() {
        let (mut app, _scratch) = app("url-compose");
        let url = "https://a.example/x";
        // The first headline begins with a WikiWord; the second holds that
        // link, the URL, a tag and an undefined WikiWord; the cursor sits in
        // the link on the third, which leaves the second off the bar.
        keys(&mut app, "O t L space down end space");
        app.paste(&format!("OtL {url} @bh NewWord"));
        keys(&mut app, "down end space O t L up f7 down f8");
        assert_eq!(app.ed.headlines()[0].text, b"OtL A top");
        assert_eq!(
            app.ed.headlines()[1].text,
            format!("B mid OtL {url} @bh NewWord").into_bytes()
        );
        assert_eq!(app.ed.headlines()[2].text, b"C deep OtL");
        assert!(app.ed.window()[1].in_block && !app.ed.window()[1].current);
        assert!(app.ed.window()[2].in_block && app.ed.window()[2].current);

        app.look = Look::new(Some(DARK));
        let (band, bar_in_block) = block_bands(DARK);
        let amber = app.look.wiki.fg.expect("a WikiWord has a color");
        let Drawn { rows, .. } = draw(&mut app, 90, 9);
        let (buffer, _) = cells(&mut app, 90, 9);
        let span = |y: u16, word: &str| -> Vec<u16> {
            let row = &rows[y as usize];
            let at = row
                .find(word)
                .unwrap_or_else(|| panic!("{word:?} in {row:?}")) as u16;
            (at..at + word.len() as u16).collect()
        };
        // Outline row 1 (screen row 2) is in the marked block, off the bar.
        for &x in &span(2, url) {
            let cell = &buffer[(x, 2)];
            assert!(cell.modifier.contains(Modifier::UNDERLINED), "{cell:?}");
            assert_eq!(cell.bg, band);
            assert_eq!(cell.fg, Color::Reset);
        }
        // The tag keeps its cyan on the block's band and is not underlined.
        for &x in &span(2, "@bh") {
            let cell = &buffer[(x, 2)];
            assert_eq!(cell.fg, Color::Cyan);
            assert_eq!(cell.bg, band);
            assert!(!cell.modifier.contains(Modifier::UNDERLINED));
        }
        // A defined WikiWord link is amber on the band; an undefined one
        // keeps its amber underline, not the URL's plain one.
        for &x in &span(2, "OtL") {
            let cell = &buffer[(x, 2)];
            assert_eq!(cell.fg, amber);
            assert_eq!(cell.bg, band);
            assert!(!cell.modifier.contains(Modifier::UNDERLINED));
        }
        for &x in &span(2, "NewWord") {
            let cell = &buffer[(x, 2)];
            assert_eq!(cell.fg, Color::Reset);
            assert_eq!(cell.bg, band);
            assert!(cell.modifier.contains(Modifier::UNDERLINED));
            assert_eq!(cell.underline_color, amber);
        }
        // The cursor is in the defined link on the current block row; its
        // link and the target headline's first word still have their styles.
        for &x in &span(3, "OtL") {
            let cell = &buffer[(x, 3)];
            assert_eq!(cell.fg, amber);
            assert_eq!(cell.bg, bar_in_block);
            assert!(!cell.modifier.contains(Modifier::UNDERLINED));
        }
        for &x in &span(1, "OtL") {
            let cell = &buffer[(x, 1)];
            assert_eq!(cell.fg, amber);
            assert!(cell.modifier.contains(Modifier::REVERSED));
            assert!(!cell.modifier.contains(Modifier::UNDERLINED));
        }
    }

    #[test]
    fn f2_uses_the_note_for_prose_but_arg_f2_names_a_target() {
        let (mut app, _scratch) = app("open-prose");
        let opened = opened(&mut app);
        note_url(&mut app, "https://example.org");
        keys(&mut app, "home f2");
        assert_eq!(*opened.borrow(), ["https://example.org"]);
        keys(&mut app, "f10 f2");
        assert_eq!(app.message, "No such file: A");
        assert!(!app.ed.argument_active());
        keys(&mut app, "end f10 f2");
        assert!(app.refused && app.message.contains("expected a URL"));
        assert_eq!(*opened.borrow(), ["https://example.org"]);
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
        assert!(matches!(app.asking, Some(Asking::MakeHeadline(_))));
        keys(&mut app, "n");
        note_url(&mut app, "https://note.example");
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
        note_url(&mut app, "https://other.example");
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
    fn a_labeled_link_opens_from_label_or_url_and_shows_its_compact_form() {
        let (mut app, _scratch) = app("links-label");
        let opened = opened(&mut app);
        let target = "https://www.example.com/2024/03/interesting-article";
        let syntax = format!("[My page] {target}");
        keys(&mut app, "end");
        app.paste(&format!(" {syntax}"));
        // The cursor is just behind the label; the URL is hidden.
        keys(&mut app, "left");
        let drawn = draw(&mut app, 100, 6);
        assert!(drawn.rows[0].contains("example.com · interesting article"));
        let row = &drawn.rows[1];
        let label_at = row.find("[My page]").expect("label");
        assert!(!row.contains(target), "{row}");
        let (buffer, _) = cells(&mut app, 100, 6);
        for x in label_at..label_at + "[My page]".len() {
            assert!(
                buffer[(x as u16, 1)]
                    .modifier
                    .contains(Modifier::UNDERLINED),
                "label column {x}"
            );
        }
        // F2 on the label opens the target.
        keys(&mut app, "f2");
        assert_eq!(*opened.borrow(), [target]);
        keys(&mut app, "home");
        for _ in 0.."A top ".len() {
            keys(&mut app, "right");
        }
        keys(&mut app, "f2");
        assert_eq!(*opened.borrow(), [target, target]);

        // In a note too, with the compact form on the status line.
        keys(&mut app, "f9");
        app.paste("[My page] https://a.example/x");
        keys(&mut app, "left");
        let drawn = draw(&mut app, 100, 6);
        assert!(drawn.rows[0].contains("a.example · x"));
        let label_at = drawn.rows[1].find("[My page]").expect("note label");
        assert!(!drawn.rows[1].contains("https://a.example/x"));
        let (buffer, _) = cells(&mut app, 100, 6);
        for x in label_at..label_at + "[My page]".len() {
            assert!(
                buffer[(x as u16, 1)]
                    .modifier
                    .contains(Modifier::UNDERLINED),
                "note label column {x}"
            );
        }
        keys(&mut app, "home f2");
        assert_eq!(*opened.borrow(), [target, target, "https://a.example/x"]);
    }

    #[test]
    fn f2_prefers_one_headline_link_over_the_notes_links() {
        let (mut app, _scratch) = app("f2-headline-link");
        let opened = opened(&mut app);
        keys(&mut app, "end space");
        app.paste("https://head.example/one");
        keys(&mut app, "f9");
        app.paste("https://note.example/a\nhttps://note.example/b");
        keys(&mut app, "esc");
        assert_eq!(
            app.ed.urls(),
            ["https://note.example/a", "https://note.example/b"]
        );
        keys(&mut app, "home f2");
        assert_eq!(*opened.borrow(), ["https://head.example/one"]);
        assert!(app.choices.is_none());
        assert!(!app.refused);
    }

    #[test]
    fn f2_lists_multiple_headline_links_before_the_notes_links() {
        let (mut app, _scratch) = app("f2-headline-links");
        let opened = opened(&mut app);
        keys(&mut app, "end space");
        app.paste("https://head.example/a");
        keys(&mut app, "space");
        app.paste("https://head.example/b");
        note_url(&mut app, "https://note.example/only");
        keys(&mut app, "home f2");
        assert!(opened.borrow().is_empty());
        assert!(!app.refused);
        let (items, _) = app.choices.as_ref().expect("a picker");
        let listed: Vec<&str> = items
            .iter()
            .map(|item| match item {
                Listed::Url(url) => url.as_str(),
                other => panic!("unexpected choice: {other:?}"),
            })
            .collect();
        assert_eq!(listed, ["https://head.example/a", "https://head.example/b"]);
        assert_eq!(draw(&mut app, 70, 6).rows[1], "  https://head.example/a");
    }

    #[test]
    fn f2_ignores_headline_links_while_a_note_window_is_open() {
        let (mut app, _scratch) = app("f2-open-note-no-link");
        let opened = opened(&mut app);
        keys(&mut app, "end space");
        app.paste("https://head.example/one");
        keys(&mut app, "f9 f2");
        assert_eq!(app.message, "No link or file here");
        assert!(app.refused);
        assert!(app.ed.note().is_some());
        assert!(opened.borrow().is_empty());
        assert!(app.choices.is_none() && app.asking.is_none());
    }

    #[test]
    fn f2_opens_the_note_link_while_a_note_window_is_open() {
        let (mut app, _scratch) = app("f2-open-note-one-link");
        let opened = opened(&mut app);
        keys(&mut app, "end space");
        app.paste("https://head.example/one");
        keys(&mut app, "f9");
        app.paste("see https://note.example/only");
        keys(&mut app, "home f2");
        assert_eq!(*opened.borrow(), ["https://note.example/only"]);
        assert!(app.ed.note().is_some());
        assert!(!app.refused);
        assert!(app.choices.is_none());
    }

    #[test]
    fn f2_lists_multiple_note_links_while_a_note_window_is_open() {
        let (mut app, _scratch) = app("f2-open-note-links");
        let opened = opened(&mut app);
        keys(&mut app, "end space");
        app.paste("https://head.example/one");
        keys(&mut app, "f9");
        app.paste("see https://note.example/a\nand https://note.example/b\nend");
        keys(&mut app, "home f2");
        assert!(opened.borrow().is_empty());
        assert!(app.ed.note().is_some());
        let (items, _) = app.choices.as_ref().expect("a picker");
        let listed: Vec<&str> = items
            .iter()
            .map(|item| match item {
                Listed::Url(url) => url.as_str(),
                _ => panic!("unexpected choice"),
            })
            .collect();
        assert_eq!(listed, ["https://note.example/a", "https://note.example/b"]);
    }

    #[test]
    fn f2_opens_a_duplicated_headline_link_once() {
        let (mut app, _scratch) = app("f2-duplicate-headline-link");
        let opened = opened(&mut app);
        keys(&mut app, "end space");
        app.paste("https://dup.example/x https://dup.example/x");
        keys(&mut app, "home f2");
        assert_eq!(*opened.borrow(), ["https://dup.example/x"]);
        assert!(app.choices.is_none());
        assert!(!app.refused);
    }

    #[test]
    fn alt_j_is_unassigned_in_both_views_even_with_an_argument() {
        let (mut app, _scratch) = app("no-alt-u");
        note_url(&mut app, "https://example.org");
        for view in ["", "f9"] {
            keys(&mut app, view);
            keys(&mut app, "a-t a-j");
            assert_eq!(app.message, "a-j  unassigned");
            keys(&mut app, "a-j");
            assert!(app.message.contains("not a command"));
            keys(&mut app, "f10 x a-j");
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
        assert_eq!(app.message, "Sent to opener https://a.example/x");
        assert!(!app.refused);
        keys(&mut app, "esc f2");
        assert_eq!(
            *opened.borrow(),
            ["https://a.example/x", "https://a.example/x"]
        );
        assert!(draw(&mut app, 70, 6).rows[0].contains("═ Sent to opener https://a.example/x ═"));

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
        assert_eq!(app.message, "Sent to opener http://b.example/y");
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
    fn unexpandable_dates_stop_all_save_intents() {
        for (i, save) in ["c-k d", "f10 f10 f10 f2", "c-4", "c-o enter", "c-k w"]
            .into_iter()
            .enumerate()
        {
            let (mut app, scratch) = app(&format!("save-date-{i}"));
            fs::write(scratch.dir.join("other.otl"), OUTLINE).unwrap();
            keys(&mut app, "end");
            app.paste(&format!("{} @wed", "x".repeat(MAX_HEADLINE_CHARS - 12)));
            keys(&mut app, save);
            assert!(
                app.refused && app.message.contains("No room for the date"),
                "{save} {}",
                app.message
            );
            assert!(app.ed.prompt().is_none(), "{save} left a pending prompt");
            assert!(app.ed.changed() && !app.leaving && app.name == "T.otl");
            assert_eq!(fs::read(scratch.path.clone()).unwrap(), OUTLINE);
        }
    }

    #[test]
    fn a_date_warning_during_a_modal_command_cannot_block_a_later_save() {
        let (mut app, scratch) = app("wiki-date");
        keys(&mut app, "end");
        app.paste(&format!("{} @wed", "x".repeat(MAX_HEADLINE_CHARS - 12)));
        keys(&mut app, "f10 U n i q u e W i k i f2 y");
        assert_eq!(app.ed.headlines().last().unwrap().text, b"UniqueWiki");
        assert!(
            app.message.contains("No room for the date"),
            "{}",
            app.message
        );
        keys(&mut app, "c-4");
        assert!(app.leaving, "{}", app.message);
        assert_eq!(
            fs::read(scratch.path.clone()).unwrap(),
            app.ed.to_otl().unwrap()
        );
    }

    #[test]
    fn a_paste_that_changes_an_unexpandable_word_does_not_block_the_next_save() {
        let (mut app, _scratch) = app("changed-date");
        keys(&mut app, "end");
        app.paste(&format!("{} @wed", "x".repeat(MAX_HEADLINE_CHARS - 12)));
        app.paste("q");
        assert!(app.message.contains("No room for the date"));
        assert!(app.ed.headlines()[0].text.ends_with(b" @wedq"));
        keys(&mut app, "c-4");
        assert!(app.leaving);
    }

    #[test]
    fn a_date_without_room_is_said_on_the_status_line() {
        let (mut app, _scratch) = app("tag-room");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        keys(&mut app, "end");
        app.paste(&"x".repeat(MAX_HEADLINE_CHARS - 12));
        assert_eq!(app.ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS - 7);
        // The mark that says done has no room either.
        keys(&mut app, "a-x");
        assert_eq!(
            app.message,
            format!("A headline holds {MAX_HEADLINE_CHARS} characters")
        );
        assert!(app.refused);
        keys(&mut app, "space @ w e d");
        assert_eq!(app.message, "");
        keys(&mut app, "space");
        assert_eq!(
            app.message,
            format!("No room for the date: a headline holds {MAX_HEADLINE_CHARS} characters")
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
        assert!(status(&mut app).starts_with("═ T.otl ═ ● ═══"));
        keys(&mut app, "left left");
        let said = format!("deadline {}: 1d away", day_named(86_400));
        let whole = format!("═ T.otl ═ ● ═ {said} ═══");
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
            log_line(
                &event,
                Key::parse(key),
                Some(&app.ed),
                &app.message,
                (app.now)(),
            )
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
        app.paste("café");
        assert!(line(&app, Event::Paste("café".into()), "none").contains("café|"));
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
    fn done_dims_only_ordinary_text_without_hiding_or_changing_the_branch() {
        let (mut app, _scratch) = app("dim-done");
        keys(&mut app, "down end");
        app.paste(" NewLink @!");
        keys(&mut app, "c-kp- up");
        let closed = app.ed.to_otl().unwrap();
        for (colors, dim) in [
            (Some(DARK), Color::Rgb(0x74, 0x74, 0x74)),
            (Some(LIGHT), Color::Rgb(0x9a, 0xa6, 0xa5)),
            (None, Color::Reset),
        ] {
            app.look = Look::new(colors);
            let (buffer, _) = cells(&mut app, 50, 10);
            let line = &app.ed.window()[1];
            assert!(line.dimmed);
            let at = |x| &buffer[(x, 2)];
            assert_eq!(at(3).fg, Color::Cyan); // closed mark
            assert_eq!(at(5).symbol(), "B");
            assert_eq!(at(5).fg, dim);
            assert_eq!(at(5).modifier.contains(Modifier::DIM), colors.is_none());
            assert!(at(11).modifier.contains(Modifier::UNDERLINED));
            assert!(!at(11).modifier.contains(Modifier::DIM));
            assert_eq!(at(19).fg, Color::Cyan);
            assert!(!at(19).modifier.contains(Modifier::DIM));
            assert_eq!(app.ed.to_otl().unwrap(), closed);
        }
        keys(&mut app, "down c-kp+");
        assert!(!app.ed.window()[1].dimmed);
        keys(&mut app, "down");
        let rows = app.ed.window();
        assert!(rows[1].dimmed);
        assert!(rows[2].text.contains("C deep"));
        assert!(!rows[2].dimmed && !rows[3].dimmed);
        // The tag is off-screen, but the headline still counts as done.
        keys(&mut app, "home");
        app.ed.set_size(10, 12);
        assert!(app.ed.window()[1].tags.is_empty());
        assert!(app.ed.window()[1].dimmed);
    }

    #[test]
    fn done_contrast_keeps_tags_that_overdue_does_not_judge_legible() {
        let (mut app, _scratch) = app("dim-overdue");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        keys(&mut app, "end");
        app.paste(" @<200101");
        keys(&mut app, "down end");
        app.paste(" @bh @!");
        keys(&mut app, "up a-f o");
        assert_eq!(app.ed.hoisted_by(), Some(Filter::Overdue));
        app.look = Look::new(None);
        let (buffer, _) = cells(&mut app, 60, 10);
        let at = |x| &buffer[(x, 2)];
        assert_eq!(at(5).symbol(), "B");
        assert!(at(5).modifier.contains(Modifier::DIM));
        assert_eq!(at(11).symbol(), "@");
        assert!(!at(11).modifier.contains(Modifier::DIM));
    }

    #[test]
    fn done_contrast_tracks_edits_and_the_active_filter() {
        let (mut app, _scratch) = app("dim-filter");
        app.now = || std::time::UNIX_EPOCH + Duration::from_secs(1_784_517_945);
        keys(&mut app, "down a-x up");
        assert!(app.ed.window()[1].dimmed);
        keys(&mut app, "a-bksp up");
        assert!(!app.ed.window()[1].dimmed);
        keys(&mut app, "as-bksp up");
        assert!(app.ed.window()[1].dimmed);
        keys(&mut app, "a-f d a-[ down");
        assert!(app.ed.window()[0].text.contains("B mid"));
        assert!(!app.ed.window()[0].current && !app.ed.window()[0].dimmed);
        keys(&mut app, "a-] a-]");
        assert!(app.ed.window()[1].dimmed);
        keys(&mut app, "up a-x end");
        app.paste(" @!bogus");
        keys(&mut app, "f9");
        app.paste("@!");
        keys(&mut app, "esc up");
        assert!(!app.ed.window()[1].dimmed);
    }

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
        assert!(draw(&mut app, 70, 8).rows[0].starts_with("═ T.otl ═"));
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
            rows[0].starts_with("═ T.otl ═ ▲ Today: 1 part, under A top ═ ● ═══"),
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
            rows[0].starts_with("═ T.otl ═ ▲ Done this week: 1 part, under A top ═ ● ═══"),
            "{}",
            rows[0]
        );
        assert_eq!(colored(&mut app, Color::Green), cols(17, 25, 1));
        assert!(colored(&mut app, Color::Red).is_empty());
        assert!(colored(&mut app, Color::Cyan).is_empty());
        // In a window without room for it, what the part is under gives way.
        let rows = draw(&mut app, 46, 8).rows;
        assert!(
            rows[0].starts_with("═ T.otl ═ ▲ Done this week: 1 part ═ ● ═══"),
            "{}",
            rows[0]
        );
        // Overdue takes that view's place. Its part is from the top level,
        // and so is under nothing.
        keys(&mut app, "a-f o");
        let rows = draw(&mut app, 70, 8).rows;
        assert!(
            rows[0].starts_with("═ T.otl ═ ▲ Overdue: 1 part ═ ● ═══"),
            "{}",
            rows[0]
        );
        assert_eq!(rows[1..3], ["   F open leaf @20200101", ""]);
        assert_eq!(colored(&mut app, Color::Green), cols(15, 24, 1));
        // One a-] leaves, to the whole outline.
        keys(&mut app, "a-]");
        assert!(app.ed.hoisted().is_none());
        assert!(draw(&mut app, 70, 8).rows[0].starts_with("═ T.otl ═ ● ═══"));
    }

    /// The block's view says what the cursor's part is under too.
    #[test]
    fn the_status_line_says_what_the_cursor_s_part_is_under() {
        let (mut app, _scratch) = app("hoist-under");
        // "C deep" with what is under it, and the outline's last headline.
        keys(&mut app, "down down c-k l c-pgdn c-k l c-k [");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(
            rows[0].starts_with("═ T.otl ═ ▲ the block: 2 parts ═══"),
            "{}",
            rows[0]
        );
        keys(&mut app, "up");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(
            rows[0].starts_with("═ T.otl ═ ▲ the block: 2 parts, under B mid ═══"),
            "{}",
            rows[0]
        );
        let rows = draw(&mut app, 40, 12).rows;
        assert!(
            rows[0].starts_with("═ T.otl ═ ▲ the block: 2 parts ═══"),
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
        assert!(draw(&mut app, 20, 3).rows[1].contains("B mid"));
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
        let mut old = App::new(bytes.as_deref(), file).unwrap();
        keys(&mut old, "a-m");
        assert!(old.refused && old.choices.is_none() && !old.ed.changed());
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
        let mut old = App::new(bytes.as_deref(), file).unwrap();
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
            "~/T.otl\nfile://{dir}/my%20file.txt\nsee {dir}/gone.txt.\n{dir}"
        ));
        // In the note they are underlined, and the headline has the link's mark.
        let underlined = |cell: &Cell| cell.modifier.contains(Modifier::UNDERLINED);
        let links = where_cells(&cells(&mut app, 100, 6).0, underlined);
        assert_eq!(links.iter().filter(|at| at.1 == 1).count(), "~/T.otl".len());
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
                "  ~/T.otl".to_string(),
                format!("  file://{dir}/my%20file.txt"),
                format!("  {dir}/gone.txt"),
                format!("  {dir}"),
            ]
        );
        // A path goes to the desktop whole, with the home folder for its ~.
        keys(&mut app, "enter");
        assert_eq!(app.message, "Sent to opener ~/T.otl");
        assert_eq!(*opened.borrow(), [format!("{dir}/T.otl")]);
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

    /// A missing path whose final component contains a shell wildcard (`*`,
    /// `?`, or `[...]`) opens its parent directory; literal paths,
    /// intermediate wildcards, and an unmatched `[` are unchanged.
    #[test]
    fn f2_opens_the_parent_of_a_wildcard_leaf() {
        let (mut app, scratch) = app("open-wildcard");
        let opened = opened(&mut app);
        let dir = scratch.dir.to_str().unwrap().to_string();
        app.home = dir.clone();
        let sub = scratch.dir.join("sub");
        let spaced = scratch.dir.join("my dir");
        fs::create_dir(&sub).unwrap();
        fs::create_dir(&spaced).unwrap();
        let sub_text = sub.to_str().unwrap().to_string();
        let spaced_text = spaced.to_str().unwrap().to_string();

        // An absolute path: parent handed over, original text in the status.
        let wildcard = format!("{dir}/*");
        app.open(&wildcard);
        assert_eq!(opened.borrow().last().unwrap(), &dir);
        assert_eq!(app.message, format!("Sent to opener {wildcard}"));
        assert!(!app.refused);
        // A home folder path: the status keeps the `~/` as written.
        app.open("~/sub/*");
        assert_eq!(opened.borrow().last().unwrap(), &sub_text);
        assert_eq!(app.message, "Sent to opener ~/sub/*");
        // `?` and a bracket expression are shell wildcards too.
        for leaf in ["file?.txt", "[12].txt"] {
            let target = format!("{dir}/{leaf}");
            app.open(&target);
            assert_eq!(opened.borrow().last().unwrap(), &dir);
            assert_eq!(app.message, format!("Sent to opener {target}"));
            assert!(!app.refused);
        }
        app.follow(Some("sub/[12].txt"));
        assert_eq!(opened.borrow().last().unwrap(), &sub_text);
        assert_eq!(app.message, "Sent to opener sub/[12].txt");
        // A file:// address: handed its resolved parent path with spaces decoded.
        let url = format!("file://{dir}/my%20dir/*");
        app.open(&url);
        assert_eq!(opened.borrow().last().unwrap(), &spaced_text);
        assert_eq!(app.message, format!("Sent to opener {url}"));
        // A relative target through Arg and through F2 under the cursor.
        app.follow(Some("sub/*"));
        assert_eq!(opened.borrow().last().unwrap(), &sub_text);
        assert_eq!(app.message, "Sent to opener sub/*");
        app.paste("sub/* ");
        keys(&mut app, "home right f2");
        assert_eq!(opened.borrow().last().unwrap(), &sub_text);
        assert_eq!(app.message, "Sent to opener sub/*");

        // No opener runs when there is no parent directory, the parent is a
        // regular file, or only an intermediate component is a wildcard.
        let before = opened.borrow().len();
        fs::write(scratch.dir.join("plain"), "x").unwrap();
        for target in [
            format!("{dir}/missing/*"),
            format!("{dir}/plain/*"),
            format!("{dir}/*/child"),
            format!("{dir}/*/*"),
            format!("{dir}/[12.txt"),
            format!("{dir}/gone.txt"),
        ] {
            app.open(&target);
            assert_eq!(app.message, format!("No such file: {target}"));
            assert!(app.refused);
        }
        app.follow(Some("missing/*"));
        assert_eq!(app.message, "No such file: missing/*");
        assert!(app.refused);
        app.follow(Some("plain/*"));
        assert_eq!(app.message, "No such file: plain/*");
        assert!(app.refused);
        assert_eq!(opened.borrow().len(), before);

        // A literal file or folder whose name contains `*` still opens as it is.
        let star_file = scratch.dir.join("star*file");
        fs::write(&star_file, "x").unwrap();
        let star_dir = scratch.dir.join("*");
        fs::create_dir(&star_dir).unwrap();
        for path in [&star_file, &star_dir] {
            let text = path.to_str().unwrap().to_string();
            app.open(&text);
            assert_eq!(opened.borrow().last().unwrap(), &text);
            assert_eq!(app.message, format!("Sent to opener {text}"));
        }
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
        assert!(matches!(app.asking, Some(Asking::Abandon)));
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
        keys(&mut app, "O t L space down end space O t L");
        assert_eq!(app.ed.headlines()[0].text, b"OtL A top");
        assert_eq!(app.ed.headlines()[1].text, b"B mid OtL");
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
        note_url(&mut app, "https://a.example/x");
        keys(&mut app, "f2");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        assert!(opened.borrow().is_empty() && app.message.is_empty());
        // Back, and with the cursor off the word, `f2` opens the URL.
        keys(&mut app, "c-q p home f2");
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        assert_eq!(opened.borrow()[..], ["https://a.example/x"]);

        // Several headlines begin with the word: they are listed in the
        // outline's place, and `enter` goes to the chosen one.
        keys(&mut app, "c-pgdn home O t L space c-pgup down end f2");
        assert!(app.choices.is_some());
        let rows = draw(&mut app, 70, 12).rows;
        assert!(
            rows[0].starts_with("═ ● ═ Headlines: up, down; enter goes there, esc goes back ═"),
            "{}",
            rows[0]
        );
        assert_eq!(rows[1..4], ["  OtL A top", "  OtL F open leaf", ""]);
        keys(&mut app, "down enter");
        assert!(app.choices.is_none());
        assert_eq!(app.ed.line_and_level(), Some((7, 1)));

        // No headline begins with the word, and the note has no URL: `f2`
        // asks, and Y makes the headline at the outline's end.
        keys(&mut app, "end space P d F f2");
        assert!(matches!(app.asking, Some(Asking::MakeHeadline(_))));
        let rows = draw(&mut app, 70, 12).rows;
        assert!(
            rows[0].contains("No headline begins with PdF. Make one? (Y/N)"),
            "{}",
            rows[0]
        );
        keys(&mut app, "y");
        assert!(app.asking.is_none());
        assert_eq!(app.ed.headlines().len(), 8);
        assert_eq!(app.ed.headlines()[7].text, b"PdF");
        assert_eq!(app.ed.line_and_level(), Some((8, 1)));
        assert_eq!(app.message, "Made the headline PdF, at the outline's end");
        // N makes none.
        keys(&mut app, "space X y Y f2 n");
        assert!(app.asking.is_none());
        assert_eq!(app.ed.headlines().len(), 8);
        assert_eq!(opened.borrow().len(), 1);
    }

    /// A WikiWord that a headline begins with is drawn in amber, the changed
    /// dot's color. One that no headline begins with has an amber line under
    /// it, and is itself drawn as any text. A terminal that has not told its
    /// colors gives its yellow for both, and another color can be named.
    #[test]
    fn a_wiki_word_is_amber_and_one_without_a_headline_has_an_amber_line() {
        let (mut app, _scratch) = app("wiki-amber");
        keys(&mut app, "O t L space down end space O t L space P d F");
        assert_eq!(app.ed.headlines()[1].text, b"B mid OtL PdF");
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
        keys(&mut app, "f9 a space X y Y space O t L");
        let (buffer, _) = cells(&mut app, 60, 12);
        let lines = where_cells(&buffer, underlined);
        assert_eq!(lines, (2..5).map(|x| (x, 1)).collect::<Vec<_>>());
        assert_eq!(buffer[(2, 1)].underline_color, amber);
        let link = &buffer[(6, 1)];
        assert_eq!((link.fg, underlined(link)), (amber, false));
    }

    /// While the cursor is in a WikiWord that a headline begins with, that
    /// headline's first word is in reverse video in the WikiWords' color: it
    /// is where `f2` would go.
    #[test]
    fn the_headline_that_a_wiki_word_leads_to_is_set_off() {
        let (mut app, _scratch) = app("wiki-target");
        keys(&mut app, "O t L space down end space O t L");
        assert_eq!(app.ed.headlines()[0].text, b"OtL A top");
        assert_eq!(app.ed.headlines()[1].text, b"B mid OtL");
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
        keys(&mut app, "O t L space down end space O t L f2");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        keys(&mut app, "a-left");
        assert_eq!(app.ed.line_and_level(), Some((2, 2)));
        assert_eq!(draw(&mut app, 60, 12).cursor, (14, 2));
        assert!(app.message.is_empty());
        keys(&mut app, "a-right");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        // From a note's window, which opens again on the way back.
        keys(&mut app, "f9 a s k space O t L f2");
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
        assert!(rows[0].starts_with("═ T.otl ═ ▲ B mid ═══"), "{}", rows[0]);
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
            narrow[0].starts_with("═ T.otl ═ Nothing is outside this headline ═"),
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
            rows[0].starts_with("═ T.otl ═ ▲ xB mid ═ Saved ═"),
            "{}",
            rows[0]
        );

        // Left, the outline is whole, and the window is where it was when
        // the headline was hoisted: the headline before it is on the first
        // row again.
        keys(&mut app, "a-]");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(rows[0].starts_with("═ T.otl ═══"), "{}", rows[0]);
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
            rows[0].starts_with("═ T.otl ═ ▲ the block: 2 parts ═══"),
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
        keys(&mut app, "tab");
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
            rows[0].starts_with("═ T.otl ═ ▲ the block: 2 parts ═ Saved ═"),
            "{}",
            rows[0]
        );

        // Left, the outline is whole.
        keys(&mut app, "a-]");
        let rows = draw(&mut app, 60, 12).rows;
        assert!(rows[0].starts_with("═ T.otl ═══"), "{}", rows[0]);
        assert_eq!(rows[1..4], ["   A top", "     B mid", "       C deep"]);
        assert_eq!(rows[7], "   F open leafx");
    }

    #[test]
    fn undo_and_redo_report_empty_history_in_headlines_and_notes() {
        let (mut app, _scratch) = app("note-undo");
        keys(&mut app, "a-bksp");
        assert_eq!(app.message, "Nothing to undo");
        assert!(app.refused && !app.ed.changed());
        keys(&mut app, "as-bksp");
        assert_eq!(app.message, "Nothing to redo");
        assert!(app.refused && !app.ed.changed());
        // SKPlus's own key for it is no command.
        keys(&mut app, "c-q l");
        assert_eq!(app.message, "l is not a command in this version");
        keys(&mut app, "f9 a-bksp");
        assert_eq!(app.message, "Nothing to undo");
        assert!(app.refused && !app.ed.changed());
        keys(&mut app, "x y a-bksp");
        assert_eq!(app.message, "");
        assert!(!app.ed.changed());
        assert_eq!(app.ed.current().unwrap().note, None);
        keys(&mut app, "as-bksp");
        assert_eq!(app.message, "");
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"xy"[..]));
        keys(&mut app, "as-bksp");
        assert_eq!(app.message, "Nothing to redo");
        assert!(app.refused);
        // Undoing the note visit in the outline restores the saved state.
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
        assert_eq!(app.message, "An .otl file cannot hold the character €");
        assert!(!app.ed.changed());
        app.paste(&"x".repeat(MAX_HEADLINE_CHARS - 5));
        keys(&mut app, "x");
        assert_eq!(
            app.message,
            format!("A headline holds {MAX_HEADLINE_CHARS} characters")
        );
        assert_eq!(app.ed.headlines()[0].text.len(), MAX_HEADLINE_CHARS);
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
        let word = "AbA".repeat(MAX_HEADLINE_CHARS / 3 + 1);
        app.paste(&word);
        keys(&mut app, "f2");
        assert!(app.asking.is_none());
        assert!(app.message.contains(&MAX_HEADLINE_CHARS.to_string()));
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
        fs::write(scratch.dir.join("other.otl"), OUTLINE).unwrap();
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
    fn a_startup_directory_without_outlines_is_a_cli_error() {
        let (_app, scratch) = app("startup-empty");
        let dir = scratch.dir.join("empty");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("notes.txt"), b"not an outline").unwrap();
        fs::create_dir(dir.join("folder.otl")).unwrap();
        let err = run(dir.to_str().unwrap(), 2).unwrap_err();
        assert_eq!(err, "No .otl files in this directory");
        assert_eq!(
            fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .len(),
            2
        );
        assert!(!dir.join(".notes.txt.lock").exists());
    }

    #[test]
    fn outline_picker_toggles_order_without_changing_the_selected_file() {
        let (mut app, scratch) = app("outline-order");
        for (name, time) in [
            ("Z.OTL", 400),
            ("middle.OtL", 300),
            ("beta.otl", 200),
            ("alpha.otl", 100),
        ] {
            write_outline_at(&scratch.dir.join(name), time);
        }
        keys(&mut app, "c-o");
        let recent = draw(&mut app, 80, 5);
        assert!(recent.rows[0].contains("newest first  Tab A-Z"));
        assert_eq!(&recent.rows[1..3], ["  beta.otl", "  alpha.otl"]);
        assert_eq!(recent.cursor, (2, 1));
        keys(&mut app, "tab");
        let names = draw(&mut app, 80, 5);
        assert!(names.rows[0].contains("A-Z  Tab newest first"));
        assert_eq!(&names.rows[1..3], ["  alpha.otl", "  beta.otl"]);
        assert_eq!(names.cursor, (2, 2));
        keys(&mut app, "end tab");
        let recent_again = draw(&mut app, 80, 5);
        assert_eq!(recent_again.rows, recent.rows);
        assert_eq!(recent_again.cursor, (2, 1));
        keys(&mut app, "tab esc c-o");
        let reopened = draw(&mut app, 80, 5);
        assert_eq!(reopened.rows, recent.rows);
        assert_eq!(reopened.cursor, (2, 1));
        keys(&mut app, "tab enter");
        assert!(app.name.ends_with("beta.otl"));
    }

    #[test]
    fn outline_picker_reports_a_metadata_error_instead_of_an_empty_list() {
        let (mut app, scratch) = app("outline-picker-metadata");
        std::os::unix::fs::symlink("loop.otl", scratch.dir.join("loop.otl")).unwrap();
        keys(&mut app, "c-o");
        assert!(app.refused && app.choices.is_none());
        assert!(
            app.message.starts_with("Cannot list outlines:"),
            "{}",
            app.message
        );
        assert!(app.message.contains("loop.otl"), "{}", app.message);
    }

    #[test]
    fn outline_picker_excludes_aliases_and_cancel_keeps_the_open_note() {
        let (mut app, scratch) = app("outline-picker");
        keys(&mut app, "c-o");
        assert!(app.refused && app.message.contains("No other"));
        fs::write(scratch.dir.join("x.txt"), OUTLINE).unwrap();
        fs::create_dir(scratch.dir.join("folder.OTL")).unwrap();
        std::os::unix::fs::symlink(&scratch.path, scratch.dir.join("alias.otl")).unwrap();
        fs::hard_link(&scratch.path, scratch.dir.join("hard.otl")).unwrap();
        for name in ["Z.OTL", "alpha.otl", "middle.OtL", "beta.otl"] {
            write_outline_at(&scratch.dir.join(name), 100);
        }
        keys(&mut app, "down a-[ f9 x c-o");
        let view = draw(&mut app, 70, 6);
        assert!(view.rows[0].contains("Outlines:"));
        assert_eq!(&view.rows[1..5], ["  alpha.otl", "  beta.otl", "", ""]);
        assert_eq!(view.cursor, (2, 1));
        app.paste("ignored");
        keys(&mut app, "end");
        let small = draw(&mut app, 40, 3);
        assert_eq!(small.rows[2], "  beta.otl");
        keys(&mut app, "esc");
        assert!(app.choices.is_none() && !app.leaving && app.ed.note().is_some());
        assert_eq!(app.ed.current().unwrap().note.as_deref(), Some(&b"x"[..]));
        assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        let edited = app.ed.to_otl().unwrap();
        keys(&mut app, "c-o end home down enter");
        assert!(app.name.ends_with("beta.otl"));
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
        let path = scratch.dir.join("new file.otl");
        fs::write(&path, OUTLINE).unwrap();
        app.ed.set_indent(5);
        keys(&mut app, "kp-center right kp+ f10 m i d f3 f10");
        app.paste("\"new file.otl\"");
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
        assert_eq!(app.ed.argument_field().unwrap().text, b"\"new file.otl\"");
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
        let other = subdir.join("other.otl");
        fs::write(&other, OUTLINE).unwrap();
        app.paste("see sub/other.otl ");
        keys(&mut app, "home right right right right f10 c-o");
        assert_eq!(app.file.folder(), subdir);
        keys(&mut app, "f9");
        app.paste("../T");
        keys(&mut app, "home f10 right right right right c-o");
        assert_eq!(app.file.folder(), scratch.dir.as_ref());
        assert_eq!(app.ed.current().unwrap().text, b"see sub/other.otl A top");
        keys(&mut app, "f10");
        app.paste("~/sub/other");
        keys(&mut app, "c-o");
        assert_eq!(app.file.folder(), subdir);
        keys(&mut app, "f10");
        app.paste(scratch.path.to_str().unwrap());
        keys(&mut app, "c-o");
        assert_eq!(app.file.folder(), scratch.dir.as_ref());
    }

    #[test]
    fn explicit_outline_names_use_the_format_even_with_another_extension() {
        let (mut app, scratch) = app("switch-extension");
        fs::write(
            scratch.dir.join("old.OTL"),
            include_bytes!("../../../testdata/skplus_features.OTL"),
        )
        .unwrap();
        keys(&mut app, "f10");
        app.paste("old.OTL");
        keys(&mut app, "c-o");
        assert!(app.refused && app.message.contains("otl-convert"));
        for name in ["other.OTL", "custom.data"] {
            keys(&mut app, "c-k w");
            app.paste(name);
            keys(&mut app, "enter f10");
            app.paste(name);
            keys(&mut app, "c-o");
            assert_eq!(app.name, scratch.dir.join(name).to_str().unwrap());
        }
    }

    #[test]
    fn bad_destination_and_failed_save_keep_edits_and_the_original_lock() {
        let (mut app, scratch) = app("switch-failed");
        let target = scratch.dir.join("bad.otl");
        fs::write(&target, b"invalid").unwrap();
        keys(&mut app, "x");
        let edited = app.ed.to_otl().unwrap();
        for name in [
            "T.otl",
            "missing.otl",
            "bad.otl",
            "file.txt",
            "https://a.example/x.otl",
        ] {
            keys(&mut app, "f10");
            app.paste(name);
            keys(&mut app, "c-o");
            assert!(app.refused && app.ed.changed(), "{name}");
            assert_eq!(app.ed.to_otl().unwrap(), edited);
            assert_eq!(fs::read(&scratch.path).unwrap(), OUTLINE);
        }
        assert!(!scratch.dir.join("missing.otl").exists());
        fs::write(&target, OUTLINE).unwrap();
        fs::write(scratch.dir.join(".kbackup"), b"not a directory").unwrap();
        keys(&mut app, "c-o enter");
        assert!(app.refused && app.message.contains("Not saved"));
        assert!(app.ed.changed() && app.name == "T.otl");
        assert_eq!(app.ed.to_otl().unwrap(), edited);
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
        let other = scratch.dir.join("other.otl");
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
        fs::write(&other, fresh.to_otl().unwrap()).unwrap();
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
        let other = scratch.dir.join("other.otl");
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
        note_url(&mut app, "https://note.example");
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

        let path = scratch.dir.join("named file.otl");
        fs::write(&path, OUTLINE).unwrap();
        keys(&mut app, "down f9");
        app.paste("see \"named file.otl\" for details");
        keys(&mut app, "home right right right right f10 f2");
        assert_eq!(opened.borrow().last().unwrap(), path.to_str().unwrap());
        assert!(app.ed.note().is_some());
        assert_eq!(app.name, "T.otl");

        keys(&mut app, "esc c-pgup W i k i W o r d space down home");
        app.ed.paste("WikiWord").unwrap();
        keys(&mut app, "f10 left left left left left left left left f2");
        assert_eq!(app.ed.line_and_level(), Some((1, 1)));
        assert_eq!(opened.borrow().len(), 6);
        keys(&mut app, "f10");
        app.paste("\"named file.otl\"");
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
        let first = app.ed.to_otl().unwrap();
        assert_eq!(fs::read(&scratch.path).unwrap(), first);
        assert_ne!(first, OUTLINE);
        assert_eq!(scratch.kept(), [OUTLINE.to_vec()]);
        // c-k d is the same command. Every save keeps the version it replaces,
        // also one that differs only in where the cursor is.
        keys(&mut app, "down c-k d");
        assert_eq!(fs::read(&scratch.path).unwrap(), app.ed.to_otl().unwrap());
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
        assert_eq!(saved, app.ed.to_otl().unwrap());
        assert!(!app.ed.changed() && app.ed.note().is_some());

        keys(&mut app, "y a-bksp");
        assert_eq!(app.ed.headlines()[0].note.as_deref(), Some(&b"x"[..]));
        keys(&mut app, "esc a-bksp");
        assert!(app.ed.headlines()[0].note.is_none());
        assert!(app.ed.changed());
        keys(&mut app, "as-bksp");
        assert_eq!(app.ed.to_otl().unwrap(), saved);
        assert!(!app.ed.changed());
    }

    #[test]
    fn retyping_a_saved_edit_and_more_cannot_lose_the_extra_text() {
        for (name, suffix) in [("redo", "a-bksp as-bksp"), ("undo", "right z a-bksp")] {
            let (mut app, scratch) = app(name);
            keys(&mut app, "home x c-k d a-bksp x y");
            keys(&mut app, suffix);
            let wanted = app.ed.to_otl().unwrap();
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
        // end of the text, an undo with no history.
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
        assert_eq!(
            fs::read(&scratch.path).unwrap(),
            changed.ed.to_otl().unwrap()
        );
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
        assert!(matches!(
            app.asking,
            Some(Asking::Overwrite(AfterSave::Leave))
        ));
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
        assert!(matches!(
            app.asking,
            Some(Asking::Overwrite(AfterSave::Stay))
        ));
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
        assert!(matches!(
            app.asking,
            Some(Asking::Overwrite(AfterSave::Leave))
        ));
        keys(&mut app, "esc esc");
        assert!(!app.leaving && app.asking.is_none() && app.ed.changed());
        keys(&mut app, "c-4 y");
        assert!(app.leaving);
        assert_eq!(fs::read(&scratch.path).unwrap(), app.ed.to_otl().unwrap());
        // What the other one wrote is kept as the version this save replaced.
        assert_eq!(
            scratch.kept(),
            [b"someone else wrote this meanwhile".to_vec()]
        );
    }
    #[test]
    fn export_preserves_private_modes_and_rejects_read_only_or_invalid_retries() {
        let (mut app, scratch) = app("export-permissions");
        let path = scratch.dir.join("b.otl");
        let old = Editor::new().to_otl().unwrap();
        fs::write(&path, &old).unwrap();
        let mode = |m| fs::set_permissions(&path, fs::Permissions::from_mode(m)).unwrap();
        mode(0o400);
        keys(&mut app, "x c-k w b enter");
        assert!(app.refused && app.asking.is_none());
        mode(0o600);
        keys(&mut app, "enter");
        assert!(matches!(app.asking, Some(Asking::Export { .. })));
        mode(0o644);
        keys(&mut app, "y");
        assert!(matches!(app.asking, Some(Asking::Export { .. })));
        assert_eq!(fs::read(&path).unwrap(), old);
        keys(&mut app, "y");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        keys(&mut app, "c-k w b enter");
        mode(0o400);
        keys(&mut app, "y");
        assert!(app.refused && app.asking.is_none());
        mode(0o600);
        keys(&mut app, "enter");
        fs::write(&path, b"invalid").unwrap();
        keys(&mut app, "y");
        assert!(app.refused && app.asking.is_none());
        assert_eq!(fs::read(path).unwrap(), b"invalid");
    }

    #[test]
    fn export_rejects_a_legacy_destination() {
        let (mut app, scratch) = app("export-legacy");
        let path = scratch.dir.join("b.otl");
        let legacy = include_bytes!("../../../testdata/cases/view-close-all/in.OTL");
        fs::write(&path, legacy).unwrap();
        keys(&mut app, "c-k w b enter");
        assert!(app.refused && app.asking.is_none(), "{}", app.message);
        assert!(app.message.contains("legacy"), "{}", app.message);
        assert_eq!(fs::read(&path).unwrap(), legacy);
    }

    #[test]
    fn overwriting_an_export_rechecks_the_version_and_backs_it_up() {
        let (mut app, scratch) = app("overwrite-export");
        keys(&mut app, "c-k w b enter");
        let path = scratch.dir.join("b.otl");
        let other = Editor::new().to_otl().unwrap();
        keys(&mut app, "x c-k w b enter");
        assert!(matches!(app.asking, Some(Asking::Export { .. })));
        assert!(OutlineFile::open(&path)
            .unwrap()
            .0
            .read_only_reason()
            .is_some());
        fs::write(&path, &other).unwrap();
        keys(&mut app, "y");
        assert!(matches!(app.asking, Some(Asking::Export { .. })));
        assert_eq!(fs::read(&path).unwrap(), other);
        keys(&mut app, "y");
        assert_eq!(fs::read(&path).unwrap(), app.ed.to_otl().unwrap());
        assert!(app.ed.changed());
        assert_eq!(
            fs::read(otl::versions::kept(&path).unwrap()[0].path.clone()).unwrap(),
            other
        );
        keys(&mut app, "c-k w T enter");
        assert!(app.refused && app.ed.prompt().is_some());
    }

    #[test]
    fn recovery_reports_invalid_nonregular_and_missing_versions() {
        let (mut app, scratch) = app("recovery-gap");
        let dir = scratch.dir.join(".kbackup");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("T.otl.20260101_000000"), b"bad").unwrap();
        std::os::unix::fs::symlink(&scratch.path, dir.join("T.otl.20260101_000001")).unwrap();
        fs::create_dir(dir.join("T.otl.20260101_000002")).unwrap();
        keys(&mut app, "a-h");
        assert!(app.message.contains("3 unreadable of 4"), "{}", app.message);
        fs::remove_file(&scratch.path).unwrap();
        keys(&mut app, "a-h");
        assert!(app.message.contains("Current file missing"));
    }
}
