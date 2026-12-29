#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
#[path = "../tests/support/legacy.rs"]
mod legacy;

use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use otl::compare::{compare, note_lines, summary, Kind, NoteLine, Step};
use otl::format::*;
#[cfg(test)]
use otl::outline::Editor;
use otl::outline::Headline;
use otl::versions::{self, Version};

fn usage(prog: &str) -> ! {
    diagnostic(&format!(
        "Usage: {prog} <file | -> \
         [--json] [--dump] [--offsets] [--validate] \
         [--enc cp437|latin1|ascii|utf8] [--text] [--canon|--canon-no-notes] \
         [--show-cursor]\n       \
         {prog} --diff <old> <new>\n       \
         {prog} --history <file>... [--find <text>]"
    ));
    std::process::exit(2);
}

/// Emit one row at a time. A deep branch needs neither recursion nor a
/// second copy of its descendants' indentation for every ancestor.
fn render_text(recs: &[Rec], plain: bool, mut out: impl Write) -> io::Result<()> {
    let mut closed = None;
    for (r, depth) in recs.iter().zip(depths(recs)) {
        if closed.is_some_and(|level| depth > level) {
            continue;
        }
        closed = (!plain && r.collapsed()).then_some(depth);
        let indent = " ".repeat(depth * if plain { 2 } else { 4 });
        if plain {
            writeln!(out, "{indent}{}", r.text)?;
        } else {
            let fold = if r.collapsed() { "[+]" } else { "[-]" };
            let sel = if r.flags.cursor { "*" } else { " " };
            writeln!(out, "{indent}{fold}{sel} {}", r.text)?;
        }
        if let Some(note) = &r.note {
            let mark = if plain { "  " } else { "    > " };
            for line in note.lines() {
                writeln!(out, "{indent}{mark}{line}")?;
            }
        }
    }
    Ok(())
}

fn render_json(recs: &[Rec], mut out: impl Write) -> io::Result<()> {
    // Serde traverses nested arrays on the call stack. Other output modes
    // can still read and display arbitrarily deep input.
    const MAX_JSON_LEVELS: usize = 256;
    if depths(recs)
        .into_iter()
        .any(|depth| depth >= MAX_JSON_LEVELS)
    {
        return Err(invalid(format!("JSON output supports up to {MAX_JSON_LEVELS} levels. Use --canon or --text for deeper outlines")));
    }
    serde_json::to_writer_pretty(&mut out, &build_tree(recs))?;
    writeln!(out)
}

fn dump_recs(recs: &[Rec]) -> String {
    let mut s = String::new();
    for (idx, (r, depth)) in recs.iter().zip(depths(recs)).enumerate() {
        let c = if r.collapsed() { 'C' } else { 'E' };
        let cur = if r.flags.cursor { '*' } else { ' ' };
        let nxt = if r.flags.has_next_sibling { 'S' } else { ' ' };
        let mark = if r.flags.marked { 'M' } else { ' ' };
        // L counts from 1, like the "Level" SKPlus shows in the window frame.
        s.push_str(&format!(
            "{:>4}  L={:>3}  d={:>3}  attr=0x{:02x}  {} {} {} {}  note={:>5}  {}\n",
            idx,
            depth + 1,
            r.delta,
            r.attr,
            c,
            cur,
            nxt,
            mark,
            r.note_len,
            r.text
        ));
    }
    s
}

fn dump_offsets(recs: &[Rec], legacy: bool) -> String {
    let mut s = String::new();
    for (idx, r) in recs.iter().enumerate() {
        let [lo, hi] = r.open_word.to_le_bytes();
        let notes = match (r.off_note_len, r.off_note) {
            (Some(nlen), Some(note)) => format!(" nlen[{nlen:#06x}] note[{note:#06x}]"),
            _ => String::new(),
        };
        if legacy {
            s.push_str(&format!(
                "#{:03} text[{:#06x}+{:>4}] 0x{:02X}[{:#06x}] attr[{:#06x}=0x{:02x}] \
open[{:#06x}={:02X} {:02X}] delta[{:#06x}]{}{}  {}\n",
                idx,
                r.off_text,
                r.len_text,
                r.term,
                r.off_terminator,
                r.off_attr,
                r.attr,
                r.off_open,
                lo,
                hi,
                r.off_delta,
                match r.off_note_len {
                    Some(o) => format!(" nlen[{:#06x}]", o),
                    None => "".into(),
                },
                match r.off_note {
                    Some(o) => format!(" note[{:#06x}]", o),
                    None => "".into(),
                },
                r.text
            ));
        } else {
            s.push_str(&format!(
                "#{:03} text[{:#06x}+{:>4}] attr[{:#06x}=0x{:02x}] \
open[{:#06x}={:02X} {:02X}] delta[{:#06x}]{notes}  {}\n",
                idx,
                r.off_text,
                r.len_text,
                r.off_attr,
                r.attr,
                r.off_open,
                lo,
                hi,
                r.off_delta,
                r.text
            ));
        }
    }
    s
}

// Escape backslash, quote and control characters for compact one-line headline printing
fn escape_headline(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            _ => out.push(ch),
        }
    }
    out
}

