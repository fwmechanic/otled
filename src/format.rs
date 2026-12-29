//! The `.otl` file: reading it into records and a tree, and writing a tree back.

use serde::Serialize;
use std::io;

#[cfg(test)]
#[path = "../tests/support/legacy.rs"]
mod legacy;

// The new `.otl` layout is specified in docs/otl_format.adoc. The legacy SideKick
// Plus 1.00A `.OTL` layout is documented in about_skplus/otl_file_format.md and
// stays read-only.

/// Every file in the new format starts with the word 951Ah.
pub const MAGIC: [u8; 2] = [0x1a, 0x95];
/// The first byte of the format header: the version of the record layout.
pub const VERSION: u8 = 1;
/// The legacy SideKick Plus magic word, accepted for reading only.
pub const LEGACY_MAGIC: [u8; 2] = [0x1a, 0x93];
/// The largest serialized HL or Note payload either writer accepts.
pub const MAX_FIELD_BYTES: usize = 128 * 1024 - 1;
/// Ends a legacy section. SKPlus looks for it only where a record would start.
pub const SECTION_END: u8 = 0x1a;
/// Ends a legacy headline's text. SKPlus writes FF, but it also takes any byte
/// below 10h as the end, and keeps whichever byte it found.
pub const TEXT_END: u8 = 0xff;
/// In a headline's text: the next byte is a character as it stands.
pub const TEXT_ESCAPE: u8 = 0x80;
/// The editor's headline limit, independent of the file format. Legacy SKPlus
/// drops what a headline has beyond this many characters.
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
#[derive(Debug)]
pub struct Outline {
    /// The headlines in file order. The root record that precedes them is left out.
    pub recs: Vec<Rec>,
    /// Legacy files' departures from what SKPlus writes (shown by --validate).
    /// New-format files reject a noncanonical root instead, so these are always empty.
    pub anomalies: Vec<String>,
    /// Whether the bytes were a legacy SideKick Plus `.OTL` file.
    pub legacy: bool,
}

/// Whether the buffer starts with the new `.otl` magic word.
pub fn has_otl_magic(buf: &[u8]) -> bool {
    buf.starts_with(&MAGIC)
}

/// Whether the buffer starts with the legacy SideKick Plus `.OTL` magic word.
pub fn is_legacy(buf: &[u8]) -> bool {
    buf.starts_with(&LEGACY_MAGIC)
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

/// Write an unsigned LEB128 value in its shortest representation.
pub fn write_varuint(buf: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if value == 0 {
            return;
        }
    }
}

fn varuint_len(mut value: u64) -> usize {
    let mut len = 1;
    while value >= 0x80 {
        value >>= 7;
        len += 1;
    }
    len
}

/// Read an unsigned LEB128 value from `buf` at `pos`, advancing `pos`.
/// Rejects a truncated prefix, an unterminated or overflowing tenth byte, a
/// value that does not fit in `usize`, and non-canonical (overlong) encodings.
pub fn read_varuint(buf: &[u8], pos: &mut usize) -> io::Result<u64> {
    let mut value = 0u64;
    for n in 0..10 {
        let byte = *buf
            .get(*pos)
            .ok_or_else(|| cut_short("the file ends inside a length prefix"))?;
        *pos += 1;
        if n == 9 {
            if byte & 0x80 != 0 {
                return Err(invalid(
                    "malformed length prefix: the value continues after ten bytes",
                ));
            }
            if byte > 1 {
                return Err(invalid("malformed length prefix: the value overflows u64"));
            }
            value |= u64::from(byte) << 63;
            if varuint_len(value) != 10 {
                return Err(invalid(
                    "overlong length prefix (not the shortest encoding)",
                ));
            }
            if usize::try_from(value).is_err() {
                return Err(invalid("length prefix does not fit in memory"));
            }
            return Ok(value);
        }
        value |= u64::from(byte & 0x7f) << (7 * n);
        if byte & 0x80 == 0 {
            if varuint_len(value) != n + 1 {
                return Err(invalid(
                    "overlong length prefix (not the shortest encoding)",
                ));
            }
            if usize::try_from(value).is_err() {
                return Err(invalid("length prefix does not fit in memory"));
            }
            return Ok(value);
        }
    }
    unreachable!("the tenth byte returns above")
}

/// Read a length prefix and its payload, checking the field limit and the
/// remaining input before borrowing the payload.
fn read_field(
    buf: &[u8],
    pos: &mut usize,
    what: &str,
    truncation: &str,
) -> io::Result<(usize, usize, usize)> {
    let prefix = *pos;
    let len_u64 = read_varuint(buf, pos)?;
    let len =
        usize::try_from(len_u64).map_err(|_| invalid("length prefix does not fit in memory"))?;
    if len > MAX_FIELD_BYTES {
        return Err(invalid(format!(
            "{what} length {len} exceeds the limit of {MAX_FIELD_BYTES} bytes"
        )));
    }
    if buf.len().saturating_sub(*pos) < len {
        return Err(cut_short(truncation));
    }
    let payload = *pos;
    *pos += len;
    Ok((prefix, payload, len))
}

