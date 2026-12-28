//! The .OTL file: reading it into records and a tree, and writing a tree back.

use serde::Serialize;
use std::io;

// The .OTL layout as SideKick Plus 1.00A reads and writes it. The details, and the
// evidence for each of them, are in about_skplus/otl_file_format.md.

/// Every outline starts with the word 931Ah.
pub const MAGIC: [u8; 2] = [0x1a, 0x93];
/// Ends a section. SKPlus looks for it only where a record would start.
pub const SECTION_END: u8 = 0x1a;
/// Ends a headline's text. SKPlus writes FF, but it also takes any byte below 10h as
/// the end, and keeps whichever byte it found.
pub const TEXT_END: u8 = 0xff;
/// In a headline's text: the next byte is a character as it stands.
pub const TEXT_ESCAPE: u8 = 0x80;
/// SKPlus drops what a headline has beyond this many characters.
pub const MAX_TEXT_CHARS: usize = 254;

// Attribute bits
pub const A_NOTE: u8 = 0x80; // a note follows the record (u16 length, then its bytes)
pub const A_NOINDENT: u8 = 0x40; // shown at the left edge, whatever its level
pub const A_CURSOR: u8 = 0x20; // the cursor was on this headline at the save
pub const A_SIBFOLLOWS: u8 = 0x08; // a later headline is its sibling; SKPlus works it out again on load
pub const A_MARKED: u8 = 0x04; // part of the marked block
pub const A_KNOWN: u8 = A_NOTE | A_NOINDENT | A_CURSOR | A_SIBFOLLOWS | A_MARKED;

/// In the open word: set = open (the sub-headlines show), clear = closed.
pub const OPEN_BIT: u16 = 0x0001;
pub const WORD_OPEN: u16 = 0xffff;
pub const WORD_CLOSED: u16 = 0xfffe;

#[derive(Debug, Clone)]
pub struct Rec {
    pub text: String,
    /// The text as its characters stand in the file, one byte each (code page 437
    /// in SKPlus's own files), unpacked.
    pub chars: Vec<u8>,
    pub delta: i16, // level change from the record before: >0 child, 0 sibling, <0 that many levels up
    pub attr: u8,   // raw attribute bits
    pub open_word: u16, // raw open word (FFFF open, FFFE closed)
    pub term: u8,   // the byte that ended the text (FF in all that SKPlus writes)
    pub note: Option<String>,
    pub flags: Flags,

    // Byte offsets (for --offsets)
    pub off_text: usize,       // first text byte
    pub len_text: usize,       // text byte count as stored (before the terminator)
    pub off_terminator: usize, // the byte that ends the text
    pub off_attr: usize,       // attr byte
    pub off_open: usize,       // first of the 2 open-word bytes
    pub off_delta: usize,      // first of the 2 delta bytes
    pub off_note_len: Option<usize>,
    pub off_note: Option<usize>,

    // Raw note length from file (u16), independent of --enc decoding (0 if no note)
    pub note_len: usize,
}

impl Rec {
    pub fn collapsed(&self) -> bool {
        self.open_word & OPEN_BIT == 0
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Flags {
    pub has_note: bool,         // attr & 0x80
    pub no_indent: bool,        // attr & 0x40
    pub cursor: bool,           // attr & 0x20
    pub has_next_sibling: bool, // attr & 0x08
    pub marked: bool,           // attr & 0x04
}

#[derive(Debug, Clone, Serialize)]
pub struct Node {
    pub text: String,
    pub note: Option<String>,
    pub collapsed: bool,
    pub flags: Flags,
    // The next two are kept for the writer.
    #[serde(skip)]
    pub open_word: u16, // as read; `collapsed` decides bit 0 when writing
    #[serde(skip)]
    pub term: u8,
    pub children: Vec<Node>,
}

/// A parsed file.
pub struct Outline {
    /// The headlines in file order. The root record that precedes them is left out.
    pub recs: Vec<Rec>,
    /// Where the file departs from what SKPlus writes (shown by --validate).
    pub anomalies: Vec<String>,
}

pub const ENCODINGS: [&str; 4] = ["cp437", "latin1", "ascii", "utf8"];

pub fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

pub fn cut_short(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, msg)
}

/// Code page 437, upper half: what the bytes 80h-FFh show as on the PC.
#[rustfmt::skip]
pub const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', // 80
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', // 90
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', // A0
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', // B0
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', // C0
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀', // D0
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', // E0
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}', // F0
];

/// Turn the bytes of a headline or a note into a string. Bytes below 80h stay as they
/// are in every encoding, so the line ends and tabs of a note survive.
pub fn decode_bytes(bytes: &[u8], enc: &str) -> String {
    match enc {
        "utf8" => String::from_utf8_lossy(bytes).to_string(),
        "latin1" => bytes.iter().map(|&b| b as char).collect(),
        "ascii" => bytes.iter().map(|&b| (b & 0x7f) as char).collect(),
        _ => bytes
            .iter()
            .map(|&b| match b {
                0x80..=0xff => CP437_HIGH[usize::from(b - 0x80)],
                _ => b as char,
            })
            .collect(),
    }
}

