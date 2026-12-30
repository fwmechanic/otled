//! WikiWords, which SKPlus knows nothing of: a word with two or more ASCII capitals and a lowercase letter
//! in it (`WikiWord`, `OtL`) names the headline that begins with it, and
//! wherever else the word stands it is a link to that headline. Nothing of it
//! is in the file: a link is a word, and where it leads is found by looking.

use crate::url;
use std::ops::Range;

/// A word's character: a letter or a digit. Of code page 437's letters only
/// the plain ones count, so an accented letter ends a word.
fn in_word(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// Whether a word is a WikiWord: it has two or more ASCII capitals and a lowercase letter. Capitals count
/// in telling two apart as well: `OtL` is not `Otl`.
pub fn is_wiki(word: &[u8]) -> bool {
    word.iter().any(u8::is_ascii_lowercase)
        && word
            .iter()
            .filter(|b| b.is_ascii_uppercase())
            .take(2)
            .count()
            >= 2
}

/// The words of a line, each a run of letters and digits: where they are.
fn words(line: &[u8]) -> Vec<Range<usize>> {
    let mut words = Vec::new();
    let mut at = 0;
    while at < line.len() {
        if !in_word(line[at]) {
            at += 1;
            continue;
        }
        let end = (at..line.len())
            .find(|&i| !in_word(line[i]))
            .unwrap_or(line.len());
        words.push(at..end);
        at = end;
    }
    words
}

/// The WikiWords in some lines, which are a headline's text or the lines of
/// a note: the line and the columns of each. A word inside a URL or the path
/// of a file belongs to that, and is none.
pub fn wiki_words<L: AsRef<[u8]>>(lines: &[L]) -> Vec<(usize, Range<usize>)> {
    outside_links(lines, &url::urls(lines))
}

pub(crate) fn outside_links<L: AsRef<[u8]>>(
    lines: &[L],
    urls: &[url::Url],
) -> Vec<(usize, Range<usize>)> {
    let mut parts = urls.iter().flat_map(url::Url::spans).peekable();
    let mut in_url = |row, word: &Range<usize>| {
        while parts
            .peek()
            .is_some_and(|(r, span)| *r < row || (*r == row && span.end <= word.start))
        {
            parts.next();
        }
        parts
            .peek()
            .is_some_and(|(r, span)| *r == row && span.start < word.end)
    };
    let mut found = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        let line = line.as_ref();
        for word in words(line) {
            if is_wiki(&line[word.clone()]) && !in_url(n, &word) {
                found.push((n, word));
            }
        }
    }
    found
}

/// Where the word is that a headline begins with, if that is a WikiWord: the
/// first run of letters and digits in its text. The headline is then that
/// word's own, the one its links lead to.
pub fn name_at(text: &[u8]) -> Option<Range<usize>> {
    let start = text.iter().position(u8::is_ascii_alphanumeric)?;
    let end = start
        + text[start..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric())
            .count();
    if !is_wiki(&text[start..end]) {
        return None;
    }
    if url::urls(&[text]).iter().any(|link| link.at(0, start)) {
        return None;
    }
    Some(start..end)
}

/// The WikiWord that a headline begins with, if it begins with one.
pub fn name(text: &[u8]) -> Option<&[u8]> {
    name_at(text).map(|at| &text[at])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(line: &str) -> Vec<&str> {
        let words = wiki_words(&[line]);
        words.into_iter().map(|(_, at)| &line[at]).collect()
    }

    /// Two capitals and a lowercase letter can appear in any order.
    /// Digits belong to the word. Other nonletters end it.
    #[test]
    fn what_is_a_wiki_word_and_what_is_not() {
        assert_eq!(
            found("WikiWord and OTL, a PDF: myConfigAPI x2FA"),
            ["WikiWord", "myConfigAPI", "x2FA"]
        );
        assert_eq!(found("Otl otl One two A b I"), [""; 0]);
        // A file's name is two words, and so is a word with a hyphen.
        assert_eq!(found("NOTES.OTL Big-ABC"), [""; 0]);
        assert!(!is_wiki(b"OTL") && is_wiki(b"iOS") && !is_wiki(b"Otl") && !is_wiki(b""));
    }

    /// A word inside a URL or a path belongs to that.
    #[test]
    fn a_word_in_a_url_is_no_wiki_word() {
        assert_eq!(
            found("see https://github.com/OpenAI/API and OpenAI"),
            ["OpenAI"]
        );
        // A label before a link is part of that link too.
        assert_eq!(
            found("[OpenAI] https://a.example/API and OpenAI"),
            ["OpenAI"]
        );
        assert_eq!(name(b"[OpenAI] https://a.example/API"), None);
        assert_eq!(found("in ~/SKPLUS/NOTES.OTL or /tmp/XY but A/BcC"), ["BcC"]);
        // In a note, a legacy URL cut into 248-byte lines is one URL still.
        let long = format!("https://a.example/{}", "Xy".repeat(200));
        let mut lines: Vec<Vec<u8>> = long
            .as_bytes()
            .chunks(url::LEGACY_CUT_LINE)
            .map(<[u8]>::to_vec)
            .collect();
        assert!(lines.len() > 1);
        lines.push(b"and XyY".to_vec());
        let last = lines.len() - 1;
        assert_eq!(wiki_words(&lines), [(last, 4..7)]);
    }

    /// A headline is the word's that it begins with.
    #[test]
    fn the_word_a_headline_begins_with() {
        assert_eq!(name(b"OTL file format"), None);
        assert_eq!(name(b"HTtp://example.org"), None);
        assert_eq!(name(b"OtL file format"), Some(&b"OtL"[..]));
        assert_eq!(name(b"  (OpenAI) notes"), Some(&b"OpenAI"[..]));
        assert_eq!(name_at(b"  (OpenAI) notes"), Some(3..9));
        assert_eq!(name(b"the OTL format"), None);
        assert_eq!(name(b"Otl"), None);
        assert_eq!(name(b"~/OTL/notes"), None);
        assert_eq!(name(b""), None);
    }
}