fn read_new_record(buf: &[u8], pos: &mut usize, enc: &str) -> io::Result<Rec> {
    let (_, off_text, len_text) = read_field(
        buf,
        pos,
        "headline",
        "the file ends inside a headline's text",
    )?;
    if buf.len().saturating_sub(*pos) < 5 {
        return Err(cut_short("the file ends inside a record"));
    }
    let off_attr = *pos;
    let attr = buf[off_attr];
    let off_open = off_attr + 1;
    let open_word = u16::from_le_bytes([buf[off_open], buf[off_open + 1]]);
    let off_delta = off_open + 2;
    let delta = i16::from_le_bytes([buf[off_delta], buf[off_delta + 1]]);
    *pos = off_delta + 2;

    let mut note = None;
    let mut off_note_len = None;
    let mut off_note = None;
    let mut note_len = 0;
    if attr & A_NOTE != 0 {
        let (prefix, payload, len) = read_field(buf, pos, "note", "the file ends inside a note")?;
        off_note_len = Some(prefix);
        off_note = Some(payload);
        note_len = len;
        note = Some(decode_bytes(&buf[payload..payload + len], enc));
    }

    let chars = buf[off_text..off_text + len_text].to_vec();
    Ok(Rec {
        text: decode_bytes(&chars, enc),
        chars,
        delta,
        attr,
        open_word,
        term: TEXT_END,
        note,
        flags: Flags {
            has_note: (attr & A_NOTE) != 0,
            no_indent: (attr & A_NOINDENT) != 0,
            cursor: (attr & A_CURSOR) != 0,
            has_next_sibling: (attr & A_SIBFOLLOWS) != 0,
            marked: (attr & A_MARKED) != 0,
        },
        off_text,
        len_text,
        // The new format has no text terminator.
        off_terminator: off_attr,
        off_attr,
        off_open,
        off_delta,
        off_note_len,
        off_note,
        note_len,
    })
}

fn parse_new(buf: &[u8], enc: &str) -> io::Result<Outline> {
    if buf.len() < 3 {
        return Err(cut_short("the file ends inside the format header"));
    }
    let version = buf[2];
    if version != VERSION {
        return Err(invalid(format!(
            "unsupported .otl format version 0x{version:02x}"
        )));
    }
    if buf.len() < 7 {
        return Err(cut_short("the file ends inside the record count"));
    }
    let count = u32::from_le_bytes([buf[3], buf[4], buf[5], buf[6]]);
    if count == 0 {
        return Err(invalid(
            "the file declares 0 records (it has no root record)",
        ));
    }
    let mut pos = 7;
    let mut recs = Vec::new();
    for _ in 0..count {
        recs.push(read_new_record(buf, &mut pos, enc)?);
    }
    if pos != buf.len() {
        return Err(invalid(format!(
            "{} byte(s) follow the {} declared record(s)",
            buf.len() - pos,
            count
        )));
    }
    let root = recs.remove(0);
    let canonical = root.len_text == 0
        && root.attr == 0
        && root.open_word == WORD_OPEN
        && root.delta == -1
        && root.note.is_none();
    if !canonical {
        return Err(invalid(
            "invalid root record: the first record must have an empty headline, attr 0, open word FFFF, delta -1 and no note",
        ));
    }
    Ok(Outline {
        recs,
        anomalies: Vec::new(),
        legacy: false,
    })
}

/// Parse either the new `.otl` format or a legacy SideKick Plus `.OTL` file.
pub fn parse_otl(buf: &[u8], enc: &str) -> io::Result<Outline> {
    if has_otl_magic(buf) {
        return parse_new(buf, enc);
    }
    if is_legacy(buf) {
        return parse_legacy(buf, enc);
    }
    Err(invalid(
        if buf.len() >= 2 && (buf[..2] == [0x41, 0x1a] || buf[..2] == [0x93, 0x1a]) {
            "a scrambled outline (it starts with 41 1A or 93 1A): SKPlus reads these, this tool does not"
        } else {
            "not an outline (it does not start with 1A 95 or 1A 93)"
        },
    ))
}

/// A legacy file is the magic word and two sections, each closed by 1A. SKPlus
/// writes the first one empty and throws away whatever it reads there; the
/// second holds the outline: a root record with no text, then one record per
/// headline.
fn parse_legacy(buf: &[u8], enc: &str) -> io::Result<Outline> {
    Ok(parse_legacy_end(buf, enc)?.0)
}