// Capital letters mark the bits that are set. Show unrecognized bits
// as a mask so different unknown attributes remain distinguishable.
fn fmt_attr_bits(attr: u8, show_cursor: bool) -> String {
    let mut s = String::new();
    for (bit, letter) in [
        (A_NOTE, 'n'),
        (A_NOINDENT, 'i'),
        (A_CURSOR, 'c'),
        (A_SIBFOLLOWS, 's'),
        (A_MARKED, 'm'),
    ] {
        if bit == A_CURSOR && !show_cursor {
            continue;
        }
        s.push(if attr & bit != 0 {
            letter.to_ascii_uppercase()
        } else {
            letter
        });
    }
    let unknown = attr & !A_KNOWN;
    if unknown != 0 {
        s.push_str(&format!("+0x{unknown:02x}"));
    }
    s
}

// "+" open, "-" closed; a word other than FFFF/FFFE is shown in full, with its sign.
fn open_field(w: u16) -> String {
    let sign = if w & OPEN_BIT != 0 { '+' } else { '-' };
    match w {
        WORD_OPEN | WORD_CLOSED => sign.to_string(),
        _ => format!("0x{:04x}:{}", w, sign),
    }
}

// Print signed single-digit deltas with a sign ("+0","-1","+7");
// fall back to raw 16-bit hex for anything outside -9..9.
fn delta_field(d: i16) -> String {
    if (-9..=9).contains(&d) {
        format!("{:+}", d) // "+0", "+1", "-1", ... (keeps columns aligned)
    } else {
        format!("0x{:04x}", d as u16)
    }
}

/// Offset-free, insertion-stable, bit-complete dump:
/// <attrbits> open=+|-|0xnnnn:+|0xnnnn:- delta=+1|+0|-1|0xnnnn textLen=%04x "text"
/// with " term=0xnn" appended when the text does not end with FF.
/// If a note exists, emit on following lines:
///   noteLen=%04x
///   note
///   <note text...>   (CRLF normalized to LF)
///   /note
fn render_canon(recs: &[Rec], show_cursor: bool, show_notes: bool) -> String {
    let mut out = String::new();
    for r in recs {
        let text_len_raw = r.len_text;

        out.push_str(&format!(
            "{} open={} delta={} textLen={:04x} \"{}\"",
            fmt_attr_bits(r.attr, show_cursor),
            open_field(r.open_word),
            delta_field(r.delta),
            text_len_raw,
            escape_headline(&r.text)
        ));
        if r.term != TEXT_END {
            out.push_str(&format!(" term=0x{:02x}", r.term));
        }
        out.push('\n');

        if r.flags.has_note {
            out.push_str(&format!("noteLen={:04x}\n", r.note_len));
            out.push_str("note\n");
            if !show_notes {
                out.push_str("[note body omitted]\n/note\n");
                continue;
            }
            let note_norm = r.note.as_deref().unwrap_or("").replace("\r\n", "\n");
            out.push_str(&note_norm);
            if !note_norm.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("/note\n");
        }
    }
    out
}

/// Everything in the file that the format itself (new) or SKPlus (legacy) would
/// not have written. SKPlus loads such files all the same, so these are warnings.
fn warnings(outline: &Outline) -> Vec<String> {
    let mut warnings = outline.anomalies.clone();
    if !outline.legacy {
        return warnings;
    }
    let recs = &outline.recs;
    let siblings = sibling_flags(depths(recs));
    let mut cursors = 0usize;

    for i in 0..recs.len() {
        let r = &recs[i];
        let has_later_sibling = siblings[i];
        if has_later_sibling != r.flags.has_next_sibling {
            warnings.push(format!(
                "rec #{:03} sibling bit mismatch (attr={}, expected={}) at attr[{:#06x}]",
                i, r.flags.has_next_sibling, has_later_sibling, r.off_attr
            ));
        }

        let unknown = r.attr & !A_KNOWN;
        if unknown != 0 {
            warnings.push(format!(
                "rec #{:03} unknown attr bits set: 0x{:02x} at attr[{:#06x}]",
                i, unknown, r.off_attr
            ));
        }

        if r.delta > 1 || (i == 0 && r.delta != 1) {
            warnings.push(format!(
                "rec #{:03} delta {:+} at delta[{:#06x}]: SKPlus writes +1 for the first headline and never more than +1 (it reads +2 as the end of the outline, any other positive value as +1)",
                i, r.delta, r.off_delta
            ));
        }
        if r.open_word != WORD_OPEN && r.open_word != WORD_CLOSED {
            warnings.push(format!(
                "rec #{:03} open word 0x{:04x} at open[{:#06x}] (SKPlus writes ffff or fffe unless the outline is in several windows)",
                i, r.open_word, r.off_open
            ));
        }
        if r.term != TEXT_END {
            warnings.push(format!(
                "rec #{:03} text ends with 0x{:02x}, not ff, at [{:#06x}]",
                i, r.term, r.off_terminator
            ));
        }
        if r.chars.len() > LEGACY_MAX_TEXT_CHARS {
            warnings.push(format!(
                "rec #{:03} text has more than {} characters; SKPlus drops the rest",
                i, LEGACY_MAX_TEXT_CHARS
            ));
        }
        if r.flags.cursor {
            cursors += 1;
        }
    }

    if !recs.is_empty() && cursors != 1 {
        warnings.push(format!(
            "{} headlines have the cursor bit (SKPlus sets it on exactly one)",
            cursors
        ));
    }
    warnings
}

