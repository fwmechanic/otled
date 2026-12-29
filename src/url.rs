//! Links in headlines and notes. A URL here is a web address, a `file://`
//! address or a local path beginning with `/` or `~/`. A long URL can span
//! several lines of a note.

use crate::note::MAX_LINE_CHARS;
use crate::outline::screen_char;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// What an address starts with. Besides these only a local path (`path_at`)
/// is ever taken for a link.
const SCHEMES: [&[u8]; 3] = [b"http://", b"https://", b"file://"];

/// What a local path starts with: at the root, or in the home folder.
const PATHS: [&[u8]; 2] = [b"/", b"~/"];

/// A URL found in a headline or note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub text: String,
    /// Where it is: the columns it has on each line it is on. More than one
    /// line only for a URL that was cut (`cut`).
    pub parts: Vec<(usize, Range<usize>)>,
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
/// A URL that fills its line to the last column a line has goes on with the
/// next line, up to that line's first space. That is how a URL longer than a
/// line is kept (`cut`); a URL that just ends there takes the next line's
/// first word with it.
pub fn urls<L: AsRef<[u8]>>(lines: &[L]) -> Vec<Url> {
    let mut found = Vec::new();
    let (mut row, mut col) = (0, 0);
    while row < lines.len() {
        let line = lines[row].as_ref();
        let Some((start, scheme)) = next_start(line, col) else {
            (row, col) = (row + 1, 0);
            continue;
        };
        let mut parts = vec![(row, start..word_end(line, start))];
        // On through the lines it fills.
        loop {
            let (last, on) = parts.last().expect("it has a part");
            let line = lines[*last].as_ref();
            let next = lines.get(last + 1).map(AsRef::as_ref);
            let full = on.end == line.len() && line.len() >= MAX_LINE_CHARS;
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
            found.push(Url {
                text: text.iter().map(|&b| screen_char(b)).collect(),
                parts,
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

pub(crate) fn address_bytes(bytes: &[u8]) -> bool {
    start_at(bytes, 0).is_some_and(|start| bytes.len() > start) && word_end(bytes, 0) == bytes.len()
}

pub(crate) fn full_link(lines: &[&[u8]]) -> bool {
    let Some(last) = lines.last().filter(|line| line.len() >= MAX_LINE_CHARS) else {
        return false;
    };
    urls(lines)
        .last()
        .and_then(|url| url.parts.last())
        .is_some_and(|(row, cols)| {
            *row + 1 == lines.len() && !last[cols.end..].iter().any(|&b| b <= b' ')
        })
}

fn wide_word(word: &[u8]) -> bool {
    // Keep the opening punctuation on the first row so the reader
    // can recognize the matching closer on the last row.
    word.len() >= MAX_LINE_CHARS
        && next_start(word, 0).is_some_and(|(at, prefix)| {
            at + prefix <= MAX_LINE_CHARS && word_end(word, at) > at + prefix
        })
}

pub(crate) fn wide_address(bytes: &[u8]) -> bool {
    bytes.split(u8::is_ascii_whitespace).any(wide_word)
}

/// Keep an unrelated next line separate from a full address. Chunks of
/// one long address must stay adjacent to one another.
pub(crate) fn append_line(lines: &mut Vec<Vec<u8>>, bytes: &[u8], mut full: bool) -> bool {
    if bytes.len() < MAX_LINE_CHARS {
        return append_prose(lines, bytes, full);
    }
    let words = || {
        bytes
            .split(u8::is_ascii_whitespace)
            .filter(|w| !w.is_empty())
    };
    if words().next().is_some() && words().all(address_bytes) {
        return words().fold(full, |before, address| append_link(lines, address, before));
    }
    // A long address embedded in prose needs its own physical rows too.
    let mut start = 0;
    let mut at = 0;
    for word in bytes.chunk_by(|a, b| a.is_ascii_whitespace() == b.is_ascii_whitespace()) {
        if wide_word(word) {
            if at > start {
                full = append_prose(lines, &bytes[start..at], full);
            }
            full = append_link(lines, word, full);
            start = at + word.len();
        }
        at += word.len();
    }
    if start < bytes.len() {
        full = append_prose(lines, &bytes[start..], full);
    }
    full
}

fn append_prose(lines: &mut Vec<Vec<u8>>, bytes: &[u8], separate: bool) -> bool {
    if separate && bytes.first().is_some_and(|&b| b > b' ') {
        lines.push(Vec::new());
    }
    let full = full_link(&[bytes]);
    lines.push(bytes.to_vec());
    full
}

/// A full last row continues onto the next nonblank row in an OTL file.
pub(crate) fn append_link(lines: &mut Vec<Vec<u8>>, link: &[u8], separate: bool) -> bool {
    if separate {
        lines.push(Vec::new());
    }
    lines.extend(cut(link));
    lines
        .last()
        .is_some_and(|line| line.len() == MAX_LINE_CHARS)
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

/// A URL as the lines a note can hold: cut after each `MAX_LINE_CHARS`
/// characters, so that all its lines but the last are full and `urls` reads
/// them as one again. SKPlus shows the same lines and leaves them as they are.
pub fn cut(url: &[u8]) -> Vec<Vec<u8>> {
    url.chunks(MAX_LINE_CHARS).map(<[u8]>::to_vec).collect()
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

    #[test]
    fn a_url_cut_into_full_lines_is_read_as_one() {
        let long = format!("https://a.example/{}", "x".repeat(600));
        let lines = cut(long.as_bytes());
        assert_eq!(
            lines.iter().map(Vec::len).collect::<Vec<_>>(),
            [
                MAX_LINE_CHARS,
                MAX_LINE_CHARS,
                long.len() - 2 * MAX_LINE_CHARS
            ]
        );
        let all = urls(&lines);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].text, long);
        assert_eq!(all[0].parts.len(), 3);
        assert_eq!(all[0].parts[2], (2, 0..long.len() - 2 * MAX_LINE_CHARS));

        // Text before it on its first line, and text after it on its last.
        let mut note = vec![b"see ".to_vec(), b"more".to_vec()];
        note[0].extend_from_slice(&long.as_bytes()[..MAX_LINE_CHARS - 4]);
        note.insert(1, long.as_bytes()[MAX_LINE_CHARS - 4..].to_vec());
        note[1].extend_from_slice(b" and so on");
        assert_eq!(found_bytes(&note), std::slice::from_ref(&long));

        // A line that is not full ends it, and so does a next line that
        // starts with a space or has nothing.
        let short = &long[..MAX_LINE_CHARS - 1];
        assert_eq!(found(&[short, "tail"]), [short]);
        let full = &long[..MAX_LINE_CHARS];
        assert_eq!(found(&[full, " tail"]), [full]);
        assert_eq!(found(&[full, ""]), [full]);
        assert_eq!(found(&[full]), [full]);
        // The cost: a URL that just fills its line takes the next word along.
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
}