/// A headline's text as it comes out of the file.
pub struct TextRead {
    /// The characters, unpacked.
    pub bytes: Vec<u8>,
    /// Index of the byte that ended the text.
    pub end: usize,
    /// Spaces stored as a plain 20h that SKPlus's writer normally folds into the
    /// character before. It leaves one plain when the headline's text straddles two
    /// pages of its text heap.
    pub plain_spaces: usize,
}

fn ends_text(byte: u8) -> bool {
    byte == TEXT_END || byte < 0x10
}

/// Unpack a headline's text the way SKPlus's reader does: 80h takes the next byte as
/// it stands, a byte above 80h is a character with a space after it, FFh or a byte
/// below 10h ends the text.
pub fn read_text(buf: &[u8], start: usize) -> io::Result<TextRead> {
    let mut bytes = Vec::new();
    let mut plain_spaces = 0;
    let mut foldable = false; // the byte before could have taken a folded space
    let mut i = start;
    loop {
        let b = *buf
            .get(i)
            .ok_or_else(|| cut_short("the file ends inside a headline's text"))?;
        if ends_text(b) {
            return Ok(TextRead {
                bytes,
                end: i,
                plain_spaces,
            });
        }
        i += 1;
        if b == TEXT_ESCAPE {
            let literal = *buf
                .get(i)
                .ok_or_else(|| cut_short("the file ends inside a headline's text"))?;
            i += 1;
            bytes.push(literal);
            foldable = false;
        } else if b > TEXT_ESCAPE {
            bytes.push(b & 0x7f);
            bytes.push(b' ');
            foldable = false;
        } else {
            if b == b' ' && foldable {
                plain_spaces += 1;
            }
            bytes.push(b);
            foldable = true;
        }
    }
}

/// Read records up to the 1A that closes a section. Returns them with the index just
/// past that 1A.
pub fn read_section(buf: &[u8], mut i: usize, enc: &str) -> io::Result<(Vec<Rec>, usize)> {
    let mut recs = Vec::<Rec>::new();
    loop {
        match buf.get(i) {
            None => {
                return Err(cut_short(
                    "the file ends before the closing 1A (an unfinished write?)",
                ))
            }
            Some(&SECTION_END) => return Ok((recs, i + 1)),
            Some(_) => {}
        }

        let t = read_text(buf, i)?;
        let k = t.end;
        // The terminator is followed by attr (1), open word (2) and delta (2).
        if k + 6 > buf.len() {
            return Err(cut_short("the file ends inside a record"));
        }
        let attr = buf[k + 1];
        let open_word = u16::from_le_bytes([buf[k + 2], buf[k + 3]]);
        let delta = i16::from_le_bytes([buf[k + 4], buf[k + 5]]);

        let off_text = i;
        i = k + 6;

        // Optional note
        let mut note: Option<String> = None;
        let mut off_note_len: Option<usize> = None;
        let mut off_note: Option<usize> = None;
        let mut note_len: usize = 0;

        if (attr & A_NOTE) != 0 {
            if i + 2 > buf.len() {
                return Err(cut_short("the file ends inside a note's length"));
            }
            off_note_len = Some(i);
            let nlen = usize::from(u16::from_le_bytes([buf[i], buf[i + 1]]));
            i += 2;
            if i + nlen > buf.len() {
                return Err(cut_short("the file ends inside a note"));
            }
            off_note = Some(i);
            note_len = nlen;
            note = Some(decode_bytes(&buf[i..i + nlen], enc));
            i += nlen;
        }

        recs.push(Rec {
            text: decode_bytes(&t.bytes, enc),
            chars: t.bytes,
            delta,
            attr,
            open_word,
            term: buf[k],
            note,
            flags: Flags {
                has_note: (attr & A_NOTE) != 0,
                no_indent: (attr & A_NOINDENT) != 0,
                cursor: (attr & A_CURSOR) != 0,
                has_next_sibling: (attr & A_SIBFOLLOWS) != 0,
                marked: (attr & A_MARKED) != 0,
            },
            off_text,
            len_text: k - off_text,
            off_terminator: k,
            off_attr: k + 1,
            off_open: k + 2,
            off_delta: k + 4,
            off_note_len,
            off_note,
            note_len,
        });
    }
}