fn validate(outline: &Outline) {
    for warning in warnings(outline) {
        diagnostic(&format!("WARN: {warning}"));
    }
}

/*********************************************
 * --diff and --history: what a save changed
 *********************************************/

fn shown(text: &[u8]) -> String {
    decode_bytes(text, ENCODINGS[0])
}

/// What a step is marked with, and what is said behind its headline.
fn mark(step: &Step, old: &[Headline], new: &[Headline]) -> (char, String) {
    let (o, n) = (step.old.map(|o| &old[o]), step.new.map(|n| &new[n]));
    let levels = |o: &Headline, n: &Headline| format!("level {} -> {}", o.level + 1, n.level + 1);
    match (step.kind, o, n) {
        (Kind::Same, ..) => (' ', String::new()),
        (Kind::Gone, ..) => ('-', String::new()),
        (Kind::New, ..) => ('+', String::new()),
        (Kind::MovedAway, ..) => ('<', String::new()),
        (Kind::MovedHere, Some(o), Some(n)) if o.level != n.level => ('>', levels(o, n)),
        (Kind::MovedHere, ..) => ('>', String::new()),
        (Kind::Changed { text, level, note }, Some(o), Some(n)) => {
            let mut said = Vec::new();
            if text {
                said.push(format!("was: {}", shown(&o.text)));
            }
            if level {
                said.push(levels(o, n));
            }
            if note {
                said.push("note changed".to_string());
            }
            ('~', said.join(", "))
        }
        (Kind::Changed { .. }, ..) => ('~', String::new()),
    }
}

/// The two versions as one outline, with a mark on each line that differs:
/// `<` moved away, `>` moved here, `~` changed, `-` gone, `+` new. Of what is
/// the same in both, only the line before and the line after a difference.
/// A note's lines are behind `|`, under their headline.
fn render_diff(
    old: &[Headline],
    new: &[Headline],
    steps: &[Step],
    mut out: impl Write,
) -> io::Result<()> {
    // Decide which headlines to print before allocating indentation.
    // Every note line we show belongs to a changed headline.
    let mut next = 0;
    for (at, step) in steps.iter().enumerate() {
        if steps[at.saturating_sub(1)..(at + 2).min(steps.len())]
            .iter()
            .all(|step| step.kind == Kind::Same)
        {
            continue;
        }
        if at != next {
            writeln!(out, "  ...")?;
        }
        next = at + 1;
        let (o, n) = (step.old.map(|o| &old[o]), step.new.map(|n| &new[n]));
        let (mark, said) = mark(step, old, new);
        // Where it is now, or else where it was.
        let h = match step.kind {
            Kind::Gone | Kind::MovedAway => o,
            _ => n,
        };
        let Some(h) = h else { continue };
        let indent = "  ".repeat(h.level);
        let mut line = format!("{mark} {indent}{}", shown(&h.text));
        if !said.is_empty() {
            line += &format!("    {said}");
        }
        writeln!(out, "{}", line.trim_end())?;
        // The note of a headline that is gone or new, and what changed in one.
        let (was, is) = (
            o.map_or(&[][..], Headline::note_bytes),
            n.map_or(&[][..], Headline::note_bytes),
        );
        let noted = match step.kind {
            Kind::Gone => note_lines(was, &[]),
            Kind::New => note_lines(&[], is),
            Kind::Changed { note: true, .. } => note_lines(was, is),
            _ => Vec::new(),
        };
        for line in noted {
            let (mark, text) = match line {
                NoteLine::Same(_) => continue,
                NoteLine::Gone(text) => ('-', text),
                NoteLine::New(text) => ('+', text),
            };
            let line = format!("{mark} {indent}  | {}", shown(text));
            writeln!(out, "{}", line.trim_end())?;
        }
    }
    if next != 0 && next < steps.len() {
        writeln!(out, "  ...")?;
    }
    Ok(())
}

/// `--diff OLD NEW`.
fn diff_mode(old: &Path, new: &Path, mut out: impl Write) -> io::Result<()> {
    let read = |path: &Path| {
        versions::read_version(&versions::outline_path(path)?)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
    };
    let (old, new) = (read(old)?, read(new)?);
    let steps = compare(&old.lines, &new.lines);
    if !summary(&steps).nothing() {
        render_diff(&old.lines, &new.lines, &steps, out)
    } else if old.bytes == new.bytes {
        writeln!(out, "The two files are the same.")
    } else {
        writeln!(out, "No difference in the headlines or their notes.")
    }
}

/// The versions `--history` is to read, oldest first. One file: its kept
/// versions (`.kbackup` beside it) and then the file itself, named by when it
/// was written, as it will be when it is kept. Several files: those, in the
/// order given, each named by its file name.
fn versions_of(files: &[String]) -> io::Result<versions::Series> {
    if let [file] = files {
        let path = versions::outline_path(Path::new(file))?;
        let series = versions::discover(&path)?;
        if series.entries.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{file}: no file or kept versions"),
            ));
        }
        return Ok(series);
    }
    let named = |file: &String| {
        let path = PathBuf::from(file);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        Version {
            name: name.into_owned(),
            path,
        }
    };
    let mut entries = Vec::new();
    for mut v in files.iter().map(named) {
        if let Ok(resolved) = versions::outline_path(&v.path) {
            v.path = resolved;
        }
        entries.push(v);
    }
    Ok(versions::Series {
        entries,
        current: false,
    })
}