fn parse_legacy_end(buf: &[u8], enc: &str) -> io::Result<(Outline, usize)> {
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
            && root.delta == -1
            && root.note.is_none();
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

    Ok((
        Outline {
            recs,
            anomalies,
            legacy: true,
        },
        end,
    ))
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

// Encode helpers to write `.otl` from a Node tree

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

fn check_field_len(what: &str, len: usize) -> io::Result<()> {
    if len > MAX_FIELD_BYTES {
        return Err(invalid(format!(
            "{what} is {len} bytes; the limit is {MAX_FIELD_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Append one record in the new format. The note bit is derived from whether a
/// note is given. All checks happen before any bytes are appended.
fn push_new_record(
    buf: &mut Vec<u8>,
    text: &[u8],
    attr: u8,
    open_word: u16,
    delta: i16,
    note: Option<&[u8]>,
) -> io::Result<()> {
    check_field_len("headline", text.len())?;
    if let Some(note) = note {
        check_field_len("note", note.len())?;
    }
    let start = buf.len();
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
    debug_assert!(buf.len() > start);
    Ok(())
}

/// Both traversal orders supply the cursor bit and the sibling relation.
/// The file envelope, shape flags and level deltas have one representation.
pub(crate) struct OtlWriter {
    buf: Vec<u8>,
    previous: Option<usize>,
    count: u32,
}

pub(crate) struct Record<'a> {
    pub text: &'a [u8],
    pub note: Option<&'a [u8]>,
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
        buf.push(VERSION);
        buf.extend_from_slice(&1u32.to_le_bytes());
        push_new_record(&mut buf, b"", 0, WORD_OPEN, -1, None).expect("empty root");
        Self {
            buf,
            previous: None,
            count: 1,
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
            .ok_or_else(|| invalid("level change too large for an .otl file"))?;
        let next_count = self
            .count
            .checked_add(1)
            .ok_or_else(|| invalid("too many records for an .otl file"))?;
        let start = self.buf.len();
        if let Err(e) = push_new_record(&mut self.buf, r.text, attr, open, delta, r.note) {
            self.buf.truncate(start);
            return Err(e);
        }
        self.count = next_count;
        self.previous = Some(r.level);
        Ok(())
    }
    pub fn finish(mut self) -> Vec<u8> {
        self.buf[3..7].copy_from_slice(&self.count.to_le_bytes());
        self.buf
    }
}

/// Write a tree in the new `.otl` format: magic, version, record count, the
/// root record, then the headlines depth first. The note and sibling bits come
/// from the tree's shape; cursor, mark, no-indent and the open word come from
/// each node.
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

/// Convert a legacy SideKick Plus file's records directly to the new format,
/// preserving headline and note bytes, order, raw attributes, open words and
/// deltas. The legacy root record is replaced by a canonical new root. Only
/// canonical legacy `1A 93` input is accepted: records in the first section,
/// a missing or noncanonical root, and trailing bytes are rejected.
pub fn legacy_to_new(buf: &[u8]) -> io::Result<Vec<u8>> {
    if !is_legacy(buf) {
        return Err(invalid(if has_otl_magic(buf) {
            "already in the new .otl format"
        } else if buf.len() >= 2 && (buf[..2] == [0x41, 0x1a] || buf[..2] == [0x93, 0x1a]) {
            "a scrambled outline (it starts with 41 1A or 93 1A): SKPlus reads these, this tool does not"
        } else {
            "not a legacy .OTL file (it does not start with 1A 93)"
        }));
    }
    // Latin-1 maps each byte to one character and back without loss.
    let outline = parse_legacy(buf, "latin1")?;
    if !outline.anomalies.is_empty() {
        return Err(invalid(format!(
            "legacy .OTL file is not canonical: {}",
            outline.anomalies.join("; ")
        )));
    }
    let recs = outline.recs;
    let count =
        u32::try_from(recs.len() + 1).map_err(|_| invalid("too many records for an .otl file"))?;
    let mut out = MAGIC.to_vec();
    out.push(VERSION);
    out.extend_from_slice(&count.to_le_bytes());
    push_new_record(&mut out, b"", 0, WORD_OPEN, -1, None)?;
    for r in recs {
        let note = r.note.as_deref().map(|s| encode_str(s, "latin1"));
        push_new_record(
            &mut out,
            &r.chars,
            r.attr,
            r.open_word,
            r.delta,
            note.as_deref(),
        )?;
    }
    Ok(out)
}

/// Recorded case `delete-before-at-start/in.OTL` carries recorder output after the
/// closing 1A. Tests that need to open recorded legacy files trim that artifact
/// before using the strict converter.
#[cfg(test)]
pub(crate) fn legacy_fixture_to_new(buf: &[u8]) -> io::Result<Vec<u8>> {
    let (_, end) = parse_legacy_end(buf, "latin1")?;
    legacy_to_new(&buf[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::legacy::{encode_text, push_legacy_record};

    /// An outline that SideKick Plus 1.00A itself loaded and saved back byte for byte
    /// (in DOSBox, with the hidden marks displayed first). It exercises every part of
    /// the format; about_skplus/otl_file_format.md lists what is in it.
    const SKPLUS_FEATURES: &[u8] = include_bytes!("../testdata/skplus_features.OTL");

    // One record, text packed as SKPlus packs it and ended with FF.
    fn legacy_rec(
        text: &str,
        attr: u8,
        open_word: u16,
        delta: i16,
        note: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut v = Vec::new();
        push_legacy_record(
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

    // A whole legacy file: magic, the empty first section, the root record, the
    // given headline records and the closing 1A.
    fn legacy_file(records: Vec<Vec<u8>>) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(LEGACY_MAGIC);
        v.push(SECTION_END);
        v.extend(legacy_rec("", 0x00, WORD_OPEN, -1, None));
        for r in records {
            v.extend(r);
        }
        v.push(SECTION_END);
        v
    }

    fn new_rec_bytes(
        text: &[u8],
        attr: u8,
        open_word: u16,
        delta: i16,
        note: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut v = Vec::new();
        push_new_record(&mut v, text, attr, open_word, delta, note).unwrap();
        v
    }

    // A whole new-format file: header, root record, then the given records.
    fn new_file(records: Vec<Vec<u8>>) -> Vec<u8> {
        let mut v = MAGIC.to_vec();
        v.push(VERSION);
        v.extend_from_slice(&((records.len() + 1) as u32).to_le_bytes());
        push_new_record(&mut v, b"", 0, WORD_OPEN, -1, None).unwrap();
        for r in records {
            v.extend(r);
        }
        v
    }

    // What a record says, without where it sits in the file or its legacy terminator.
    fn content_essence(recs: &[Rec]) -> Vec<(String, u8, u16, i16, Option<String>)> {
        recs.iter()
            .map(|r| (r.text.clone(), r.attr, r.open_word, r.delta, r.note.clone()))
            .collect()
    }

    #[test]
    fn parse_and_build_tree_basic() {
        // Parent, then Child1 with a note one level down, then Child2 as its sibling
        let parent = legacy_rec("Parent", 0x00, WORD_OPEN, 1, None);
        let note_text = b"Line1\r\nLine2"; // CRLF normalized later
        let child1 = legacy_rec(
            "Child1",
            A_NOTE | A_SIBFOLLOWS,
            WORD_OPEN,
            1,
            Some(note_text),
        );
        let child2 = legacy_rec("Child2", 0x00, WORD_OPEN, 0, None);
        let buf = legacy_file(vec![parent, child1, child2]);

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
            push_legacy_record(&mut buf, b"x", 0, attr, WORD_OPEN, 0, note).unwrap();
        }
        let len = buf.len();
        for term in [0x10, SECTION_END, TEXT_ESCAPE, 0xfe] {
            assert!(push_legacy_record(&mut buf, b"x", term, 0, WORD_OPEN, 0, None).is_err());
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
        assert!(
            push_legacy_record(&mut buf, b"", TEXT_END, A_NOTE, WORD_OPEN, 1, Some(&note)).is_err()
        );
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
                let new = legacy_fixture_to_new(&buf).unwrap();
                assert!(editor_agrees(&new, &tree), "{}", path.display());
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
        let parent = new_rec_bytes(b"Parent", 0x00, WORD_OPEN, 1, None);
        let child1 = new_rec_bytes(
            b"Child1",
            A_NOTE | A_SIBFOLLOWS,
            WORD_OPEN,
            1,
            Some(b"Line1\r\nLine2"),
        );
        let child2 = new_rec_bytes(b"Child2", 0x00, WORD_CLOSED, 0, None);
        let buf = new_file(vec![parent, child1, child2]);

        let outline = parse_otl(&buf, "latin1").expect("parse otl");
        assert!(!outline.legacy);
        assert!(outline.anomalies.is_empty(), "{:?}", outline.anomalies);
        let tree = build_tree(&outline.recs);
        assert_eq!(serialize_tree_to_otl(&tree, "latin1").unwrap(), buf);
    }

    // Generates a sample .otl from a small tree and writes it to a temp dir.
    // Run manually: cargo test generate_sample_tree_otl -- --ignored --nocapture
    #[test]
    #[ignore]
    fn generate_sample_tree_otl() {
        use std::path::PathBuf;
        // Create a tree by parsing some bytes, then re-serialize via our serializer
        let a = legacy_rec("Demo", A_CURSOR | A_SIBFOLLOWS, WORD_OPEN, 1, None);
        let intro = legacy_rec(
            "Intro",
            A_NOTE,
            WORD_OPEN,
            0,
            Some(b"Created by tests\r\nEnjoy!"),
        );
        let tasks = legacy_rec("Tasks", 0x00, WORD_OPEN, 1, None);
        let item1 = legacy_rec("Item1", A_SIBFOLLOWS, WORD_OPEN, 1, None);
        let item2 = legacy_rec("Item2", 0x00, WORD_OPEN, 0, None);
        let buf = legacy_file(vec![a, intro, tasks, item1, item2]);
        let recs = parse_otl(&buf, "latin1").expect("parse otl").recs;
        let tree = build_tree(&recs);

        let out_bytes = serialize_tree_to_otl(&tree, "latin1").unwrap();

        // Use target tmpdir for test outputs
        let mut out =
            PathBuf::from(std::env::var("CARGO_TARGET_TMPDIR").unwrap_or_else(|_| "target".into()));
        out.push("roundtrip-demo.otl");
        std::fs::create_dir_all(out.parent().unwrap()).ok();
        std::fs::write(&out, &out_bytes).expect("write sample .otl");
        println!("Wrote sample .otl to {}", out.display());
    }

    #[test]
    fn deltas_place_headlines_as_skplus_does() {
        // A
        //   B   (+3: any positive delta is one level down)
        // C     (-1)
        // D     (-5: never above the top level)
        //   E   (+1)
        //   F   (0)
        let buf = legacy_file(vec![
            legacy_rec("A", 0x00, WORD_OPEN, 1, None),
            legacy_rec("B", 0x00, WORD_OPEN, 3, None),
            legacy_rec("C", 0x00, WORD_OPEN, -1, None),
            legacy_rec("D", 0x00, WORD_OPEN, -5, None),
            legacy_rec("E", 0x00, WORD_OPEN, 1, None),
            legacy_rec("F", 0x00, WORD_OPEN, 0, None),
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
    fn skplus_fixture_reads_as_legacy_and_converts() {
        let outline = parse_otl(SKPLUS_FEATURES, "cp437").expect("parse fixture");
        assert!(outline.legacy);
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

        let converted = legacy_to_new(SKPLUS_FEATURES).expect("convert fixture");
        let new = parse_otl(&converted, "cp437").expect("parse converted");
        assert!(!new.legacy);
        assert!(new.anomalies.is_empty(), "{:?}", new.anomalies);
        assert_eq!(content_essence(&new.recs), content_essence(recs));
        assert_eq!(
            new.recs.iter().map(|r| r.chars.clone()).collect::<Vec<_>>(),
            recs.iter().map(|r| r.chars.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn reads_what_skplus_reads_and_says_what_is_odd() {
        // Records in the first section are discarded; so SKPlus does.
        let mut buf = Vec::new();
        buf.extend(LEGACY_MAGIC);
        buf.extend(legacy_rec("", 0x00, WORD_OPEN, -1, None));
        buf.extend(legacy_rec("ghost", 0x00, WORD_OPEN, 1, None));
        buf.push(SECTION_END);
        buf.extend(legacy_rec("", 0x00, WORD_OPEN, -1, None));
        buf.extend(legacy_rec("real", A_CURSOR, WORD_OPEN, 1, None));
        buf.push(SECTION_END);
        let outline = parse_otl(&buf, "cp437").expect("parse otl");
        assert!(outline.legacy);
        assert_eq!(outline.recs.len(), 1);
        assert_eq!(outline.recs[0].text, "real");
        assert_eq!(outline.anomalies.len(), 1);
        assert!(outline.anomalies[0].contains("first section"));

        // Two empty sections: an outline with nothing in it.
        let outline = parse_otl(b"\x1a\x93\x1a\x1a", "cp437").expect("parse otl");
        assert!(outline.legacy && outline.recs.is_empty() && outline.anomalies.is_empty());

        // Bytes after the closing 1A are reported.
        let mut buf = legacy_file(vec![legacy_rec("x", A_CURSOR, WORD_OPEN, 1, None)]);
        buf.extend(b"junk");
        let outline = parse_otl(&buf, "cp437").expect("parse otl");
        assert_eq!(outline.recs.len(), 1);
        assert!(outline.anomalies[0].contains("4 byte(s) follow"));
    }

    #[test]
    fn rejects_what_is_not_a_whole_outline() {
        let whole = legacy_file(vec![
            legacy_rec("one", A_CURSOR | A_SIBFOLLOWS, WORD_OPEN, 1, None),
            legacy_rec("two", A_NOTE, WORD_OPEN, 0, Some(b"note")),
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
    // Each legacy file must convert to the new format and come back through the new
    // writer with the same records and text. Files that are empty or lack the closing
    // 1A are unfinished writes caught by the watcher: they must fail to parse, and
    // are counted apart.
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
        let (mut converted_ok, mut unfinished) = (0, 0);
        println!("Found {} .OTL files; converting...", files.len());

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
            if !outline.legacy || !outline.anomalies.is_empty() {
                failures.push(format!("{pretty}: {:?}", outline.anomalies));
                continue;
            }

            let converted = match legacy_to_new(&buf) {
                Ok(bytes) => bytes,
                Err(e) => {
                    failures.push(format!("{pretty}: conversion failed: {e}"));
                    continue;
                }
            };
            let converted_outline = match parse_otl(&converted, "cp437") {
                Ok(outline) if !outline.legacy && outline.anomalies.is_empty() => outline,
                Ok(outline) => {
                    failures.push(format!(
                        "{pretty}: converted anomalies {:?}",
                        outline.anomalies
                    ));
                    continue;
                }
                Err(e) => {
                    failures.push(format!("{pretty}: converted parse failed: {e}"));
                    continue;
                }
            };
            if content_essence(&converted_outline.recs) != content_essence(&outline.recs) {
                failures.push(format!("{pretty}: conversion changed records"));
                continue;
            }

            let buf2 = serialize_tree_to_otl(&build_tree(&outline.recs), "cp437").unwrap();
            if !editor_agrees(&converted, &buf2) {
                failures.push(format!("{pretty}: editor and decoder disagree"));
                continue;
            }
            let again = parse_otl(&buf2, "cp437").unwrap();
            if content_essence(&again.recs) != content_essence(&outline.recs) {
                failures.push(format!("{pretty}: new writer changed records"));
                continue;
            }
            converted_ok += 1;
        }

        println!(
            "{converted_ok} converted and round-tripped, {unfinished} unfinished writes rejected, {} failed",
            failures.len()
        );
        assert!(failures.is_empty(), "{:#?}", failures);
    }

    #[test]
    fn varuint_round_trips_and_uses_the_shortest_encoding() {
        let mut max = vec![0xff; 9];
        max.push(0x01);
        let cases: Vec<(u64, Vec<u8>)> = vec![
            (0, vec![0x00]),
            (1, vec![0x01]),
            (127, vec![0x7f]),
            (128, vec![0x80, 0x01]),
            (255, vec![0xff, 0x01]),
            (16_383, vec![0xff, 0x7f]),
            (16_384, vec![0x80, 0x80, 0x01]),
            (MAX_FIELD_BYTES as u64, vec![0xff, 0xff, 0x07]),
            (u64::MAX, max),
        ];
        for (value, expected) in cases {
            let mut buf = Vec::new();
            write_varuint(&mut buf, value);
            assert_eq!(buf, expected, "encoding {value}");
            let mut pos = 0;
            assert_eq!(read_varuint(&buf, &mut pos).unwrap(), value);
            assert_eq!(pos, buf.len(), "consumed bytes for {value}");
        }
    }

    #[test]
    fn varuint_rejects_malformed_overlong_and_truncated_prefixes() {
        let kind = |bytes: &[u8]| {
            let mut pos = 0;
            read_varuint(bytes, &mut pos).unwrap_err().kind()
        };
        assert_eq!(kind(&[0x80, 0x00]), io::ErrorKind::InvalidData);
        assert_eq!(kind(&[0x81, 0x00]), io::ErrorKind::InvalidData);
        assert_eq!(kind(&[0xff, 0x00]), io::ErrorKind::InvalidData);
        assert_eq!(kind(&[0x80, 0x80, 0x00]), io::ErrorKind::InvalidData);
        assert_eq!(kind(&[0x80]), io::ErrorKind::UnexpectedEof);
        assert_eq!(kind(&[]), io::ErrorKind::UnexpectedEof);
        assert_eq!(kind(&[0xff; 9]), io::ErrorKind::UnexpectedEof);
        // A tenth byte that continues or carries more than bit 0 is invalid.
        assert_eq!(kind(&[0x80; 10]), io::ErrorKind::InvalidData);
        let mut tenth = vec![0x80; 9];
        tenth.push(0x02);
        assert_eq!(kind(&tenth), io::ErrorKind::InvalidData);
        let mut overflow = vec![0xff; 9];
        overflow.push(0x02);
        assert_eq!(kind(&overflow), io::ErrorKind::InvalidData);
    }

    #[test]
    fn new_records_handle_empty_long_and_multibyte_fields() {
        let long_hl = vec![b'a'; 255];
        let long_note: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        let mut record = Vec::new();
        push_new_record(
            &mut record,
            &long_hl,
            A_NOINDENT,
            WORD_CLOSED,
            2,
            Some(&long_note),
        )
        .unwrap();
        assert_eq!(&record[..2], &[0xff, 0x01], "255 is a two-byte prefix");
        let note_prefix = 2 + long_hl.len() + 5;
        assert_eq!(
            &record[note_prefix..note_prefix + 2],
            &[0xac, 0x02],
            "300 is a two-byte prefix"
        );

        let mut empty = Vec::new();
        push_new_record(&mut empty, b"", 0, WORD_OPEN, 1, Some(b"")).unwrap();
        assert_eq!(
            empty,
            [0x00, A_NOTE, 0xff, 0xff, 0x01, 0x00, 0x00],
            "empty HL and Note have length 00 and no payload"
        );

        let buf = new_file(vec![record, empty]);
        let outline = parse_otl(&buf, "latin1").unwrap();
        assert!(!outline.legacy);
        assert!(outline.anomalies.is_empty());
        assert_eq!(outline.recs.len(), 2);
        let first = &outline.recs[0];
        assert_eq!(first.chars, long_hl);
        assert_eq!(first.len_text, 255);
        assert_eq!(first.open_word, WORD_CLOSED);
        assert_eq!(first.delta, 2);
        let note: Vec<u8> = first
            .note
            .as_deref()
            .unwrap()
            .chars()
            .map(|c| c as u32 as u8)
            .collect();
        assert_eq!(note, long_note);
        assert_eq!(first.note_len, 300);

        let second = &outline.recs[1];
        assert!(second.chars.is_empty());
        assert_eq!(second.note.as_deref(), Some(""));
        assert_eq!(second.note_len, 0);
        assert!(second.flags.has_note);
    }

    #[test]
    fn new_payloads_keep_cp437_high_bytes_and_control_bytes_literal() {
        let text = vec![0x00, 0x0f, 0x1a, 0x80, 0xff, b' ', 0x82, 0xda];
        let note = vec![0x00, 0x1a, 0x80, 0xff, 0x82];
        let mut record = Vec::new();
        push_new_record(&mut record, &text, 0, WORD_OPEN, 1, Some(&note)).unwrap();
        let buf = new_file(vec![record]);

        let cp437 = parse_otl(&buf, "cp437").unwrap();
        assert_eq!(cp437.recs[0].chars, text);
        assert_eq!(cp437.recs[0].text, decode_bytes(&text, "cp437"));
        assert_eq!(
            cp437.recs[0].note.as_deref().unwrap(),
            decode_bytes(&note, "cp437")
        );

        let latin1 = parse_otl(&buf, "latin1").unwrap();
        assert_eq!(latin1.recs[0].chars, text);
        assert_eq!(latin1.recs[0].text, decode_bytes(&text, "latin1"));

        let all: Vec<u8> = (0..=255u8).collect();
        let node = Node {
            text: decode_bytes(&all, "cp437"),
            note: Some(decode_bytes(&all, "cp437")),
            collapsed: false,
            flags: Flags {
                has_note: true,
                no_indent: false,
                cursor: false,
                has_next_sibling: false,
                marked: false,
            },
            open_word: WORD_OPEN,
            term: TEXT_END,
            children: Vec::new(),
        };
        let serialized = serialize_tree_to_otl(&[node], "cp437").unwrap();
        let parsed = parse_otl(&serialized, "cp437").unwrap();
        assert_eq!(parsed.recs[0].chars, all);
        let round_note: Vec<u8> = parsed.recs[0]
            .note
            .as_deref()
            .unwrap()
            .chars()
            .map(|c| encode_str(&c.to_string(), "cp437")[0])
            .collect();
        assert_eq!(round_note, all);
    }

    #[test]
    fn new_writer_enforces_field_limits_before_appending() {
        let too_long = vec![0u8; MAX_FIELD_BYTES + 1];
        let mut buf = Vec::new();
        assert!(push_new_record(&mut buf, &too_long, 0, WORD_OPEN, 0, None).is_err());
        assert!(buf.is_empty());
        assert!(push_new_record(&mut buf, b"x", 0, WORD_OPEN, 0, Some(&too_long)).is_err());
        assert!(buf.is_empty());

        let mut writer = OtlWriter::new();
        let err = writer
            .record(Record {
                text: &too_long,
                note: None,
                open_word: WORD_OPEN,
                open: true,
                no_indent: false,
                marked: false,
                cursor: false,
                sibling: false,
                level: 0,
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let only_root = writer.finish();
        assert_eq!(
            only_root,
            vec![0x1a, 0x95, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff]
        );
        let parsed = parse_otl(&only_root, "cp437").unwrap();
        assert!(parsed.recs.is_empty() && parsed.anomalies.is_empty());
        assert!(push_new_record(&mut Vec::new(), b"", 0, WORD_OPEN, 0, Some(&too_long)).is_err());

        // Exact field limit is accepted for both HL and Note.
        let at_limit = vec![b'x'; MAX_FIELD_BYTES];
        let mut out = Vec::new();
        let mut rec = Vec::new();
        push_new_record(
            &mut rec,
            &at_limit,
            A_SIBFOLLOWS,
            WORD_OPEN,
            1,
            Some(&at_limit),
        )
        .unwrap();
        out.extend(new_file(vec![rec]));
        let parsed = parse_otl(&out, "cp437").unwrap();
        assert_eq!(parsed.recs[0].len_text, MAX_FIELD_BYTES);
        assert_eq!(parsed.recs[0].note_len, MAX_FIELD_BYTES);

        // The note attribute bit is derived from the presence of a note.
        let mut none = Vec::new();
        push_new_record(&mut none, b"x", A_NOTE, WORD_OPEN, 0, None).unwrap();
        assert_eq!(none[2] & A_NOTE, 0);
        let mut empty = Vec::new();
        push_new_record(&mut empty, b"x", 0, WORD_OPEN, 0, Some(b"")).unwrap();
        assert_eq!(empty[2] & A_NOTE, A_NOTE);
    }

    #[test]
    fn new_container_framing_is_exact() {
        let mut rec = Vec::new();
        push_new_record(&mut rec, b"A", 0, WORD_OPEN, 1, None).unwrap();
        let file = new_file(vec![rec]);
        let err = |buf: &[u8]| parse_otl(buf, "cp437").unwrap_err();

        // A declared count shorter than the records present leaves trailing bytes.
        let mut shorter = file.clone();
        shorter[3..7].copy_from_slice(&1u32.to_le_bytes());
        let e = err(&shorter);
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("follow"), "{e}");

        // A declared count longer than the records present is truncation.
        let mut longer = file.clone();
        longer[3..7].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(err(&longer).kind(), io::ErrorKind::UnexpectedEof);

        // Trailing bytes after the declared records are invalid.
        let mut trailing = file.clone();
        trailing.push(0);
        let e = err(&trailing);
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("follow"), "{e}");

        // A count of zero has no root record.
        let mut zero = file.clone();
        zero[3..7].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(err(&zero).kind(), io::ErrorKind::InvalidData);

        // Cutting the file anywhere after the magic is truncation.
        for cut in 2..file.len() {
            assert_eq!(
                err(&file[..cut]).kind(),
                io::ErrorKind::UnexpectedEof,
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn new_format_rejects_a_noncanonical_root() {
        let root = new_file(vec![]);
        let mut bad = root.clone();
        bad[8] = A_CURSOR;
        let e = parse_otl(&bad, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("root record"), "{e}");

        // A root with text, a note, another open word or delta is also rejected.
        let mut bad_root = MAGIC.to_vec();
        bad_root.push(VERSION);
        bad_root.extend_from_slice(&1u32.to_le_bytes());
        push_new_record(&mut bad_root, b"x", 1, 0x1234, 2, Some(b"note")).unwrap();
        let e = parse_otl(&bad_root, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("root record"), "{e}");
    }

    #[test]
    fn new_field_failures_are_distinct() {
        let header = |count: u32| {
            let mut buf = MAGIC.to_vec();
            buf.push(VERSION);
            buf.extend_from_slice(&count.to_le_bytes());
            buf
        };

        let mut overlong = header(1);
        overlong.extend_from_slice(&[0x80, 0x00]);
        let e = parse_otl(&overlong, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("overlong"), "{e}");

        let mut truncated = header(1);
        truncated.push(0x80);
        let e = parse_otl(&truncated, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert!(e.to_string().contains("length prefix"), "{e}");

        let mut over_limit = header(1);
        write_varuint(&mut over_limit, (MAX_FIELD_BYTES + 1) as u64);
        let e = parse_otl(&over_limit, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("headline"), "{e}");
        assert!(e.to_string().contains("exceeds the limit"), "{e}");

        let mut over_note = header(1);
        over_note.extend_from_slice(&[1, b'a', A_NOTE, 0xff, 0xff, 1, 0]);
        write_varuint(&mut over_note, (MAX_FIELD_BYTES + 1) as u64);
        let e = parse_otl(&over_note, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("note"), "{e}");
        assert!(e.to_string().contains("exceeds the limit"), "{e}");

        let mut short_payload = header(1);
        short_payload.push(3);
        short_payload.extend_from_slice(b"ab");
        let e = parse_otl(&short_payload, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert!(e.to_string().contains("headline's text"), "{e}");

        let mut short_note = header(1);
        short_note.extend_from_slice(&[0, A_NOTE, 0xff, 0xff, 0xff, 0xff, 5, b'h', b'i']);
        let e = parse_otl(&short_note, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert!(e.to_string().contains("note"), "{e}");

        let mut bad_note = header(1);
        bad_note.extend_from_slice(&[0, A_NOTE, 0xff, 0xff, 0xff, 0xff, 0x80, 0x00]);
        let e = parse_otl(&bad_note, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("overlong"), "{e}");

        let mut short_record = header(1);
        short_record.extend_from_slice(&[0, 0, 0]);
        let e = parse_otl(&short_record, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert!(e.to_string().contains("record"), "{e}");
    }

    #[test]
    fn format_dispatch_rejects_unknown_versions_and_wrong_magic() {
        let root_only = new_file(vec![]);
        assert!(has_otl_magic(&root_only));
        assert!(!is_legacy(&root_only));
        assert!(is_legacy(SKPLUS_FEATURES));
        assert!(!has_otl_magic(SKPLUS_FEATURES));
        assert!(!parse_otl(&root_only, "cp437").unwrap().legacy);
        assert!(parse_otl(SKPLUS_FEATURES, "cp437").unwrap().legacy);

        let mut bad_version = root_only.clone();
        bad_version[2] = 2;
        let e = parse_otl(&bad_version, "cp437").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("version"), "{e}");

        for bad in [
            &b""[..],
            b"x",
            b"\x1a",
            b"\x1a\x94\x01\x01\x00\x00\x00",
            b"\x41\x1a\x00",
            b"\x93\x1a\x00",
        ] {
            let e = parse_otl(bad, "cp437").unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{bad:?}");
        }
        // A truncated new-format header is truncation, not wrong magic.
        assert_eq!(
            parse_otl(b"\x1a\x95", "cp437").unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn legacy_to_new_rejects_noncanonical_legacy_files() {
        let headline = legacy_rec("only", 0x00, WORD_OPEN, 1, None);
        let mut missing_root = LEGACY_MAGIC.to_vec();
        missing_root.push(SECTION_END);
        missing_root.extend_from_slice(&headline);
        missing_root.push(SECTION_END);
        let e = legacy_to_new(&missing_root).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("root record"), "{e}");

        let mut noncanonical_root = LEGACY_MAGIC.to_vec();
        noncanonical_root.push(SECTION_END);
        push_legacy_record(
            &mut noncanonical_root,
            b"",
            TEXT_END,
            A_CURSOR,
            WORD_OPEN,
            -1,
            None,
        )
        .unwrap();
        noncanonical_root.push(SECTION_END);
        let e = legacy_to_new(&noncanonical_root).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("root record"), "{e}");

        let mut trailing = legacy_file(vec![legacy_rec("x", 0, WORD_OPEN, 1, None)]);
        trailing.extend_from_slice(b"junk");
        let e = legacy_to_new(&trailing).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("byte(s) follow"), "{e}");

        let mut first_section = LEGACY_MAGIC.to_vec();
        first_section.extend_from_slice(&legacy_rec("ghost", 0, WORD_OPEN, 1, None));
        first_section.push(SECTION_END);
        first_section.extend_from_slice(&legacy_rec("", 0, WORD_OPEN, -1, None));
        first_section.extend_from_slice(&legacy_rec("real", 0, WORD_OPEN, 1, None));
        first_section.push(SECTION_END);
        let e = legacy_to_new(&first_section).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("first section"), "{e}");
    }

    #[test]
    fn legacy_to_new_preserves_raw_records_and_rejects_other_formats() {
        let mut src = LEGACY_MAGIC.to_vec();
        src.push(SECTION_END);
        push_legacy_record(&mut src, b"", TEXT_END, 0, WORD_OPEN, -1, None).unwrap();
        push_legacy_record(
            &mut src,
            b"Caf\x82 ",
            TEXT_END,
            A_NOINDENT | A_MARKED | 0x03,
            WORD_CLOSED,
            3,
            Some(b"note\r\n\x82"),
        )
        .unwrap();
        push_legacy_record(&mut src, b"tab\x09", TEXT_END, 0x05, WORD_OPEN, -2, None).unwrap();
        src.push(SECTION_END);

        let converted = legacy_to_new(&src).unwrap();
        assert!(has_otl_magic(&converted));
        let new = parse_otl(&converted, "latin1").unwrap();
        assert!(!new.legacy);
        assert!(new.anomalies.is_empty(), "{:?}", new.anomalies);
        assert_eq!(new.recs.len(), 2);

        let first = &new.recs[0];
        assert_eq!(first.chars, b"Caf\x82 ");
        assert_eq!(first.attr, A_NOINDENT | A_MARKED | 0x03 | A_NOTE);
        assert_eq!(first.open_word, WORD_CLOSED);
        assert_eq!(first.delta, 3);
        let note: Vec<u8> = first
            .note
            .as_deref()
            .unwrap()
            .chars()
            .map(|c| c as u32 as u8)
            .collect();
        assert_eq!(note, b"note\r\n\x82");

        let second = &new.recs[1];
        assert_eq!(second.chars, b"tab\x09");
        assert_eq!(second.attr, 0x05);
        assert_eq!(second.open_word, WORD_OPEN);
        assert_eq!(second.delta, -2);
        assert!(second.note.is_none());

        let empty = legacy_to_new(b"\x1a\x93\x1a\x1a").unwrap();
        let parsed = parse_otl(&empty, "cp437").unwrap();
        assert!(!parsed.legacy && parsed.recs.is_empty() && parsed.anomalies.is_empty());

        assert!(legacy_to_new(&converted).is_err());
        assert!(legacy_to_new(&[0x41, 0x1a, 0]).is_err());
        assert!(legacy_to_new(b"plain").is_err());
    }
}
