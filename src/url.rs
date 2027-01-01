//! Links in headlines and notes. A URL here is a web address, a `file://`
//! address or a local path beginning with `/` or `~/`. A URL cut into
//! 248-byte lines by an older version can span several lines of a note.

use crate::outline::screen_char;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// What an address starts with. Besides these only a local path (`path_at`)
/// is ever taken for a link.
const SCHEMES: [&[u8]; 3] = [b"http://", b"https://", b"file://"];

/// What a local path starts with: at the root, or in the home folder.
const PATHS: [&[u8]; 2] = [b"/", b"~/"];

/// Older otled and SideKick Plus cut a URL longer than a note line into lines
/// of 248 bytes. `urls` reads such a cut URL as one again.
pub(crate) const LEGACY_CUT_LINE: usize = 248;

/// The label written as `[label]` before a URL, with one or more spaces
/// between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkLabel {
    pub text: String,
    /// The row and columns of the whole `[label]`, brackets included.
    pub at: (usize, Range<usize>),
}

/// A URL found in a headline or note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub text: String,
    /// Where it is: the columns it has on each line it is on. More than one
    /// line only for a legacy URL cut at 248 bytes.
    pub parts: Vec<(usize, Range<usize>)>,
    /// A `[label]` directly before it, if any.
    pub label: Option<LinkLabel>,
}

/// The columns of the link targets (not their labels) in some lines, by row.
pub fn target_spans<L: AsRef<[u8]>>(lines: &[L]) -> Vec<Vec<Range<usize>>> {
    let mut spans = vec![Vec::new(); lines.len()];
    for (row, cols) in urls(lines).iter().flat_map(|url| url.parts.iter()) {
        if let Some(at) = spans.get_mut(*row) {
            at.push(cols.clone());
        }
    }
    spans
}

impl Url {
    /// Where the link is: its label's columns first, then its URL's.
    pub fn spans(&self) -> Vec<(usize, Range<usize>)> {
        self.label
            .iter()
            .map(|label| label.at.clone())
            .chain(self.parts.iter().cloned())
            .collect()
    }

    /// Whether the cursor at `row` and `col` is on the link's label or URL.
    pub fn at(&self, row: usize, col: usize) -> bool {
        self.label
            .as_ref()
            .is_some_and(|label| label.at.0 == row && label.at.1.contains(&col))
            || self
                .parts
                .iter()
                .any(|(at, cols)| *at == row && cols.contains(&col))
    }
}

/// The label `[label]` immediately before a URL starting at `start`, if any.
fn label_before(line: &[u8], row: usize, start: usize) -> Option<LinkLabel> {
    let mut at = start;
    while at > 0 && line[at - 1] == b' ' {
        at -= 1;
    }
    // At least one space, and a closing bracket right before them.
    if at == start || at == 0 || line[at - 1] != b']' {
        return None;
    }
    let close = at - 1;
    let open = (0..close).rev().find(|&at| line[at] == b'[')?;
    if open > 0 && !line[open - 1].is_ascii_whitespace() {
        return None;
    }
    let label = &line[open + 1..close];
    if label.is_empty()
        || label
            .iter()
            .any(|&b| b == b'[' || b == b']' || b < b' ' || b == 0x7f)
        || label.iter().all(u8::is_ascii_whitespace)
    {
        return None;
    }
    Some(LinkLabel {
        text: label.iter().copied().map(screen_char).collect(),
        at: (row, open..close + 1),
    })
}

/// The scheme a URL starts with at `at`, if one does. A URL does not start
/// inside a word.
fn scheme_at(line: &[u8], at: usize) -> Option<usize> {
    if at > 0 && line[at - 1].is_ascii_alphanumeric() {
        return None;
    }
    SCHEMES
        .iter()
        .find(|scheme| {
            line[at..]
                .get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        })
        .map(|scheme| scheme.len())
}

/// The start of a local path at `at`, if one starts there: `/` or `~/` at the
/// start of a word, which is the line's start, behind a space, or behind an
/// opening bracket. So the `/` of "and/or", of "1/2" and of "ftp://x" starts
/// none.
fn path_at(line: &[u8], at: usize) -> Option<usize> {
    let word_starts = match at.checked_sub(1).map(|before| line[before]) {
        None => true,
        Some(before) => before <= b' ' || matches!(before, b'(' | b'[' | b'{' | b'<'),
    };
    let starts = |path: &&&[u8]| line[at..].starts_with(path);
    PATHS
        .iter()
        .find(starts)
        .filter(|_| word_starts)
        .map(|path| path.len())
}

/// What a link starts with at `at`, if one starts there: its length.
fn start_at(line: &[u8], at: usize) -> Option<usize> {
    scheme_at(line, at).or_else(|| path_at(line, at))
}

/// Location and prefix length of the next link, including one inside
/// quotation marks or brackets.
fn next_start(line: &[u8], from: usize) -> Option<(usize, usize)> {
    (from..line.len()).find_map(|at| start_at(line, at).map(|prefix| (at, prefix)))
}

/// Where the word that is at `from` ends: at a space or the line's end.
fn word_end(line: &[u8], from: usize) -> usize {
    line[from..]
        .iter()
        .position(|&b| b <= b' ' || b == 0x7f)
        .map_or(line.len(), |n| from + n)
}