/// `--history`: the saves, newest first, one line each: the version's name,
/// how many headlines the save added (`+`), took away (`-`) and changed or
/// moved (`~`), and the first one it took away. With `find`, only the saves in
/// which a headline with that text came, went or changed, each with those
/// headlines under it. A version that cannot be read is named as such, and
/// the one after it is compared with the one before it.
fn history(versions: &[Version], find: Option<&str>) -> String {
    let width = versions.iter().map(|v| v.name.chars().count()).max();
    let width = width.unwrap_or(0);
    let mut lines = Vec::new();
    let needle = find.map(str::to_lowercase);
    for (version, result) in versions::adjacent(versions) {
        let name = format!("{:width$}", version.name);
        let pair = match result {
            Ok(pair) => pair,
            Err(e) => {
                lines.push(format!("{name}  cannot be read: {e}"));
                continue;
            }
        };
        let new = pair.newer;
        let Some(old) = pair.older else {
            if find.is_none() {
                let count = new.lines.len();
                lines.push(format!("{name}  the oldest version: {count} headlines"));
            }
            continue;
        };
        let steps = compare(&old.lines, &new.lines);
        let sum = summary(&steps);
        if let Some(find) = &needle {
            let has = |h: Option<&Headline>| {
                h.is_some_and(|h| shown(&h.text).to_lowercase().contains(find))
            };
            let found: Vec<String> = steps
                .iter()
                .filter(|s| !matches!(s.kind, Kind::Same | Kind::MovedHere))
                .filter(|s| has(s.old.map(|o| &old.lines[o])) || has(s.new.map(|n| &new.lines[n])))
                .map(|s| {
                    let (mark, said) = mark(s, &old.lines, &new.lines);
                    let h = match s.new {
                        Some(n) if s.kind != Kind::MovedAway => &new.lines[n],
                        _ => &old.lines[s.old.unwrap()],
                    };
                    let said = match (s.kind, said.is_empty()) {
                        (Kind::MovedAway, _) => "    moved".to_string(),
                        (_, true) => String::new(),
                        (_, false) => format!("    {said}"),
                    };
                    format!("    {mark} {}{said}", shown(&h.text))
                })
                .collect();
            if found.is_empty() {
                continue;
            }
            // Under the save's line; the list is turned round below.
            lines.extend(found.into_iter().rev());
        }
        lines.push(if old.bytes == new.bytes {
            format!("{name}  the same file again")
        } else if sum.nothing() {
            format!("{name}  no content change")
        } else {
            let counts = format!(
                "{:>4} {:>4} {:>4}",
                format!("+{}", sum.added),
                format!("-{}", sum.gone),
                format!("~{}", sum.changed + sum.moved)
            );
            match sum.first_gone {
                Some(gone) => format!(
                    "{name}  {counts}   took away: {}",
                    shown(&old.lines[gone].text)
                ),
                None => format!("{name}  {counts}"),
            }
        });
    }
    lines.reverse();
    match (lines.is_empty(), find) {
        (true, Some(find)) => format!("No save has changed a headline with {find:?}.\n"),
        _ => lines.iter().map(|line| format!("{line}\n")).collect(),
    }
}

/// Keep line breaks and tabs while making other control characters visible.
fn terminal_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() && !matches!(c, '\n' | '\t') {
            use std::fmt::Write;
            write!(out, "\\u{:04x}", c as u32).unwrap();
        } else {
            out.push(c);
        }
    }
    out
}

/// The renderers and serde_json write UTF-8 fragments. Escape terminal
/// controls before buffering so a multibyte character stays intact.
struct Terminal<W>(W);