/// A file is the magic word and two sections, each closed by 1A. SKPlus writes the
/// first one empty and throws away whatever it reads there; the second holds the
/// outline: a root record with no text, then one record per headline.
pub fn parse_otl(buf: &[u8], enc: &str) -> io::Result<Outline> {
    if buf.len() < 2 || buf[..2] != MAGIC {
        return Err(invalid(
            if buf.len() >= 2 && (buf[..2] == [0x41, 0x1a] || buf[..2] == [0x93, 0x1a]) {
                "a scrambled outline (it starts with 41 1A or 93 1A): SKPlus reads these, this tool does not"
            } else {
                "not an outline (it does not start with 1A 93)"
            },
        ));
    }
    let mut anomalies = Vec::<String>::new();

    let (first, i) = read_section(buf, 2, enc)?;
    if !first.is_empty() {
        anomalies.push(format!(
            "the first section holds {} record(s); SKPlus writes it empty and discards what it reads there",
            first.len()
        ));
    }

    let (mut recs, end) = read_section(buf, i, enc)?;
    if !recs.is_empty() {
        let root = recs.remove(0);
        let usual = root.len_text == 0
            && root.term == TEXT_END
            && root.attr == 0
            && root.open_word == WORD_OPEN
            && root.delta == -1;
        if !usual {
            anomalies
                .push("the root record (the first one) is not the empty one SKPlus writes".into());
        }
    }
    if end < buf.len() {
        anomalies.push(format!(
            "{} byte(s) follow the outline's closing 1A",
            buf.len() - end
        ));
    }

    Ok(Outline { recs, anomalies })
}

/// Depth of each headline, 0 for the top level, by SKPlus's rule: a positive delta
/// makes a child of the headline before, zero a sibling, and a negative one climbs
/// that many levels (never above the top) before adding a sibling.
pub fn depths(recs: &[Rec]) -> Vec<usize> {
    let mut out = Vec::with_capacity(recs.len());
    let mut prev: Option<usize> = None;
    for r in recs {
        let depth = match prev {
            None => 0,
            Some(p) if r.delta > 0 => p + 1,
            Some(p) => p.saturating_sub(usize::from(r.delta.unsigned_abs())),
        };
        out.push(depth);
        prev = Some(depth);
    }
    out
}

/// Whether another child of the same parent occurs later. Each new
/// headline ends the previous branch at its level and all deeper levels.
pub fn sibling_flags(levels: impl IntoIterator<Item = usize>) -> Vec<bool> {
    let mut flags = Vec::new();
    let mut path: Vec<usize> = Vec::new();
    for level in levels {
        if let Some(&previous) = path.get(level) {
            flags[previous] = true;
        }
        path.truncate(level);
        path.push(flags.len());
        flags.push(false);
    }
    flags
}

pub fn build_tree(recs: &[Rec]) -> Vec<Node> {
    // Build from the leaves up. No recursive walk or repeated traversal
    // from the root, even when every headline is a child of the last.
    let mut levels = vec![Vec::new()];
    for (r, depth) in recs.iter().zip(depths(recs)).rev() {
        let mut children = if levels.len() > depth + 1 {
            levels.pop().unwrap()
        } else {
            Vec::new()
        };
        children.reverse();
        levels.resize_with(depth + 1, Vec::new);
        levels[depth].push(Node {
            text: r.text.clone(),
            note: r.note.clone(),
            collapsed: r.collapsed(),
            flags: r.flags.clone(),
            open_word: r.open_word,
            term: r.term,
            children,
        });
    }
    let mut top = levels.pop().unwrap();
    top.reverse();
    top
}

impl Drop for Node {
    fn drop(&mut self) {
        let mut pending = std::mem::take(&mut self.children);
        while let Some(mut node) = pending.pop() {
            pending.append(&mut node.children);
        }
    }
}

// Encode helpers to write .OTL from a Node tree

/// The reverse of decode_bytes; a character the encoding lacks becomes '?'.
pub fn encode_str(s: &str, enc: &str) -> Vec<u8> {
    match enc {
        "utf8" => s.as_bytes().to_vec(),
        "latin1" => s
            .chars()
            .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
            .collect(),
        "ascii" => s
            .chars()
            .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
            .collect(),
        _ => s
            .chars()
            .map(|c| {
                if c.is_ascii() {
                    c as u8
                } else {
                    CP437_HIGH
                        .iter()
                        .position(|&h| h == c)
                        .map_or(b'?', |p| 0x80 + p as u8)
                }
            })
            .collect(),
    }
}

/// Pack a headline's characters the way SKPlus's writer does: a space goes into the
/// high bit of the plain character before it, and a character that would read as
/// something else (below 10h, 7Fh and above) gets 80h in front of it.
///
/// Two departures, both read back correctly by SKPlus: no space is folded into an
/// escaped character (SKPlus does, and then reads a different character back), and a
/// leading 1Ah is escaped (SKPlus writes it bare, and then takes it for the end of
/// the outline).
pub fn encode_text(chars: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(chars.len());
    let mut foldable = false; // the last byte written can take a space in its high bit
    for (n, &c) in chars.iter().enumerate() {
        if c == b' ' && foldable {
            *out.last_mut().expect("foldable implies a byte") |= 0x80;
            foldable = false;
        } else if !(0x10..0x7f).contains(&c) || (n == 0 && c == SECTION_END) {
            out.push(TEXT_ESCAPE);
            out.push(c);
            foldable = false;
        } else {
            out.push(c);
            foldable = true;
        }
    }
    out
}