/// A possible local filename under the cursor. Only the opener can check
/// whether it exists beside the outline. Quotes can include spaces.
pub(crate) fn filename_at(line: &[u8], col: usize) -> Option<String> {
    let mut start = 0;
    while start <= col && start < line.len() {
        if line[start] <= b' ' || matches!(line[start], b'(' | b'[' | b'{' | b'<') {
            start += 1;
            continue;
        }
        let quote = line[start];
        if matches!(quote, b'\'' | b'"') {
            if let Some(len) = line[start + 1..].iter().position(|&b| b == quote) {
                let end = start + 1 + len;
                if col <= end {
                    return Some(
                        line[start + 1..end]
                            .iter()
                            .copied()
                            .map(screen_char)
                            .collect(),
                    );
                }
                start = end + 1;
                continue;
            }
        }
        let end = word_end(line, start);
        if col < end {
            let word = &line[start..end];
            let name = &word[..address_end(word)];
            // A slash on its own often separates words in prose.
            return (col < start + name.len() && !PATHS.contains(&name))
                .then(|| name.iter().copied().map(screen_char).collect());
        }
        start = end + 1;
    }
    None
}

/// The URLs in a note's lines, in their order: each word that starts with
/// http://, https:// or file://, and each local path (a word that starts with
/// `/` or `~/`), up to the next space or the line's end. A period, a comma or
/// a closing bracket right behind it is not part of it, unless the bracket
/// closes one that the URL itself opens. Whether a path names a file that
/// exists is not looked at here: that is found out when it is opened.
///
/// A URL cut into 248-byte lines by an older otled or SideKick Plus goes on
/// with the next line, up to that line's first space. Only a line of exactly
/// `LEGACY_CUT_LINE` bytes continues; a new line of another length does not,
/// and a URL that just ends on a 248-byte line takes the next line's first
/// word with it.
pub fn urls<L: AsRef<[u8]>>(lines: &[L]) -> Vec<Url> {
    let mut found: Vec<Url> = Vec::new();
    let (mut row, mut col) = (0, 0);
    while row < lines.len() {
        let line = lines[row].as_ref();
        let Some((start, scheme)) = next_start(line, col) else {
            (row, col) = (row + 1, 0);
            continue;
        };
        let start_row = row;
        let mut parts = vec![(row, start..word_end(line, start))];
        // On through the lines it fills.
        loop {
            let (last, on) = parts.last().expect("it has a part");
            let line = lines[*last].as_ref();
            let next = lines.get(last + 1).map(AsRef::as_ref);
            let full = on.end == line.len() && line.len() == LEGACY_CUT_LINE;
            match next.map(|next| word_end(next, 0)) {
                Some(end) if full && end > 0 => parts.push((last + 1, 0..end)),
                _ => break,
            }
        }
        let mut text: Vec<u8> = Vec::new();
        for (row, on) in &parts {
            text.extend_from_slice(&lines[*row].as_ref()[on.clone()]);
        }
        // What is right behind it and not part of it.
        let mut end = address_end(&text);
        // The opening quote precedes the scheme. Leave its mate and
        // any punctuation outside the quotes out of the link.
        if start > 0 && matches!(line[start - 1], b'\'' | b'"') && text[end - 1] == line[start - 1]
        {
            end -= 1;
        }
        let mut extra = text.len() - end;
        text.truncate(end);
        while extra > 0 {
            let (_, on) = parts.last_mut().expect("it has a part");
            if extra < on.len() {
                on.end -= extra;
                break;
            }
            extra -= on.len();
            parts.pop();
        }
        // Go on behind it. (Its start ends in a `/`, which is never taken
        // away, so it has a part.)
        let (last, on) = parts.last().expect("it has a part");
        (row, col) = (*last, on.end);
        if text.len() > scheme {
            let label = label_before(line, start_row, start);
            if let Some(label) = &label {
                // A URL written inside a label belongs to the label, not to
                // the line as a second link.
                found.retain(|url: &Url| {
                    !url.parts.first().is_some_and(|(row, cols)| {
                        *row == label.at.0
                            && cols.start >= label.at.1.start
                            && cols.start < label.at.1.end
                    })
                });
            }
            found.push(Url {
                text: text.iter().map(|&b| screen_char(b)).collect(),
                parts,
                label,
            });
        }
    }
    found
}

/// The end of an address before adjacent prose punctuation.
fn address_end(mut text: &[u8]) -> usize {
    let mut counts = [0usize; 256];
    if !matches!(text.last(), Some(b'.' | b',' | b')' | b']' | b'}' | b'>')) {
        return text.len();
    }
    for &b in text {
        counts[b as usize] += 1;
    }
    while let Some(&end) = text.last() {
        let open = match end {
            b'.' | b',' => None,
            b')' => Some(b'('),
            b']' => Some(b'['),
            b'}' => Some(b'{'),
            b'>' => Some(b'<'),
            _ => break,
        };
        if open.is_some_and(|open| counts[open as usize] >= counts[end as usize]) {
            break;
        }
        counts[end as usize] -= 1;
        text = &text[..text.len() - 1];
    }
    text.len()
}

/// The URLs in a note as the file holds it, its lines ending in CR LF.
pub fn urls_in_note(note: &[u8]) -> Vec<Url> {
    urls(&crate::note::lines_of(note))
}