impl<W: Write> Write for Terminal<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = std::str::from_utf8(bytes).map_err(|e| invalid(e.to_string()))?;
        if text.chars().any(char::is_control) {
            self.0.write_all(terminal_text(text).as_bytes())?;
        } else {
            self.0.write_all(bytes)?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn diagnostic(text: &str) {
    if io::stderr().is_terminal() {
        eprintln!("{}", terminal_text(text));
    } else {
        eprintln!("{text}");
    }
}

fn main() {
    if let Err(e) = run() {
        diagnostic(&format!("otl: {e}"));
        std::process::exit(1);
    }
}

// Read a file (or stdin for "-") and parse it; an error names the file.
fn load(file: &str, enc: &str) -> io::Result<Outline> {
    let mut buf = Vec::new();
    if file == "-" {
        io::stdin().read_to_end(&mut buf)?;
    } else {
        buf = fs::read(file).map_err(|e| io::Error::new(e.kind(), format!("{file}: {e}")))?;
    }
    parse_otl(&buf, enc).map_err(|e| io::Error::new(e.kind(), format!("{file}: {e}")))
}

fn run() -> io::Result<()> {
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    if stdout.is_terminal() {
        decode(Terminal(&mut out))?;
    } else {
        decode(&mut out)?;
    }
    out.flush()
}

fn decode(mut out: impl Write) -> io::Result<()> {
    let mut args = env::args_os();
    let prog = args
        .next()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let raw_args = args
        .map(|s| {
            s.into_string()
                .map_err(|_| invalid("expected UTF-8 arguments"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    match raw_args.first().map(|s| s.as_str()) {
        Some("--diff") => {
            let [_, old, new] = &raw_args[..] else {
                usage(&prog);
            };
            return diff_mode(Path::new(old), Path::new(new), out);
        }
        Some("--history") => {
            let mut files = Vec::new();
            let mut find = None;
            let mut rest = raw_args[1..].iter();
            while let Some(arg) = rest.next() {
                match arg.as_str() {
                    "--find" => match rest.next() {
                        Some(text) if find.is_none() && !text.is_empty() => find = Some(text),
                        _ => usage(&prog),
                    },
                    _ => files.push(arg.clone()),
                }
            }
            if files.is_empty() {
                usage(&prog);
            }
            let versions = versions_of(&files)?;
            if let ([file], true, [_]) = (&files[..], versions.current, &versions.entries[..]) {
                diagnostic(&format!(
                    "otl: {file} has no kept versions in {} beside it (otled keeps one at each save)",
                    versions::KEPT_DIR
                ));
            }
            if files.len() == 1 && !versions.current {
                diagnostic("otl: current file missing, showing kept versions only");
            }
            out.write_all(history(&versions.entries, find.map(|s| s.as_str())).as_bytes())?;
            return Ok(());
        }
        _ => {}
    }

    // Normal modes
    let mut args = raw_args.into_iter();
    let mut file: Option<String> = None;
    let mut out_json = false;
    let mut do_dump = false;
    let mut do_offsets = false;
    let mut do_validate = false;
    let mut plain_text = false;
    let mut canon = false;
    let mut show_notes = true;
    let mut enc = String::from(ENCODINGS[0]);
    let mut show_cursor = false;

    while let Some(a) = args.next() {
        match a.as_str() {
            "--json" => out_json = true,
            "--dump" => do_dump = true,
            "--offsets" => do_offsets = true,
            "--validate" => do_validate = true,
            "--text" => plain_text = true,
            "--canon" => canon = true,
            "--canon-no-notes" => {
                canon = true;
                show_notes = false;
            }
            "--show-cursor" => show_cursor = true,
            "--enc" => match args.next() {
                Some(v) if ENCODINGS.contains(&v.as_str()) => enc = v,
                _ => usage(&prog),
            },
            _ => {
                if file.is_none() {
                    file = Some(a);
                } else {
                    usage(&prog);
                }
            }
        }
    }

    let file = file.unwrap_or_else(|| usage(&prog));

    let outline = load(&file, &enc)?;
    let recs = &outline.recs;
    if do_validate {
        validate(&outline);
    }
    if !show_notes {
        out.write_all(render_canon(recs, show_cursor, false).as_bytes())?;
        return Ok(());
    }
    if do_dump {
        out.write_all(dump_recs(recs).as_bytes())?;
        // fall through to also print offsets if requested
    }
    if do_offsets {
        out.write_all(dump_offsets(recs, outline.legacy).as_bytes())?;
        if !out_json && !plain_text && !canon {
            return Ok(());
        }
    }

    if out_json {
        render_json(recs, out)?;
    } else if canon && !plain_text {
        out.write_all(render_canon(recs, show_cursor, true).as_bytes())?;
    } else {
        render_text(recs, plain_text, out)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::legacy::push_legacy_record;

    /// A file of a recorded case: SKPlus's outline before known keys (`in.OTL`)
    /// and after them (`out.OTL`).
    fn case(name: &str, file: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata/cases")
            .join(name)
            .join(file)
    }

    #[test]
    fn diff_marks_what_differs() {
        let diff = |name: &str| {
            let mut out = Vec::new();
            diff_mode(&case(name, "in.OTL"), &case(name, "out.OTL"), &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        // A block of three headlines moved to the outline's end.
        assert_eq!(
            diff("block-transfer"),
            concat!(
                "  A top\n",
                "<   B kid\n",
                "<     C deep\n",
                "<     C2 deep\n",
                "    D kid\n",
                "  ...\n",
                "    K kid\n",
                ">   B kid\n",
                ">     C deep\n",
                ">     C2 deep\n",
            )
        );
        // Two headlines joined: the text of one changed, and the other is gone.
        assert_eq!(
            diff("join-before"),
            concat!(
                "  ...\n",
                "    B kid\n",
                "~     C deepC2 deep    was: C deep\n",
                "-     C2 deep\n",
                "    D kid\n",
                "  ...\n",
            )
        );
        // A headline deleted: those under it are a level up.
        assert_eq!(
            diff("delete-headline-kids"),
            concat!(
                "- A top\n",
                "~ B kid    level 2 -> 1\n",
                "~   C deep    level 3 -> 2\n",
                "~   C2 deep    level 3 -> 2\n",
                "~ D kid    level 2 -> 1\n",
                "~ D2 kid    level 2 -> 1\n",
                "  E top\n",
                "  ...\n",
            )
        );
        // A note with another first line: the lines that differ, behind `|`.
        assert_eq!(
            diff("note-date"),
            concat!(
                "~ first    note changed\n",
                "-   | alpha beta gamma\n",
                "+   | 12:56pm Dec 05,2026alpha beta gamma\n",
                "  second\n",
                "  ...\n",
            )
        );
        // Only the marks of a block differ, or only the cursor's place.
        for name in ["block-add-line", "char-right"] {
            assert!(
                diff(name).starts_with("No difference in the headlines"),
                "{name}"
            );
        }
        let same = case("char-right", "in.OTL");
        let mut out = Vec::new();
        diff_mode(&same, &same, &mut out).unwrap();
        assert_eq!(out, b"The two files are the same.\n");
        // A file that is no outline is an error that names it.
        let keys = case("char-right", "keys.txt");
        let why = diff_mode(&same, &keys, io::sink()).unwrap_err().to_string();
        assert!(why.contains("keys.txt: "), "{why}");
    }

    /// A headline that is gone or new shows its note; one that moved does not.
    #[test]
    fn diff_shows_the_note_of_a_headline_that_is_gone_or_new() {
        let line = |level: usize, text: &str, note: &str| {
            let mut h = Editor::new().headlines()[0].clone();
            h.level = level;
            h.text = text.as_bytes().to_vec();
            h.note = (!note.is_empty()).then(|| note.as_bytes().to_vec());
            h
        };
        let old = [
            line(0, "A", ""),
            line(1, "Gone", "its note\r\nof two lines"),
            line(1, "Moved", "stays"),
            line(0, "Z", ""),
        ];
        let new = [
            line(0, "A", ""),
            line(0, "Z", ""),
            line(1, "Moved", "stays"),
            line(1, "New", "noted"),
        ];
        let mut out = Vec::new();
        render_diff(&old, &new, &compare(&old, &new), &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            concat!(
                "  A\n",
                "-   Gone\n",
                "-     | its note\n",
                "-     | of two lines\n",
                "<   Moved\n",
                "  Z\n",
                ">   Moved\n",
                "+   New\n",
                "+     | noted\n",
            )
        );
    }

    #[test]
    fn history_lists_the_saves_newest_first() {
        let dir = crate::support::scratch("history");
        let kept = dir.join(versions::KEPT_DIR);
        fs::create_dir_all(&kept).unwrap();
        let copy = |name: &str, file: &str, to: PathBuf| {
            fs::copy(case(name, file), to).unwrap();
        };
        // The outline; a block copied; the same file again; the block's marks
        // only; a file cut short; and, as the file is now, a block deleted.
        copy("block-copy", "in.OTL", kept.join("T.OTL.20261205_100000"));
        copy("block-copy", "out.OTL", kept.join("T.OTL.20261205_100500"));
        copy(
            "block-copy",
            "out.OTL",
            kept.join("T.OTL.20261205_100500-2"),
        );
        copy(
            "block-add-line",
            "out.OTL",
            kept.join("T.OTL.20261205_101000"),
        );
        fs::write(kept.join("T.OTL.20261205_101500"), [0x1a, 0x93, 0x1a]).unwrap();
        copy("block-delete", "out.OTL", dir.join("T.OTL"));
        // A change in trailing bytes says nothing about the view.
        let raw = dir.join("raw.OTL");
        let current = dir.join("T.OTL");
        let mut bytes = fs::read(&current).unwrap();
        bytes.push(0);
        fs::write(&raw, bytes).unwrap();
        let mut diff = Vec::new();
        diff_mode(&current, &raw, &mut diff).unwrap();
        assert_eq!(diff, b"No difference in the headlines or their notes.\n");
        let pair = [current, raw].map(|path| Version {
            name: "v".into(),
            path,
        });
        assert!(history(&pair, None).starts_with("v  no content change\n"));
        let file = dir.join("T.OTL").to_string_lossy().into_owned();
        let versions = versions_of(std::slice::from_ref(&file)).unwrap();
        assert!(versions.current);
        let versions = versions.entries;
        assert_eq!(versions.len(), 6);
        let alias = dir.join("alias.otl");
        std::os::unix::fs::symlink("T.OTL", &alias).unwrap();
        let alias = [alias.to_string_lossy().into_owned()];
        assert_eq!(versions_of(&alias).unwrap().entries, versions);
        let now = versions[5].name.clone();
        assert_eq!(now.len(), "20261205_100000".len());
        let listed = history(&versions, None);
        let lines: Vec<&str> = listed.lines().collect();
        assert_eq!(lines.len(), 6, "{listed}");
        assert_eq!(
            lines[0],
            format!("{now}      +0   -3   ~0   took away: B kid")
        );
        assert!(
            lines[1].starts_with("20261205_101500    cannot be read: "),
            "{}",
            lines[1]
        );
        assert_eq!(
            lines[2..],
            [
                "20261205_101000      +0   -3   ~0   took away: B kid",
                "20261205_100500-2  the same file again",
                "20261205_100500      +3   -0   ~0",
                "20261205_100000    the oldest version: 14 headlines",
            ]
        );
        // Only the saves in which a headline with the text came, went or changed.
        assert_eq!(
            history(&versions, Some("c2 DEEP"))
                .lines()
                .filter(|l| !l.contains("cannot be read"))
                .map(|l| format!("{l}\n"))
                .collect::<String>(),
            format!(
                concat!(
                    "{}      +0   -3   ~0   took away: B kid\n",
                    "    - C2 deep\n",
                    "20261205_101000      +0   -3   ~0   took away: B kid\n",
                    "    - C2 deep\n",
                    "20261205_100500      +3   -0   ~0\n",
                    "    + C2 deep\n",
                ),
                now
            )
        );
        assert!(history(&versions, Some("A top")).contains("cannot be read"));
        // Several files are the versions themselves, by their names.
        let two = [
            case("block-copy", "in.OTL").to_string_lossy().into_owned(),
            case("block-transfer", "out.OTL")
                .to_string_lossy()
                .into_owned(),
        ];
        assert_eq!(
            history(&versions_of(&two).unwrap().entries, None),
            "out.OTL    +0   -0   ~3\nin.OTL   the oldest version: 14 headlines\n"
        );
        let mut three = two.to_vec();
        three.insert(
            1,
            dir.join("missing/folder/T.OTL")
                .to_string_lossy()
                .into_owned(),
        );
        let partial = history(&versions_of(&three).unwrap().entries, None);
        assert!(
            partial.contains("cannot be read") && partial.contains("~3"),
            "{partial}"
        );
        fs::remove_file(&file).unwrap();
        assert_eq!(versions_of(&alias).unwrap().entries, versions[..5]);
        // A file that is not there, and has no kept versions either.
        assert!(versions_of(&[dir.join("NONE.OTL").to_string_lossy().into_owned()]).is_err());
    }

    #[test]
    fn terminal_output_escapes_controls_and_keeps_json_readable() {
        assert_eq!(
            terminal_text("line\t1\r\nline 2\u{7}"),
            "line\t1\\u000d\nline 2\\u0007"
        );
        let value = "before\u{85}after";
        let json = terminal_text(&serde_json::to_string(value).unwrap());
        assert!(json.contains("\\u0085"));
        assert_eq!(serde_json::from_str::<String>(&json).unwrap(), value);
    }

    #[test]
    fn deep_outlines_use_flat_text_output_and_check_json_depth() {
        let mut buf = vec![0x1a, 0x93, 0x1a, 0xff, 0x00, 0xff, 0xff, 0xff, 0xff];
        for i in 0..4096 {
            let open = if i == 0 { WORD_CLOSED } else { WORD_OPEN };
            push_legacy_record(&mut buf, b"X", TEXT_END, 0, open, 1, None).unwrap();
        }
        push_legacy_record(&mut buf, b"Y", TEXT_END, 0, WORD_OPEN, -4095, None).unwrap();
        buf.push(SECTION_END);
        let recs = parse_otl(&buf, "cp437").unwrap().recs;
        let mut visible = Vec::new();
        render_text(&recs, false, &mut visible).unwrap();
        assert_eq!(visible, b"[+]  X\n[-]  Y\n");
        render_text(&recs, true, io::sink()).unwrap();
        assert!(render_json(&recs, io::sink()).is_err());
        render_json(&recs[..256], io::sink()).unwrap();
        let new = otl::outline::headlines_from_otl(&buf).unwrap();
        render_diff(&[], &new, &compare(&[], &new), io::sink()).unwrap();
        let mut out = Vec::new();
        let mut rec = recs[0].clone();
        rec.text = "é\u{85}ü".into();
        render_json(&[rec], Terminal(&mut out)).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("é\\u0085ü"));
    }

    #[test]
    fn plain_and_canon_show_a_note_with_lf_line_ends() {
        // Parent, then Child1 with a CRLF note one level down, then Child2 as its sibling.
        let mut buf = vec![0x1a, 0x93, 0x1a, 0xff, 0x00, 0xff, 0xff, 0xff, 0xff];
        push_legacy_record(&mut buf, b"Parent", 0xff, 0x00, 0xffff, 1, None).unwrap();
        let note: &[u8] = b"Line1\r\nLine2";
        push_legacy_record(&mut buf, b"Child1", 0xff, 0x88, 0xffff, 1, Some(note)).unwrap();
        push_legacy_record(&mut buf, b"Child2", 0xff, 0x00, 0xffff, 0, None).unwrap();
        buf.push(0x1a);

        let recs = parse_otl(&buf, "latin1").expect("parse otl").recs;
        let mut plain = Vec::new();
        render_text(&recs, true, &mut plain).unwrap();
        assert_eq!(plain, b"Parent\n  Child1\n    Line1\n    Line2\n  Child2\n");

        let canon = render_canon(&recs, false, true);
        assert!(canon.contains("noteLen="));
        assert!(canon.contains("note\nLine1\nLine2\n/note"));
    }

    #[test]
    fn canon_preserves_which_unknown_bits_were_set() {
        for mask in [1, 2, 3, 16, 17, 18, 19] {
            assert_eq!(
                fmt_attr_bits(mask | A_CURSOR, false),
                format!("nism+0x{mask:02x}")
            );
        }
        assert_eq!(fmt_attr_bits(A_CURSOR, true), "niCsm");
    }

    #[test]
    fn canon_golden_minimal() {
        // A (open), then B one level down: closed, marked, with a CRLF note of 12 bytes.
        // The file starts with the magic, the empty first section and the root record.
        let mut buf = vec![0x1a, 0x93, 0x1a, 0xff, 0x00, 0xff, 0xff, 0xff, 0xff];
        buf.extend(b"A\xff\x00\xff\xff\x01\x00");
        buf.extend(b"B\xff\x84\xfe\xff\x01\x00\x0c\x00hello\r\nworld");
        buf.push(0x1a);

        let recs = parse_otl(&buf, "latin1").expect("parse otl").recs;
        let canon = render_canon(&recs, false, true);

        let expected = concat!(
            "nism open=+ delta=+1 textLen=0001 \"A\"\n",
            "NisM open=- delta=+1 textLen=0001 \"B\"\n",
            "noteLen=000c\n",
            "note\n",
            "hello\nworld\n",
            "/note\n",
        );
        assert_eq!(canon, expected);
    }

    fn new_record(
        buf: &mut Vec<u8>,
        text: &[u8],
        attr: u8,
        open_word: u16,
        delta: i16,
        note: Option<&[u8]>,
    ) {
        write_varuint(buf, text.len() as u64);
        buf.extend_from_slice(text);
        buf.push(if note.is_some() {
            attr | A_NOTE
        } else {
            attr & !A_NOTE
        });
        buf.extend_from_slice(&open_word.to_le_bytes());
        buf.extend_from_slice(&delta.to_le_bytes());
        if let Some(note) = note {
            write_varuint(buf, note.len() as u64);
            buf.extend_from_slice(note);
        }
    }

    fn new_file(records: &[Vec<u8>]) -> Vec<u8> {
        let mut buf = MAGIC.to_vec();
        buf.push(VERSION);
        buf.extend_from_slice(&((records.len() + 1) as u32).to_le_bytes());
        buf.extend_from_slice(&[0x00, 0x00, 0xff, 0xff, 0xff, 0xff]);
        for r in records {
            buf.extend_from_slice(r);
        }
        buf
    }

    #[test]
    fn new_format_views_offsets_and_validation_work() {
        let mut parent = Vec::new();
        new_record(&mut parent, b"Parent", 0, WORD_OPEN, 1, None);
        let mut child = Vec::new();
        new_record(
            &mut child,
            b"Child1",
            A_NOTE | A_SIBFOLLOWS | A_CURSOR,
            WORD_OPEN,
            1,
            Some(b"Line1\r\nLine2"),
        );
        let mut child2 = Vec::new();
        new_record(&mut child2, b"Child2", 0, WORD_CLOSED, 0, None);
        let buf = new_file(&[parent, child, child2]);

        let outline = parse_otl(&buf, "cp437").unwrap();
        assert!(!outline.legacy);
        assert!(outline.anomalies.is_empty(), "{:?}", outline.anomalies);
        assert!(warnings(&outline).is_empty());
        let recs = &outline.recs;
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[1].note.as_deref(), Some("Line1\r\nLine2"));
        assert_eq!(recs[1].note_len, 12);

        let mut plain = Vec::new();
        render_text(recs, true, &mut plain).unwrap();
        assert_eq!(plain, b"Parent\n  Child1\n    Line1\n    Line2\n  Child2\n");
        let mut marked = Vec::new();
        render_text(recs, false, &mut marked).unwrap();
        assert_eq!(
            marked,
            b"[-]  Parent\n    [-]* Child1\n        > Line1\n        > Line2\n    [+]  Child2\n"
        );

        let canon = render_canon(recs, true, true);
        assert_eq!(
            canon,
            concat!(
                "nicsm open=+ delta=+1 textLen=0006 \"Parent\"\n",
                "NiCSm open=+ delta=+1 textLen=0006 \"Child1\"\n",
                "noteLen=000c\n",
                "note\n",
                "Line1\nLine2\n",
                "/note\n",
                "nicsm open=- delta=+0 textLen=0006 \"Child2\"\n",
            )
        );

        let mut json = Vec::new();
        render_json(recs, &mut json).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(value[0]["text"], "Parent");
        assert_eq!(value[0]["children"][0]["note"], "Line1\r\nLine2");

        let offsets = dump_offsets(recs, false);
        assert!(!offsets.contains("0xFF["), "{offsets}");
        assert!(offsets.contains("text["), "{offsets}");
        assert!(offsets.contains("nlen["), "{offsets}");

        // A noncanonical root is rejected with InvalidData.
        let mut bad = buf.clone();
        bad[8] = A_CURSOR;
        let err = parse_otl(&bad, "cp437").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("root record"), "{err}");
    }

    #[test]
    fn new_format_encoding_override_applies_to_payloads() {
        let mut rec = Vec::new();
        new_record(&mut rec, &[0x82, b' ', 0xda], A_CURSOR, WORD_OPEN, 1, None);
        let buf = new_file(&[rec]);
        let outline = parse_otl(&buf, "cp437").unwrap();
        assert_eq!(outline.recs[0].text, "é ┌");
        assert_eq!(outline.recs[0].chars, [0x82, b' ', 0xda]);
        let outline = parse_otl(&buf, "latin1").unwrap();
        assert_eq!(outline.recs[0].text, "\u{82} \u{da}");
        assert_eq!(outline.recs[0].chars, [0x82, b' ', 0xda]);
    }

    #[test]
    fn new_format_canon_shows_a_note_length_above_u16() {
        let note = "x".repeat(65536);
        let node = Node {
            text: "big".into(),
            note: Some(note),
            collapsed: false,
            flags: Flags {
                has_note: true,
                no_indent: false,
                cursor: true,
                has_next_sibling: false,
                marked: false,
            },
            open_word: WORD_OPEN,
            term: TEXT_END,
            children: Vec::new(),
        };
        let buf = serialize_tree_to_otl(&[node], "cp437").unwrap();
        let outline = parse_otl(&buf, "cp437").unwrap();
        assert!(outline.anomalies.is_empty());
        assert_eq!(outline.recs[0].note_len, 65536);
        let canon = render_canon(&outline.recs, false, false);
        assert!(canon.contains("noteLen=10000\n"), "{canon}");
        assert!(canon.contains("[note body omitted]"));
    }
}