pub fn push_record(
    buf: &mut Vec<u8>,
    text: &[u8],
    term: u8,
    attr: u8,
    open_word: u16,
    delta: i16,
    note: Option<&[u8]>,
) -> io::Result<()> {
    if !ends_text(term) {
        return Err(invalid("invalid .OTL headline terminator"));
    }
    let length = u16::try_from(note.unwrap_or_default().len())
        .map_err(|_| invalid("note is too long for an .OTL file"))?;
    buf.extend(encode_text(text));
    buf.push(term);
    buf.push(if note.is_some() {
        attr | A_NOTE
    } else {
        attr & !A_NOTE
    });
    buf.extend_from_slice(&open_word.to_le_bytes());
    buf.extend_from_slice(&delta.to_le_bytes());
    if let Some(note) = note {
        buf.extend_from_slice(&length.to_le_bytes());
        buf.extend_from_slice(note);
    }
    Ok(())
}

/// Both traversal orders supply the cursor bit and the sibling relation.
/// The file envelope, shape flags and level deltas have one representation.
pub(crate) struct OtlWriter {
    buf: Vec<u8>,
    previous: Option<usize>,
}

pub(crate) struct Record<'a> {
    pub text: &'a [u8],
    pub note: Option<&'a [u8]>,
    pub term: u8,
    pub open_word: u16,
    pub open: bool,
    pub no_indent: bool,
    pub marked: bool,
    pub cursor: bool,
    pub sibling: bool,
    pub level: usize,
}

/// The invisible root before the first headline is one level above it.
pub(crate) fn level_delta(previous: Option<usize>, level: usize) -> Option<i16> {
    let from = previous.map_or(-1, |n| n as i128);
    i16::try_from(level as i128 - from).ok()
}

impl OtlWriter {
    pub fn new() -> Self {
        let mut buf = MAGIC.to_vec();
        buf.push(SECTION_END);
        push_record(&mut buf, b"", TEXT_END, 0, WORD_OPEN, -1, None).expect("empty root");
        Self {
            buf,
            previous: None,
        }
    }
    pub fn record(&mut self, r: Record<'_>) -> io::Result<()> {
        let mut attr = 0;
        for (on, bit) in [
            (r.no_indent, A_NOINDENT),
            (r.cursor, A_CURSOR),
            (r.sibling, A_SIBFOLLOWS),
            (r.marked, A_MARKED),
        ] {
            if on {
                attr |= bit;
            }
        }
        let open = if r.open {
            r.open_word | OPEN_BIT
        } else {
            r.open_word & !OPEN_BIT
        };
        let delta = level_delta(self.previous, r.level)
            .ok_or_else(|| invalid("level change too large for an .OTL file"))?;
        push_record(&mut self.buf, r.text, r.term, attr, open, delta, r.note)?;
        self.previous = Some(r.level);
        Ok(())
    }
    pub fn finish(mut self) -> Vec<u8> {
        self.buf.push(SECTION_END);
        self.buf
    }
}