/// The addresses in a text that is yet to go into a note (what `SCHEMES`
/// start, not the local paths): where each is, from what it starts with to
/// the next space or the text's end. A character there that the file cannot
/// hold must not become another one, or the address leads elsewhere.
pub fn addresses(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let has_scheme = scheme_at(bytes, at).is_some();
        let local_path = || {
            path_at(bytes, at).is_some()
                || (at > 0
                    && !bytes[at - 1].is_ascii()
                    && path_at(&bytes[at..], 0).is_some()
                    && text[..at].ends_with(char::is_whitespace))
        };
        if has_scheme || local_path() {
            let end = text[at..]
                .find(|ch: char| ch.is_whitespace() || ch.is_control())
                .map_or(text.len(), |end| at + end);
            if has_scheme {
                let mut end_of_address = end;
                if let Some(quote) = closing_quote(&text[..at]) {
                    let bare = &text[at..at + address_end(&bytes[at..end])];
                    if let Some(unquoted) = bare.strip_suffix(quote) {
                        end_of_address = at + unquoted.len();
                    }
                }
                found.push(at..end_of_address);
            }
            at = end;
        } else {
            at += 1;
        }
    }
    found
}

fn closing_quote(before: &str) -> Option<char> {
    match before.chars().next_back()? {
        '“' => Some('”'),
        '‘' => Some('’'),
        quote @ ('"' | '\'') => Some(quote),
        _ => None,
    }
}

/// Whether a text is one URL and nothing else, as an explicit target or a
/// standalone paste may be.
pub fn is_url(text: &str) -> bool {
    let bytes = text.as_bytes();
    start_at(bytes, 0).is_some_and(|start| bytes.len() > start)
        && !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A deterministic compact form of a web address for display: its host
/// without `www.`, followed by the readable words of its path, or just the
/// host when the path has none. Query and fragment are left out; local paths
/// and non-web addresses are returned as written.
pub fn compact(text: &str) -> String {
    if !is_web(text) {
        return text.to_owned();
    }
    let rest = text.split_once("://").map_or(text, |(_, rest)| rest);
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..authority_end];
    let path = rest[authority_end..].strip_prefix('/').unwrap_or_default();
    let host = if host
        .get(..4)
        .is_some_and(|s| s.eq_ignore_ascii_case("www."))
    {
        &host[4..]
    } else {
        host
    };
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let mut words = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        let decoded = decode_path(segment);
        let readable: String = decoded
            .chars()
            .map(|c| if c == '-' || c == '_' { ' ' } else { c })
            .collect();
        let segment = readable.split_whitespace().collect::<Vec<_>>().join(" ");
        if segment.is_empty() || segment.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        words.push(segment);
    }
    if words.is_empty() {
        return host.to_owned();
    }
    format!("{host} · {}", words.join(" "))
}

/// Percent-escapes of printable ASCII in a path segment, read as the
/// characters they stand for; others are left as written.
fn decode_path(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = String::with_capacity(segment.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let digit = |b: u8| char::from(b).to_digit(16);
            if let [high, low, ..] = &bytes[at + 1..] {
                if let (Some(high), Some(low)) = (digit(*high), digit(*low)) {
                    let value = high * 16 + low;
                    if (0x20..=0x7e).contains(&value) {
                        out.push(char::from(value as u8));
                        at += 3;
                        continue;
                    }
                }
            }
        }
        let ch = segment[at..].chars().next().expect("a character");
        out.push(ch);
        at += ch.len_utf8();
    }
    out
}

/// Whether a recognized link is a local path to expand before opening it.
pub fn is_path(url: &str) -> bool {
    path_at(url.as_bytes(), 0).is_some()
}

