//! Same-line movement and deletion. Search has its own word boundaries.
pub(crate) fn previous(text: &[u8], at: usize) -> Option<usize> {
    let mut pos = at.min(text.len());
    while pos > 0 && !text[pos - 1].is_ascii_alphanumeric() {
        pos -= 1;
    }
    if pos == 0 {
        return None;
    }
    while pos > 0 && text[pos - 1].is_ascii_alphanumeric() {
        pos -= 1;
    }
    Some(pos)
}

pub(crate) fn next(text: &[u8], at: usize) -> usize {
    let mut pos = at.min(text.len());
    while pos < text.len() && text[pos].is_ascii_alphanumeric() {
        pos += 1;
    }
    while pos < text.len() && !text[pos].is_ascii_alphanumeric() {
        pos += 1;
    }
    pos
}