/// Write a tree as SKPlus would save it: magic, the empty first section, the root
/// record, then the headlines depth first. The note and sibling bits come from the
/// tree's shape; cursor, mark, no-indent and the open word come from each node.
pub fn serialize_tree_to_otl(nodes: &[Node], enc: &str) -> io::Result<Vec<u8>> {
    let mut writer = OtlWriter::new();
    let mut pending = vec![nodes.iter()];
    while let Some(siblings) = pending.last_mut() {
        let Some(n) = siblings.next() else {
            pending.pop();
            continue;
        };
        writer.record(Record {
            text: &encode_str(&n.text, enc),
            note: n.note.as_ref().map(|s| encode_str(s, enc)).as_deref(),
            term: n.term,
            open_word: n.open_word,
            open: !n.collapsed,
            no_indent: n.flags.no_indent,
            marked: n.flags.marked,
            cursor: n.flags.cursor,
            sibling: siblings.len() > 0,
            level: pending.len() - 1,
        })?;
        if !n.children.is_empty() {
            pending.push(n.children.iter());
        }
    }
    Ok(writer.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An outline that SideKick Plus 1.00A itself loaded and saved back byte for byte
    /// (in DOSBox, with the hidden marks displayed first). It exercises every part of
    /// the format; about_skplus/otl_file_format.md lists what is in it.
    const SKPLUS_FEATURES: &[u8] = include_bytes!("../testdata/skplus_features.OTL");

    // One record, text packed as SKPlus packs it and ended with FF.
    fn rec_bytes(text: &str, attr: u8, open_word: u16, delta: i16, note: Option<&[u8]>) -> Vec<u8> {
        let mut v = Vec::new();
        push_record(
            &mut v,
            text.as_bytes(),
            TEXT_END,
            attr,
            open_word,
            delta,
            note,
        )
        .unwrap();
        v
    }

    // A whole file: magic, the empty first section, the root record, the given
    // headline records and the closing 1A.
    fn otl_file(records: Vec<Vec<u8>>) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(MAGIC);
        v.push(SECTION_END);
        v.extend(rec_bytes("", 0x00, WORD_OPEN, -1, None));
        for r in records {
            v.extend(r);
        }
        v.push(SECTION_END);
        v
    }

    // What a record says, without where it sits in the file.
    fn essence(recs: &[Rec]) -> Vec<(String, u8, u16, u8, i16, Option<String>)> {
        recs.iter()
            .map(|r| {
                (
                    r.text.clone(),
                    r.attr,
                    r.open_word,
                    r.term,
                    r.delta,
                    r.note.clone(),
                )
            })
            .collect()
    }

    #[test]
    fn parse_and_build_tree_basic() {
        // Parent, then Child1 with a note one level down, then Child2 as its sibling
        let parent = rec_bytes("Parent", 0x00, WORD_OPEN, 1, None);
        let note_text = b"Line1\r\nLine2"; // CRLF normalized later
        let child1 = rec_bytes(
            "Child1",
            A_NOTE | A_SIBFOLLOWS,
            WORD_OPEN,
            1,
            Some(note_text),
        );
        let child2 = rec_bytes("Child2", 0x00, WORD_OPEN, 0, None);
        let buf = otl_file(vec![parent, child1, child2]);

        let outline = parse_otl(&buf, "latin1").expect("parse otl");
        let recs = &outline.recs;
        assert!(outline.anomalies.is_empty(), "{:?}", outline.anomalies);
        assert_eq!(recs.len(), 3, "the root record is not a headline");
        assert!(recs[1].flags.has_note);
        assert_eq!(recs[1].note.as_deref().unwrap(), "Line1\r\nLine2");

        let tree = build_tree(recs);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].text, "Parent");
        assert_eq!(tree[0].children.len(), 2);
        assert_eq!(tree[0].children[0].text, "Child1");
        assert_eq!(tree[0].children[1].text, "Child2");
    }

    #[test]
    fn ascii_encoding_replaces_each_non_ascii_character_once() {
        assert_eq!(encode_str("Café π", "ascii"), b"Caf? ?");
    }

    #[test]
    fn records_derive_the_note_flag_and_validate_the_terminator_before_writing() {
        let mut buf = Vec::new();
        for (attr, note) in [(A_NOTE, None), (0, Some(&b""[..])), (0, Some(&b"body"[..]))] {
            push_record(&mut buf, b"x", 0, attr, WORD_OPEN, 0, note).unwrap();
        }
        let len = buf.len();
        for term in [0x10, SECTION_END, TEXT_ESCAPE, 0xfe] {
            assert!(push_record(&mut buf, b"x", term, 0, WORD_OPEN, 0, None).is_err());
            assert_eq!(buf.len(), len);
        }
        buf.push(SECTION_END);
        let (records, end) = read_section(&buf, 0, "cp437").unwrap();
        assert_eq!(end, buf.len());
        assert_eq!(
            records
                .iter()
                .map(|r| r.note.as_deref())
                .collect::<Vec<_>>(),
            [None, Some(""), Some("body")]
        );
    }

    #[test]
    fn oversized_notes_fail_before_appending_a_partial_record() {
        let mut buf = Vec::new();
        let note = vec![0; usize::from(u16::MAX) + 1];
        assert!(push_record(&mut buf, b"", TEXT_END, A_NOTE, WORD_OPEN, 1, Some(&note)).is_err());
        assert!(buf.is_empty());
    }

    #[test]
    fn both_writers_agree_on_recorded_outlines() {
        for case in std::fs::read_dir("testdata/cases").unwrap() {
            for name in ["in.OTL", "out.OTL"] {
                let path = case.as_ref().unwrap().path().join(name);
                if !path.exists() {
                    continue;
                }
                let buf = std::fs::read(&path).unwrap();
                let parsed = parse_otl(&buf, "cp437").unwrap();
                let tree = serialize_tree_to_otl(&build_tree(&parsed.recs), "cp437").unwrap();
                assert!(editor_agrees(&buf, &tree), "{}", path.display());
            }
        }
    }

    // A fresh editor puts its cursor on the first headline. The decoder
    // preserves all cursor bits exactly as recorded.
    fn editor_agrees(buf: &[u8], tree: &[u8]) -> bool {
        let edited = crate::outline::Editor::from_otl(buf)
            .unwrap()
            .to_otl()
            .unwrap();
        let mut expected = tree.to_vec();
        for (i, r) in parse_otl(tree, "cp437").unwrap().recs.iter().enumerate() {
            expected[r.off_attr] &= !A_CURSOR;
            if i == 0 {
                expected[r.off_attr] |= A_CURSOR;
            }
        }
        edited == expected
    }

    #[test]
    fn roundtrip_tree_to_otl_and_back() {
        let parent = rec_bytes("Parent", 0x00, WORD_OPEN, 1, None);
        let child1 = rec_bytes(
            "Child1",
            A_NOTE | A_SIBFOLLOWS,
            WORD_OPEN,
            1,
            Some(b"Line1\r\nLine2"),
        );
        let child2 = rec_bytes("Child2", 0x00, WORD_CLOSED, 0, None);
        let buf = otl_file(vec![parent, child1, child2]);

        let tree = build_tree(&parse_otl(&buf, "latin1").expect("parse otl").recs);
        assert_eq!(serialize_tree_to_otl(&tree, "latin1").unwrap(), buf);
    }

    // Generates a sample .OTL from a small tree and writes it to a temp dir.
    // Run manually: cargo test generate_sample_tree_otl -- --ignored --nocapture
    #[test]
    #[ignore]
    fn generate_sample_tree_otl() {
        use std::path::PathBuf;
        // Create a tree by parsing some bytes, then re-serialize via our serializer
        let a = rec_bytes("Demo", A_CURSOR | A_SIBFOLLOWS, WORD_OPEN, 1, None);
        let intro = rec_bytes(
            "Intro",
            A_NOTE,
            WORD_OPEN,
            0,
            Some(b"Created by tests\r\nEnjoy!"),
        );
        let tasks = rec_bytes("Tasks", 0x00, WORD_OPEN, 1, None);
        let item1 = rec_bytes("Item1", A_SIBFOLLOWS, WORD_OPEN, 1, None);
        let item2 = rec_bytes("Item2", 0x00, WORD_OPEN, 0, None);
        let buf = otl_file(vec![a, intro, tasks, item1, item2]);
        let recs = parse_otl(&buf, "latin1").expect("parse otl").recs;
        let tree = build_tree(&recs);

        let out_bytes = serialize_tree_to_otl(&tree, "latin1").unwrap();

        // Use target tmpdir for test outputs
        let mut out =
            PathBuf::from(std::env::var("CARGO_TARGET_TMPDIR").unwrap_or_else(|_| "target".into()));
        out.push("roundtrip-demo.SKP.OTL");
        std::fs::create_dir_all(out.parent().unwrap()).ok();
        std::fs::write(&out, &out_bytes).expect("write sample .OTL");
        println!("Wrote sample .OTL to {}", out.display());
    }

    #[test]
    fn deltas_place_headlines_as_skplus_does() {
        // A
        //   B   (+3: any positive delta is one level down)
        // C     (-1)
        // D     (-5: never above the top level)
        //   E   (+1)
        //   F   (0)
        let buf = otl_file(vec![
            rec_bytes("A", 0x00, WORD_OPEN, 1, None),
            rec_bytes("B", 0x00, WORD_OPEN, 3, None),
            rec_bytes("C", 0x00, WORD_OPEN, -1, None),
            rec_bytes("D", 0x00, WORD_OPEN, -5, None),
            rec_bytes("E", 0x00, WORD_OPEN, 1, None),
            rec_bytes("F", 0x00, WORD_OPEN, 0, None),
        ]);
        let recs = parse_otl(&buf, "latin1").expect("parse otl").recs;
        assert_eq!(depths(&recs), vec![0, 1, 0, 0, 1, 1]);

        let tree = build_tree(&recs);
        let names = |nodes: &[Node]| nodes.iter().map(|n| n.text.clone()).collect::<Vec<_>>();
        assert_eq!(names(&tree), ["A", "C", "D"]);
        assert_eq!(names(&tree[0].children), ["B"]);
        assert_eq!(names(&tree[2].children), ["E", "F"]);
    }

    #[test]
    fn text_packing_matches_skplus() {
        // (characters, bytes as SKPlus 1.00A wrote them)
        let cases: [(&[u8], &[u8]); 6] = [
            (b"hi there", b"h\xe9there"),
            // Only the character before a space carries it; a second space stands alone,
            // and a third goes into the second (A0h is two spaces).
            (
                b"  lead and  double   triple",
                b"\xa0lea\xe4an\xe4 doubl\xe5\xa0triple",
            ),
            // Box-drawing characters are escaped, and take no space.
            (
                b"box \xc4\xc4\xb3\xda\xbf end",
                b"bo\xf8\x80\xc4\x80\xc4\x80\xb3\x80\xda\x80\xbf end",
            ),
            (b"tab\there", b"tab\x80\x09here"),
            (b"", b""),
            (b"trailing ", b"trailin\xe7"),
        ];
        for (chars, packed) in cases {
            assert_eq!(encode_text(chars), packed, "packing {:?}", chars);
            let mut stored = packed.to_vec();
            stored.push(TEXT_END);
            let t = read_text(&stored, 0).expect("read text");
            assert_eq!(t.bytes, chars, "unpacking {:?}", packed);
            assert_eq!(t.end, packed.len());
            assert_eq!(t.plain_spaces, 0);
        }

        // A leading 1Ah must not read as the end of the outline.
        assert_eq!(encode_text(b"\x1a x"), b"\x80\x1a x");
        // The space SKPlus leaves plain at a page boundary of its text heap reads the same.
        let t = read_text(b"paper size\xff", 0).expect("read text");
        assert_eq!(t.bytes, b"paper size");
        assert_eq!(t.plain_spaces, 1);
    }

    #[test]
    fn cp437_maps_every_byte_both_ways() {
        let all: Vec<u8> = (0..=255u8).collect();
        let s = decode_bytes(&all, "cp437");
        assert_eq!(s.chars().count(), 256);
        assert_eq!(encode_str(&s, "cp437"), all);
        assert_eq!(decode_bytes(b"\xda\xc4\xbf\xb3\xf0\xe1", "cp437"), "┌─┐│≡ß");
    }

    #[test]
    fn skplus_fixture_reads_and_writes_back_byte_for_byte() {
        let outline = parse_otl(SKPLUS_FEATURES, "cp437").expect("parse fixture");
        assert!(outline.anomalies.is_empty(), "{:?}", outline.anomalies);
        let recs = &outline.recs;

        let texts: Vec<&str> = recs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "alpha one",
                "kid a flag40",
                "kid b term05",
                "beta closed",
                "hidden 1",
                "hidden 2 marked",
                "box ──│┌┐ end",
                "  lead and  double   triple",
                "noted",
                "gamma marked",
            ]
        );
        assert_eq!(depths(recs), vec![0, 1, 1, 0, 1, 1, 0, 0, 0, 0]);

        assert!(recs[0].flags.cursor);
        assert_eq!(recs[0].open_word, 0xfffd, "bit 0 set: open");
        assert!(!recs[0].collapsed());
        assert!(recs[1].flags.no_indent);
        assert_eq!(recs[2].term, 0x05);
        assert!(recs[3].collapsed());
        assert!(recs[5].flags.marked && recs[9].flags.marked);
        assert_eq!(recs[8].note.as_deref(), Some("line1\r\nline2"));
        assert_eq!(recs.iter().filter(|r| r.flags.cursor).count(), 1);

        let tree = build_tree(recs);
        assert_eq!(
            serialize_tree_to_otl(&tree, "cp437").unwrap(),
            SKPLUS_FEATURES
        );
    }

    #[test]
    fn reads_what_skplus_reads_and_says_what_is_odd() {
        // Records in the first section are discarded; so SKPlus does.
        let mut buf = Vec::new();
        buf.extend(MAGIC);
        buf.extend(rec_bytes("", 0x00, WORD_OPEN, -1, None));
        buf.extend(rec_bytes("ghost", 0x00, WORD_OPEN, 1, None));
        buf.push(SECTION_END);
        buf.extend(rec_bytes("", 0x00, WORD_OPEN, -1, None));
        buf.extend(rec_bytes("real", A_CURSOR, WORD_OPEN, 1, None));
        buf.push(SECTION_END);
        let outline = parse_otl(&buf, "cp437").expect("parse otl");
        assert_eq!(outline.recs.len(), 1);
        assert_eq!(outline.recs[0].text, "real");
        assert_eq!(outline.anomalies.len(), 1);
        assert!(outline.anomalies[0].contains("first section"));

        // Two empty sections: an outline with nothing in it.
        let outline = parse_otl(b"\x1a\x93\x1a\x1a", "cp437").expect("parse otl");
        assert!(outline.recs.is_empty() && outline.anomalies.is_empty());

        // Bytes after the closing 1A are reported.
        let mut buf = otl_file(vec![rec_bytes("x", A_CURSOR, WORD_OPEN, 1, None)]);
        buf.extend(b"junk");
        let outline = parse_otl(&buf, "cp437").expect("parse otl");
        assert_eq!(outline.recs.len(), 1);
        assert!(outline.anomalies[0].contains("4 byte(s) follow"));
    }

    #[test]
    fn rejects_what_is_not_a_whole_outline() {
        let whole = otl_file(vec![
            rec_bytes("one", A_CURSOR | A_SIBFOLLOWS, WORD_OPEN, 1, None),
            rec_bytes("two", A_NOTE, WORD_OPEN, 0, Some(b"note")),
        ]);
        assert!(parse_otl(&whole, "cp437").is_ok());

        let err = |buf: &[u8]| parse_otl(buf, "cp437").err().map(|e| e.kind());
        assert_eq!(err(b""), Some(io::ErrorKind::InvalidData));
        assert_eq!(err(b"plain text"), Some(io::ErrorKind::InvalidData));
        assert_eq!(err(&whole[2..]), Some(io::ErrorKind::InvalidData));
        // Cut anywhere, it is an unfinished write: an error, never a shorter outline.
        for cut in 2..whole.len() {
            assert_eq!(
                err(&whole[..cut]),
                Some(io::ErrorKind::UnexpectedEof),
                "cut at {cut}"
            );
        }
    }

    // Round-trip real files from a directory you specify via env var.
    // Usage:
    //   OTL_SRC_RO_DIR=/path/to/your/otl cargo test roundtrip_real_dir -- --ignored --nocapture
    //
    // Each file must come back byte for byte, or differ only by the spaces SKPlus left
    // plain (see TextRead::plain_spaces); those are written folded. Files that are
    // empty or lack the closing 1A are unfinished writes caught by the watcher: they
    // must fail to parse, and are counted apart.
    #[test]
    #[ignore]
    fn roundtrip_real_dir() {
        use std::path::{Path, PathBuf};

        fn ends_with_otl(p: &Path) -> bool {
            match p.extension().and_then(|e| e.to_str()) {
                Some(ext) => ext.eq_ignore_ascii_case("otl"),
                None => false,
            }
        }

        fn collect_files(root: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
            for entry in std::fs::read_dir(root)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                let path = entry.path();
                if kind.is_dir() {
                    collect_files(&path, out)?;
                } else if ends_with_otl(&path) {
                    // Check aliases of files, without following directory cycles.
                    let resolved = std::fs::canonicalize(&path)?;
                    if resolved.metadata()?.is_file() {
                        out.push(resolved);
                    }
                }
            }
            Ok(())
        }

        let dir = std::env::var("OTL_SRC_RO_DIR").unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            format!("{}/SKPLUS", home)
        });
        let root = Path::new(&dir);
        assert!(root.is_dir(), "not a directory: {}", root.display());

        let mut files = Vec::<PathBuf>::new();
        collect_files(root, &mut files).expect("read every outline directory");
        files.sort();
        assert!(
            !files.is_empty(),
            "no .OTL files found under {}",
            root.display()
        );

        let mut failures = Vec::<String>::new();
        let (mut identical, mut refolded, mut unfinished) = (0, 0, 0);
        println!("Found {} .OTL files; round-tripping...", files.len());

        for path in files {
            let pretty = path.display().to_string();
            let buf = match std::fs::read(&path) {
                Ok(buf) => buf,
                Err(e) => {
                    failures.push(format!("{pretty}: read failed: {e}"));
                    continue;
                }
            };
            let parsed = parse_otl(&buf, "cp437");
            if buf.last() != Some(&SECTION_END) {
                match parsed {
                    Err(_) => unfinished += 1,
                    Ok(_) => failures.push(format!("{pretty}: no closing 1A, yet it parsed")),
                }
                continue;
            }
            let outline = match parsed {
                Ok(outline) => outline,
                Err(e) => {
                    failures.push(format!("{pretty}: parse failed: {e}"));
                    continue;
                }
            };
            if !outline.anomalies.is_empty() {
                failures.push(format!("{pretty}: {:?}", outline.anomalies));
                continue;
            }

            let buf2 = serialize_tree_to_otl(&build_tree(&outline.recs), "cp437").unwrap();
            if !editor_agrees(&buf, &buf2) {
                failures.push(format!("{pretty}: editor and decoder disagree"));
                continue;
            }
            if buf2 == buf {
                identical += 1;
                continue;
            }
            let plain_spaces: usize = outline
                .recs
                .iter()
                .map(|r| {
                    read_text(&buf, r.off_text)
                        .expect("parsed once")
                        .plain_spaces
                })
                .sum();
            let same_content = parse_otl(&buf2, "cp437")
                .map(|again| essence(&again.recs) == essence(&outline.recs))
                .unwrap_or(false);
            if same_content && plain_spaces > 0 && buf.len() == buf2.len() + plain_spaces {
                refolded += 1;
                println!("{pretty}: same but for {plain_spaces} space(s) SKPlus left plain");
            } else {
                let offset = buf
                    .iter()
                    .zip(&buf2)
                    .position(|(a, b)| a != b)
                    .unwrap_or(buf.len().min(buf2.len()));
                failures.push(format!("{pretty}: differs at byte {offset}"));
            }
        }

        println!(
            "{identical} byte for byte, {refolded} same but for plain spaces, \
             {unfinished} unfinished writes rejected, {} failed",
            failures.len()
        );
        assert!(failures.is_empty(), "{:#?}", failures);
    }
}
