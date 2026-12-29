//! Legacy SideKick Plus `.OTL` fixture encoding shared by test modules.
//! Production code reads the legacy format only.

#![allow(dead_code)]

use std::io;

const A_NOTE: u8 = 0x80;
const SECTION_END: u8 = 0x1a;
const TEXT_END: u8 = 0xff;
const TEXT_ESCAPE: u8 = 0x80;

fn ends_text(byte: u8) -> bool {
    byte == TEXT_END || byte < 0x10
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Pack a headline's characters the way SKPlus's writer does: a space goes into the
/// high bit of the plain character before it, and a character that would read as
/// something else (below 10h, 7Fh and above) gets 80h in front of it.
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

/// Append one legacy record to a test fixture. Checks the same field constraints as
/// the legacy format requires.
pub fn push_legacy_record(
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