/// Whether a URL is a web address, the kind that has a query string.
pub fn is_web(url: &str) -> bool {
    let bytes = url.as_bytes();
    SCHEMES[..2].iter().any(|scheme| {
        bytes
            .get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// The file on this computer that a URL names, as a path: a local path as it
/// is, with `home` for its `~`, or the path of a `file://` address that names
/// no other computer, its `%20` and the like read as the characters they
/// stand for. Without an absolute home folder, a ~/ path is unresolved.
pub fn local_path(url: &str, home: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("~/") {
        // Repeated slashes after the tilde still start in the home
        // folder. An empty home must not turn a relative name into /name.
        return home.starts_with('/').then(|| {
            format!(
                "{}/{}",
                home.trim_end_matches('/'),
                rest.trim_start_matches('/')
            )
        });
    }
    if url.starts_with('/') {
        return Some(url.to_string());
    }
    let address = url.get(..7).filter(|s| s.eq_ignore_ascii_case("file://"))?;
    let rest = &url[address.len()..];
    let path = match rest.find('/') {
        Some(0) => rest,
        Some(host) if rest[..host].eq_ignore_ascii_case("localhost") => &rest[host..],
        _ => return None,
    };
    // A query or a fragment is no part of the file's name.
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let hex = |b: u8| char::from(b).to_digit(16);
        match (first, after) {
            (b'%', [high, low, ..]) if hex(*high).is_some() && hex(*low).is_some() => {
                let value = hex(*high).unwrap_or(0) * 16 + hex(*low).unwrap_or(0);
                bytes.push(value as u8);
                rest = &after[2..];
            }
            _ => {
                bytes.push(first);
                rest = after;
            }
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The directory to open instead of `path` when `path` itself is not there and
/// its last component contains a shell wildcard (`*`, `?`, or `[...]`): the
/// parent directory, if it exists and is a directory. Intermediate wildcards
/// do not resolve.
pub fn wildcard_parent(path: &Path) -> Option<PathBuf> {
    if path.exists() {
        return None;
    }
    let leaf = path.file_name()?.to_str()?;
    if !has_shell_wildcard(leaf) {
        return None;
    }
    let parent = path.parent()?;
    parent.is_dir().then(|| parent.to_path_buf())
}

/// A leaf contains a shell wildcard when it has `*`, `?`, or a `[...]` bracket
/// expression: a `[` with a later `]`. An unmatched `[` is literal.
fn has_shell_wildcard(leaf: &str) -> bool {
    leaf.contains(['*', '?'])
        || leaf
            .find('[')
            .is_some_and(|open| leaf[open + 1..].contains(']'))
}

/// Where each pasted web address and its query are in the original text.
/// The query includes its question mark and ends before any fragment.
pub fn pasted_queries(text: &str) -> impl Iterator<Item = (Range<usize>, Range<usize>)> + '_ {
    let trimmed = text.trim();
    let offset = text.len() - text.trim_start().len();
    let standalone = is_url(trimmed);
    addresses(trimmed)
        .into_iter()
        .filter_map(move |mut address| {
            let quoted = closing_quote(&trimmed[..address.start])
                .is_some_and(|quote| trimmed[address.end..].starts_with(quote));
            if !standalone && !quoted {
                address.end = address.start + address_end(trimmed[address.clone()].as_bytes());
            }
            let url = &trimmed[address.clone()];
            if !is_web(url) {
                return None;
            }
            let end = address.start + url.find('#').unwrap_or(url.len());
            let start = address.start + trimmed[address.start..end].find('?')?;
            Some((
                address.start + offset..address.end + offset,
                start + offset..end + offset,
            ))
        })
}

/// A line as otled shows it: a labeled link keeps `[label]` and hides the
/// spaces and URL after it, unless every link is revealed. Source positions
/// and display positions differ by the hidden bytes; the positions before a
/// closing bracket and after the hidden URL are the only two around a link.
#[derive(Debug, Clone)]
pub struct Conceal {
    display: Vec<u8>,
    hidden: Vec<Range<usize>>,
}

impl Conceal {
    pub fn of(line: &[u8], reveal: bool) -> Self {
        let mut hidden = Vec::new();
        if !reveal && line.contains(&b'[') {
            for url in urls(&[line]) {
                let Some(label) = &url.label else {
                    continue;
                };
                if label.at.0 != 0 || url.parts.len() != 1 {
                    continue;
                }
                let (row, cols) = &url.parts[0];
                if *row == 0 && label.at.1.end <= cols.start {
                    hidden.push(label.at.1.end..cols.end);
                }
            }
            hidden.sort_by_key(|range| range.start);
            // Keep disjoint, in order; links never overlap, but be safe.
            let mut merged: Vec<Range<usize>> = Vec::new();
            for range in hidden {
                if let Some(last) = merged.last_mut() {
                    if range.start <= last.end {
                        last.end = last.end.max(range.end);
                        continue;
                    }
                }
                merged.push(range);
            }
            hidden = merged;
        }
        let mut display = Vec::with_capacity(line.len());
        let mut at = 0;
        for range in &hidden {
            if range.start > at {
                display.extend_from_slice(&line[at..range.start]);
            }
            at = at.max(range.end);
        }
        if at < line.len() {
            display.extend_from_slice(&line[at..]);
        }
        Self { display, hidden }
    }

    pub fn display(&self) -> &[u8] {
        &self.display
    }

    /// Source positions inside a hidden URL go to the place after the link.
    pub fn normalize(&self, source: usize) -> usize {
        for range in &self.hidden {
            if range.start <= source && source < range.end {
                return range.end;
            }
        }
        source
    }

    /// Where a source position (or a virtual column beyond the line) shows.
    pub fn to_display(&self, source: usize) -> usize {
        let mut removed = 0;
        for range in &self.hidden {
            if source <= range.start {
                break;
            }
            if source >= range.end {
                removed += range.end - range.start;
            } else {
                return range.start - removed;
            }
        }
        source.saturating_sub(removed)
    }

    /// The source position that a display position (or a virtual column beyond
    /// the visible line) names.
    pub fn to_source(&self, display: usize) -> usize {
        let mut removed = 0;
        for range in &self.hidden {
            let boundary = range.start - removed;
            if display < boundary {
                break;
            }
            removed += range.end - range.start;
        }
        display + removed
    }

    /// A source range as the visible columns it has, if any.
    pub fn map_range(&self, range: Range<usize>) -> Option<Range<usize>> {
        let start = self.to_display(range.start);
        let end = self.to_display(range.end);
        (start < end).then_some(start..end)
    }

    /// The hidden target range holding a source position, if one does.
    pub fn hidden_around(&self, source: usize) -> Option<Range<usize>> {
        self.hidden
            .iter()
            .find(|range| range.start <= source && source < range.end)
            .cloned()
    }

    pub fn is_hidden(&self, source: usize) -> bool {
        self.hidden
            .iter()
            .any(|range| range.start <= source && source < range.end)
    }

    /// Whether a hidden URL ends at this source position.
    pub fn hides_end(&self, source: usize) -> bool {
        self.hidden.iter().any(|range| range.end == source)
    }
}

/// A nonblank insertion directly after a hidden target needs its own
/// separator, even if a space already follows the insertion point.
pub(crate) fn needs_separator(line: &[u8], reveal: bool, pos: usize, added: &[u8]) -> bool {
    !reveal
        && added.first().is_some_and(|b| !b.is_ascii_whitespace())
        && line.contains(&b'[')
        && Conceal::of(line, false).hides_end(pos)
}

/// Which byte(s) Delete or Backspace removes and where the cursor lands.
/// At a concealed bracket, act on surrounding prose. Never remove the
/// only space separating the target from the next word.
pub(crate) fn character_deletion(
    line: &[u8],
    pos: usize,
    back: bool,
    reveal: bool,
) -> Option<(Range<usize>, usize)> {
    let mut at = pos - usize::from(back);
    let cursor = at;
    if !reveal && line.contains(&b'[') {
        let links = urls(&[line]);
        for link in &links {
            let Some(label) = &link.label else { continue };
            let cols = &label.at.1;
            let target = &link.parts[0].1;
            if cols.len() == 3 && at == cols.start + 1 {
                return Some((cols.start..target.start, cols.start));
            }
            if back && (pos == target.end || at == cols.start) {
                at = cols.start.checked_sub(1)?;
                if line[at].is_ascii_whitespace() && at > 0 && !line[at - 1].is_ascii_whitespace() {
                    at -= 1;
                }
                if at == 0 && line[at].is_ascii_whitespace() {
                    return None;
                }
                break;
            }
            if !back && (pos == cols.start || pos + 1 == cols.end || pos == target.end) {
                at = target.end;
                if line.get(at).is_some_and(u8::is_ascii_whitespace)
                    && line.get(at + 1).is_some_and(|b| !b.is_ascii_whitespace())
                {
                    at += 1;
                }
                break;
            }
        }
        for link in &links {
            let Some(label) = &link.label else { continue };
            let end = link.parts[0].1.end;
            if at == label.at.1.start || (label.at.1.end..end).contains(&at) {
                return None;
            }
            if at == end && line.get(at + 1).is_some_and(|b| !b.is_ascii_whitespace()) {
                // Backspace from the next word can step over its separator.
                return Some((at..at, at));
            }
        }
    }
    (at < line.len()).then_some((at..at + 1, cursor))
}

/// At either bracket or just past the target, Ctrl+Delete acts on the
/// next word. Stop at another label and leave the URL separator intact.
pub(crate) fn word_after_link(line: &[u8], pos: usize, reveal: bool) -> Option<Range<usize>> {
    if reveal || !line.contains(&b'[') {
        return None;
    }
    let links = urls(&[line]);
    let end = links.iter().find_map(|link| {
        let cols = &link.label.as_ref()?.at.1;
        let end = link.parts[0].1.end;
        (pos == cols.start || pos + 1 == cols.end || pos == end).then_some(end)
    })?;
    let mut start = end;
    while start < line.len() && line[start] == b' ' {
        start += 1;
    }
    if start == line.len() {
        return Some(end..start);
    }
    if links.iter().any(|link| {
        link.label
            .as_ref()
            .is_some_and(|label| label.at.1.start == start)
    }) {
        return Some(start..start);
    }
    let mut to = start + 1;
    while to < line.len() && line[to].is_ascii_alphanumeric() {
        to += 1;
    }
    // If the URL ends in prose punctuation, keep the space after it.
    if start > end && line.get(to) == Some(&b' ') {
        to += 1;
    }
    Some(start..to)
}

/// Ctrl+Backspace skips a concealed link at the cursor and leaves its
/// leading space. An ordinary '[' has no special meaning.
pub(crate) fn previous_word_deletion(
    line: &[u8],
    pos: usize,
    reveal: bool,
) -> Option<Range<usize>> {
    let mut end = pos.min(line.len());
    let concealed = !reveal && line.contains(&b'[');
    let links = if concealed { urls(&[line]) } else { Vec::new() };
    for link in &links {
        let Some(label) = &link.label else { continue };
        let open = label.at.1.start;
        if end == open || end == open + 1 || end == link.parts[0].1.end {
            end = open;
            while end > 0 && line[end - 1].is_ascii_whitespace() {
                end -= 1;
            }
            break;
        }
    }
    let start = crate::word::previous(line, end).unwrap_or(0);
    if links.iter().any(|link| {
        link.label.as_ref().is_some_and(|label| {
            (start..end).contains(&label.at.1.start)
                || (start < link.parts[0].1.end && end > label.at.1.end)
        })
    }) {
        return None;
    }
    Some(start..end)
}

#[cfg(test)]
#[allow(
    clippy::single_range_in_vec_init,
    reason = "each expected element is a column range"
)]
mod tests {
    use super::*;

    fn found(lines: &[&str]) -> Vec<String> {
        urls(lines).into_iter().map(|url| url.text).collect()
    }

    #[test]
    fn filenames_under_the_cursor_include_quoted_spaces_and_exclude_prose() {
        let line = b"see (notes.txt), 'two words' and \"a.b c\"";
        for (start, end, expected) in [
            (5, 14, "notes.txt"),
            (17, 28, "two words"),
            (33, 40, "a.b c"),
        ] {
            for col in start..end {
                assert_eq!(filename_at(line, col).as_deref(), Some(expected), "{col}");
            }
        }
        for col in [3, 4, 14, 15, 16, 28, line.len(), line.len() + 1] {
            assert_eq!(filename_at(line, col), None, "{col}");
        }
        assert_eq!(filename_at(b"caf\x82.txt", 3).as_deref(), Some("café.txt"));
        assert_eq!(filename_at(b"A / B", 2), None);
        assert_eq!(filename_at(b"~/.", 1), None);
        assert_eq!(filename_at(b"~/", 0), None);
        assert_eq!(filename_at(b"\"/\"", 1).as_deref(), Some("/"));
    }

    #[test]
    fn stored_notes_split_only_at_crlf() {
        let note = b"some\nhttps://a.example\r\nhttps://b.example";
        let links = urls_in_note(note);
        assert_eq!(links, urls(&crate::note::lines_of(note)));
        assert_eq!(links.last().unwrap().parts[0].0, 1);
        assert_eq!(crate::compare::note_lines(note, b"").len(), 2);
    }

    #[test]
    fn a_url_is_a_word_that_starts_with_http() {
        assert_eq!(found(&["https://a.example/x"]), ["https://a.example/x"]);
        assert_eq!(
            found(&["see http://a.example and HTTPS://B.example/q?x=1#top now"]),
            ["http://a.example", "HTTPS://B.example/q?x=1#top"]
        );
        // Not inside a word, not without anything behind it, and no other kind
        // of address.
        assert!(found(&["xhttp://a.example", "http://", "https:// x"]).is_empty());
        assert!(found(&["ftp://a.example mailto:a@b.example"]).is_empty());
        assert!(found(&["", "no address here"]).is_empty());
        // Where it is.
        let url = &urls(&["", "at https://a.example."])[0];
        assert_eq!(url.parts, [(1, 3..20)]);
    }

    #[test]
    fn a_file_is_linked_by_its_address_or_its_path() {
        assert_eq!(
            found(&["see file:///etc/hosts and FILE://localhost/tmp/a%20b.txt now"]),
            ["file:///etc/hosts", "FILE://localhost/tmp/a%20b.txt"]
        );
        assert_eq!(
            found(&["/etc/hosts and ~/notes/todo.txt, (/tmp/x) </tmp/y>."]),
            ["/etc/hosts", "~/notes/todo.txt", "/tmp/x", "/tmp/y"]
        );
        // A path is a word that starts with / or ~/ and has more after it.
        assert!(found(&["and/or 1/2 a/b x~/y ~x/y ~ / ~/ file://"]).is_empty());
        assert!(found(&["either / or", "/.", "(/)"]).is_empty());
        // One with a space in it is found up to the space.
        assert_eq!(found(&["/tmp/my file.txt"]), ["/tmp/my"]);
        // The cost: any word that starts with a slash.
        assert_eq!(found(&["the /s switch"]), ["/s"]);
        // Where it is.
        assert_eq!(urls(&["at ~/x."])[0].parts, [(0, 3..6)]);
    }

    #[test]
    fn the_file_a_url_names() {
        let path = |url: &str| local_path(url, "/home/me");
        assert_eq!(path("/etc/hosts").as_deref(), Some("/etc/hosts"));
        assert_eq!(
            path("~/notes/a.txt").as_deref(),
            Some("/home/me/notes/a.txt")
        );
        assert_eq!(
            local_path("~/a", "/home/me/").as_deref(),
            Some("/home/me/a")
        );
        assert_eq!(path("~//a").as_deref(), Some("/home/me/a"));
        assert_eq!(local_path("~/a", "/").as_deref(), Some("/a"));
        assert_eq!(local_path("~/a", ""), None);
        assert_eq!(local_path("~/a", "relative"), None);
        assert_eq!(path("file:///etc/hosts").as_deref(), Some("/etc/hosts"));
        assert_eq!(path("FILE://LocalHost/tmp/x").as_deref(), Some("/tmp/x"));
        assert_eq!(
            path("file:///tmp/my%20file%2Etxt#top").as_deref(),
            Some("/tmp/my file.txt")
        );
        // A percent sign that stands for no character stays.
        assert_eq!(path("file:///tmp/100%").as_deref(), Some("/tmp/100%"));
        assert_eq!(path("file:///tmp/a%zzb").as_deref(), Some("/tmp/a%zzb"));
        // Not a file on this computer.
        assert_eq!(path("file://server/share/x"), None);
        assert_eq!(path("https://a.example/x"), None);
        assert_eq!(path("file://"), None);
    }

    /// The addresses of a text to paste: each from its start to the next
    /// space, whatever characters it has. A local path is none.
    #[test]
    fn the_addresses_in_a_text_to_paste() {
        let text = "see https://ex.org/\u{160}koda\u{2026} and\n(file:///a/5\u{20ac}) /p/\u{20ac} xhttp://no";
        let found: Vec<&str> = addresses(text).into_iter().map(|at| &text[at]).collect();
        assert_eq!(
            found,
            ["https://ex.org/\u{160}koda\u{2026}", "file:///a/5\u{20ac})"]
        );
        assert!(addresses("no address, /a/path only").is_empty());
        assert_eq!(addresses("HTTP://X"), [0..8]);
    }

    #[test]
    fn only_a_web_address_has_a_query_string() {
        let text = " \u{a0} (HTTPS://a.example/x?a=1#top?tab), https://b.example/?, https://c.example/#top?tab file:///tmp/what?.txt /tmp/what?.txt ";
        let matches: Vec<_> = pasted_queries(text)
            .map(|(url, query)| (&text[url], &text[query]))
            .collect();
        assert_eq!(
            matches,
            [
                ("HTTPS://a.example/x?a=1#top?tab", "?a=1"),
                ("https://b.example/?", "?")
            ]
        );
        let standalone = "  https://a.example/x?q=. ";
        assert_eq!(
            pasted_queries(standalone)
                .map(|(_, q)| &standalone[q])
                .next(),
            Some("?q=.")
        );
        assert!(is_web("https://a.example") && is_web("HTTP://a.example"));
        assert!(!is_web("file:///x") && !is_web("/x") && !is_web("http"));
    }

    #[test]
    fn pasted_query_ranges_leave_prose_quotes_and_spacing() {
        let text = "See \"https://a.example/?x=1\", ‘https://b.example/?y=2.’ and https://c.example/?z=3\u{a0}https://d.example/?v=4.\u{a0}/tmp/https://e.example/?u=5";
        let queries: Vec<_> = pasted_queries(text).map(|(_, q)| &text[q]).collect();
        assert_eq!(queries, ["?x=1", "?y=2.", "?z=3", "?v=4"]);
    }

    #[test]
    fn what_is_right_behind_a_url_is_not_part_of_it() {
        let quoted =
            urls(&[r#"see "https://a.example", 'https://b.example/.' and https://c.example/'"#]);
        assert_eq!(quoted[0].text, "https://a.example");
        assert_eq!(quoted[0].parts, [(0, 5..22)]);
        assert_eq!(quoted[1].text, "https://b.example/.");
        assert_eq!(quoted[2].text, "https://c.example/'");
        assert_eq!(
            found(&["(https://a.example/x), <https://b.example>. [http://c.example]"]),
            [
                "https://a.example/x",
                "https://b.example",
                "http://c.example"
            ]
        );
        assert_eq!(found(&["https://a.example/x.)."]), ["https://a.example/x"]);
        // A bracket that the URL opens is closed by its own.
        assert_eq!(
            found(&["(https://a.example/wiki/Outline_(list))"]),
            ["https://a.example/wiki/Outline_(list)"]
        );
        // Other characters stay.
        assert_eq!(found(&["https://a.example/x?"]), ["https://a.example/x?"]);
    }

    fn cut(url: &[u8]) -> Vec<Vec<u8>> {
        url.chunks(LEGACY_CUT_LINE).map(<[u8]>::to_vec).collect()
    }

    #[test]
    fn a_url_cut_into_full_lines_is_read_as_one() {
        let long = format!("https://a.example/{}", "x".repeat(600));
        let lines = cut(long.as_bytes());
        assert_eq!(
            lines.iter().map(Vec::len).collect::<Vec<_>>(),
            [
                LEGACY_CUT_LINE,
                LEGACY_CUT_LINE,
                long.len() - 2 * LEGACY_CUT_LINE
            ]
        );
        let all = urls(&lines);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].text, long);
        assert_eq!(all[0].parts.len(), 3);
        assert_eq!(all[0].parts[2], (2, 0..long.len() - 2 * LEGACY_CUT_LINE));

        // Text before it on its first line, and text after it on its last.
        let mut note = vec![b"see ".to_vec(), b"more".to_vec()];
        note[0].extend_from_slice(&long.as_bytes()[..LEGACY_CUT_LINE - 4]);
        note.insert(1, long.as_bytes()[LEGACY_CUT_LINE - 4..].to_vec());
        note[1].extend_from_slice(b" and so on");
        assert_eq!(found_bytes(&note), std::slice::from_ref(&long));

        // A line that is not 248 bytes ends it, and so does a next line that
        // starts with a space or has nothing.
        let short = &long[..LEGACY_CUT_LINE - 1];
        assert_eq!(found(&[short, "tail"]), [short]);
        let full = &long[..LEGACY_CUT_LINE];
        assert_eq!(found(&[full, " tail"]), [full]);
        assert_eq!(found(&[full, ""]), [full]);
        assert_eq!(found(&[full]), [full]);
        // A new line longer than 248 bytes does not take the next one along.
        let longer = format!("https://a.example/{}", "x".repeat(280));
        assert_eq!(found(&[&longer, "tail"]), [longer]);
        // The legacy cost: a URL that just fills a 248-byte line takes the
        // next word along.
        assert_eq!(found(&[full, "tail end"]), [format!("{full}tail")]);
    }

    fn found_bytes(lines: &[Vec<u8>]) -> Vec<String> {
        urls(lines).into_iter().map(|url| url.text).collect()
    }

    #[test]
    fn a_note_from_the_file_and_a_pasted_text() {
        let note = b"first\r\nsee https://a.example/x\r\n\r\nhttp://b.example";
        let all = urls_in_note(note);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].parts, [(1, 4..23)]);
        assert_eq!(all[1].text, "http://b.example");
        assert!(urls_in_note(b"").is_empty());

        assert!(is_url("https://a.example/x?y=1"));
        assert!(is_url("HTTP://a.example"));
        assert!(!is_url("https://"));
        assert!(!is_url("see https://a.example"));
        assert!(!is_url("https://a.example and more"));
        assert!(!is_url("https://a.example\nhttps://b.example"));
        assert!(!is_url(""));
        // A file's address and a local path are URLs here.
        assert!(is_url("file:///etc/passwd") && is_url("/etc/passwd") && is_url("~/x"));
        assert!(!is_url("/") && !is_url("~/") && !is_url("file://") && !is_url("~x"));
        assert!(!is_url("/tmp/my file.txt") && !is_url("x/y"));
    }

    #[test]
    fn a_bracketed_label_before_a_link_belongs_to_it() {
        let links = urls(&["[My page] https://example.com/x"]);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].text, "https://example.com/x");
        assert_eq!(links[0].parts, [(0, 10..31)]);
        let label = links[0].label.as_ref().expect("label");
        assert_eq!(label.text, "My page");
        assert_eq!(label.at, (0, 0..9));
        assert_eq!(links[0].spans(), [(0, 0..9), (0, 10..31)]);
        assert!(links[0].at(0, 0) && links[0].at(0, 8));
        assert!(links[0].at(0, 10) && links[0].at(0, 30));
        assert!(!links[0].at(0, 9));

        // One or more spaces separate them; local paths work the same way.
        let path = urls(&["[file] /tmp/a"]);
        assert_eq!(
            path[0].label.as_ref().map(|label| label.text.as_str()),
            Some("file")
        );
        assert_eq!(path[0].text, "/tmp/a");
        let spaced = urls(&["[two]  https://a.example"]);
        assert_eq!(
            spaced[0].label.as_ref().map(|label| label.text.as_str()),
            Some("two")
        );

        // Without a space, as part of a word, empty, or with a bracket
        // inside, it is no label.
        for line in [
            "[none]https://a.example",
            "[a]https://a.example",
            "x[label] https://a.example",
            "[] https://a.example",
            "[   ] https://a.example",
            "[a[b]] https://a.example",
        ] {
            let links = urls(&[line]);
            assert_eq!(links[0].text, "https://a.example", "{line}");
            assert!(links[0].label.is_none(), "{line}");
        }
        assert!(urls(&["[path]/tmp/a"]).is_empty());
        assert!(urls(&["[a] [b] https://a.example"])[0]
            .label
            .as_ref()
            .is_some_and(|label| label.text == "b"));
        // A URL inside a label belongs to the label, not to the line.
        let inner = urls(&["[OpenAI /tmp/x] https://b.example"]);
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].text, "https://b.example");
        assert_eq!(
            inner[0].label.as_ref().map(|label| label.text.as_str()),
            Some("OpenAI /tmp/x")
        );
        assert!(inner[0].at(0, 8), "the path inside the label");
        // A label in a note is on its own line before the URL.
        let note = urls_in_note(b"before\r\n[one] https://a.example/x\r\nafter");
        assert_eq!(
            note[0].label.as_ref().map(|label| label.at.clone()),
            Some((1, 0..5))
        );
        // A URL cut across lines keeps the label on its first line.
        let long = format!("https://a.example/{}", "x".repeat(600));
        let mut first = b"[long] ".to_vec();
        first.extend_from_slice(&long.as_bytes()[..LEGACY_CUT_LINE - first.len()]);
        let mut lines = vec![first];
        lines.push(long.as_bytes()[LEGACY_CUT_LINE - 7..].to_vec());
        let cut = urls(&lines);
        assert_eq!(cut.len(), 1);
        assert_eq!(cut[0].text, long);
        assert_eq!(
            cut[0].label.as_ref().map(|label| label.text.as_str()),
            Some("long")
        );
    }

    #[test]
    fn a_web_address_has_a_compact_display_form() {
        assert_eq!(
            compact("https://www.example.com/2024/03/interesting-article-about-linux?utm_source=x"),
            "example.com · interesting article about linux"
        );
        assert_eq!(compact("http://example.com"), "example.com");
        assert_eq!(compact("https://example.com/"), "example.com");
        assert_eq!(
            compact("https://example.com/a_b/c%20d/index.html"),
            "example.com · a b c d index.html"
        );
        assert_eq!(
            compact("HTTPS://WWW.Example.com/One#fragment"),
            "Example.com · One"
        );
        // Local paths and non-web addresses are left as written.
        for path in ["/tmp/file.txt", "~/notes/a.txt", "file:///tmp/a.txt"] {
            assert_eq!(compact(path), path);
        }
        // Query and fragment are left out even when there is no path.
        assert_eq!(compact("https://example.com?utm_source=x"), "example.com");
        assert_eq!(compact("https://www.example.com#top"), "example.com");
        assert_eq!(compact("https://example.com?next=/docs"), "example.com");
    }
}
