//! The terminal: raw mode, the kitty keyboard protocol, keys as the library names
//! them, the terminal's own two colors, and the host's clipboard through it.

use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyCode, KeyEvent, KeyEventKind, KeyEventState,
    KeyModifiers, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::{execute, terminal};
use otl::key::{Base, Key};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::fs::File;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

/// The terminal while the program has it. Dropping it gives the terminal back as it
/// was, also when the program panics.
pub struct Session {
    /// The program draws on the terminal's second screen, and what was on the first
    /// comes back when it ends.
    own_screen: bool,
}

impl Session {
    /// Take the terminal: raw mode, and every key reported as a code. SKPlus's keys
    /// need that much of the protocol; at its mildest setting the keypad's + is
    /// still a plain "+". An error says why the terminal will not do.
    pub fn start(own_screen: bool) -> Result<Session, String> {
        terminal::enable_raw_mode().map_err(|e| format!("cannot take the terminal: {e}"))?;
        // From here on a failure gives the terminal back.
        let mut session = Session { own_screen: false };
        match terminal::supports_keyboard_enhancement() {
            Ok(true) => {}
            _ => {
                drop(session);
                return Err(
                    "this terminal lacks the kitty keyboard protocol, which otled needs \
                     to tell SKPlus's keys apart (kp+ from +, c-i from tab). \
                     WezTerm has it with enable_kitty_keyboard = true."
                        .to_string(),
                );
            }
        }
        // The second screen first: a terminal keeps the keyboard's setting per screen.
        if own_screen {
            execute!(io::stdout(), terminal::EnterAlternateScreen)
                .map_err(|e| format!("cannot take the screen: {e}"))?;
            session.own_screen = true;
        }
        // With every key a code, a shifted key arrives as the key and Shift; the
        // alternate keys add the character the two make ("1" and Shift: "!").
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
            | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS;
        execute!(io::stdout(), PushKeyboardEnhancementFlags(flags))
            .map_err(|e| format!("cannot set up the keyboard: {e}"))?;
        // A paste then arrives whole and marked as one, not as typed keys.
        execute!(io::stdout(), EnableBracketedPaste)
            .map_err(|e| format!("cannot set up pasting: {e}"))?;
        Ok(session)
    }

    /// Ask the terminal for the colors of its text and its background. `None` if
    /// it does not tell both. To be asked before the first key is read: what the
    /// terminal sends until its answer is complete is taken as part of the answer.
    pub fn colors(&self) -> Option<Colors> {
        // crossterm reads no color, and would take the answer for typed keys. So
        // the answer is read here, from the terminal itself. The last question is
        // one every terminal answers (is it well?), which says the others have
        // had their turn. A terminal that says nothing is given up on.
        let mut tty = File::open("/dev/tty").ok()?;
        let mut out = io::stdout();
        out.write_all(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[5n")
            .ok()?;
        out.flush().ok()?;
        let until = Instant::now() + Duration::from_secs(1);
        let mut answer = Vec::new();
        while !answer.ends_with(b"\x1b[0n") {
            let left = until.checked_duration_since(Instant::now())?;
            let wait = Timespec {
                tv_sec: left.as_secs() as i64,
                tv_nsec: left.subsec_nanos().into(),
            };
            let mut fds = [PollFd::new(&tty, PollFlags::IN)];
            if poll(&mut fds, Some(&wait)).ok()? == 0 {
                return None;
            }
            let mut some = [0u8; 256];
            let n = tty.read(&mut some).ok()?;
            if n == 0 {
                return None;
            }
            answer.extend_from_slice(&some[..n]);
        }
        Colors::in_answer(&answer)
    }
}

/// A color as its red, green and blue.
pub type Rgb = (u8, u8, u8);

/// The terminal's own colors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colors {
    pub text: Rgb,
    pub background: Rgb,
}

impl Colors {
    /// The two colors in what a terminal sent back to `Session::colors`.
    fn in_answer(answer: &[u8]) -> Option<Colors> {
        Some(Colors {
            text: color_in(answer, b"\x1b]10;rgb:")?,
            background: color_in(answer, b"\x1b]11;rgb:")?,
        })
    }
}

/// The color after `start` in a terminal's answer: three numbers in hexadecimal
/// with a slash between them, each of one to four digits and a share of the most
/// that so many digits hold ("b2b2" of "ffff", "8" of "f").
fn color_in(answer: &[u8], start: &[u8]) -> Option<Rgb> {
    let at = answer.windows(start.len()).position(|w| w == start)? + start.len();
    let rest = &answer[at..];
    let len = rest
        .iter()
        .position(|&b| !b.is_ascii_hexdigit() && b != b'/')
        .unwrap_or(rest.len());
    let text = std::str::from_utf8(&rest[..len]).ok()?;
    let mut parts = text.split('/').map(|part| {
        let value = u32::from_str_radix(part, 16).ok()?;
        let most = match part.len() {
            1..=4 => 16u32.pow(part.len() as u32) - 1,
            _ => return None,
        };
        Some(((value * 255 + most / 2) / most) as u8)
    });
    let rgb = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(rgb)
}

/// Put a text on the host's clipboard, through the terminal (OSC 52). Whether the
/// terminal did so it does not say; WezTerm does.
pub fn copy_out(text: &str) -> io::Result<()> {
    let mut out = io::stdout();
    out.write_all(copy_sequence(text).as_bytes())?;
    out.flush()
}

/// What tells a terminal to put `text` on the clipboard: the text in base64.
fn copy_sequence(text: &str) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::from("\x1b]52;c;");
    for three in text.as_bytes().chunks(3) {
        let n = three.iter().fold(0u32, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - three.len()));
        for i in 0..4 {
            if i <= three.len() {
                out.push(DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out.push('\x07');
    out
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        if self.own_screen {
            let _ = execute!(
                io::stdout(),
                terminal::LeaveAlternateScreen,
                crossterm::cursor::Show
            );
        }
        let _ = terminal::disable_raw_mode();
    }
}

/// A key press as the library names it. `None` for what is not one: a release, a
/// modifier on its own, a key SKPlus has no use for.
pub fn key_of(ev: &KeyEvent) -> Option<Key> {
    if ev.kind == KeyEventKind::Release {
        return None;
    }
    let keypad = ev.state.contains(KeyEventState::KEYPAD);
    let base = match ev.code {
        KeyCode::Char(c) if keypad => Base::Keypad(c),
        KeyCode::Char(c) => Base::Char(typed(c, ev)),
        // The keypad's Enter too.
        KeyCode::Enter => Base::Enter,
        KeyCode::Tab | KeyCode::BackTab => Base::Tab,
        KeyCode::Backspace => Base::Backspace,
        KeyCode::Esc => Base::Esc,
        KeyCode::Insert => Base::Insert,
        KeyCode::KeypadBegin => Base::KeypadCenter,
        KeyCode::Delete => Base::Delete,
        KeyCode::Home => Base::Home,
        KeyCode::End => Base::End,
        KeyCode::PageUp => Base::PageUp,
        KeyCode::PageDown => Base::PageDown,
        KeyCode::Up => Base::Up,
        KeyCode::Down => Base::Down,
        KeyCode::Left => Base::Left,
        KeyCode::Right => Base::Right,
        KeyCode::F(n) => Base::F(n),
        _ => return None,
    };
    // Crossterm can return the shifted letter with Shift cleared. Under the
    // kitty protocol an unshifted Alt chord still carries the base letter.
    let shifted_alt_letter = ev.modifiers == KeyModifiers::ALT
        && matches!(ev.code, KeyCode::Char(c) if c.is_ascii_uppercase());
    let shift = ev.modifiers.contains(KeyModifiers::SHIFT)
        || ev.code == KeyCode::BackTab
        || shifted_alt_letter;
    Some(Key::new(
        base,
        ev.modifiers.contains(KeyModifiers::CONTROL),
        ev.modifiers.contains(KeyModifiers::ALT),
        shift,
    ))
}

/// The character a key types. The terminal reports a letter key as its small
/// letter and says apart whether Shift is held or Caps Lock is on. (Where it also
/// sends the shifted character, crossterm has put that in and taken Shift out.)
fn typed(c: char, ev: &KeyEvent) -> char {
    let shift = ev.modifiers.contains(KeyModifiers::SHIFT);
    let caps = ev.state.contains(KeyEventState::CAPS_LOCK);
    match (shift, caps) {
        (true, false) if c.is_lowercase() => c.to_uppercase().next().unwrap_or(c),
        (false, true) if c.is_lowercase() => c.to_uppercase().next().unwrap_or(c),
        (false, true) if c.is_uppercase() => c.to_lowercase().next().unwrap_or(c),
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(code: KeyCode, mods: KeyModifiers, state: KeyEventState) -> String {
        let mut ev = KeyEvent::new(code, mods);
        ev.state = state;
        key_of(&ev).map_or("none".to_string(), |k| k.to_string())
    }

    // The events below are what crossterm 0.29 reported in WezTerm (nightly 20261203,
    // enable_kitty_keyboard = true) with the flags Session::start sets.
    #[test]
    fn wezterm_events_get_their_handbook_names() {
        let (none, pad) = (KeyEventState::NONE, KeyEventState::KEYPAD);
        let (plain, ctrl, alt, shift) = (
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SHIFT,
        );
        assert_eq!(name(KeyCode::Char('+'), plain, pad), "kp+");
        assert_eq!(name(KeyCode::Char('-'), ctrl, pad), "c-kp-");
        assert_eq!(name(KeyCode::Char('*'), plain, pad), "kp*");
        assert_eq!(name(KeyCode::KeypadBegin, plain, pad), "kp-center");
        assert_eq!(name(KeyCode::Char('C'), alt | shift, none), "as-c");
        assert_eq!(name(KeyCode::Char('C'), alt, none), "as-c");
        assert_eq!(name(KeyCode::Char('+'), plain, none), "+");
        assert_eq!(name(KeyCode::Char('A'), shift, none), "A");
        assert_eq!(name(KeyCode::Char('i'), ctrl, none), "c-i");
        assert_eq!(name(KeyCode::Tab, plain, none), "tab");
        assert_eq!(name(KeyCode::BackTab, shift, none), "s-tab");
        assert_eq!(name(KeyCode::Char('m'), ctrl, none), "c-m");
        assert_eq!(name(KeyCode::Enter, plain, none), "enter");
        assert_eq!(name(KeyCode::Enter, alt, none), "a-enter");
        assert_eq!(name(KeyCode::Enter, plain, pad), "enter");
        assert_eq!(name(KeyCode::Enter, alt, pad), "a-enter");
        assert_eq!(name(KeyCode::Char('h'), ctrl, none), "c-h");
        assert_eq!(name(KeyCode::Backspace, plain, none), "bksp");
        assert_eq!(name(KeyCode::Backspace, ctrl, none), "c-bksp");
        assert_eq!(name(KeyCode::Left, ctrl, none), "c-left");
        assert_eq!(name(KeyCode::Home, plain, pad), "home");
        assert_eq!(name(KeyCode::Char('='), ctrl | alt, none), "ca-=");
        assert_eq!(name(KeyCode::F(2), plain, none), "F2");
        assert_eq!(name(KeyCode::CapsLock, plain, none), "none");
    }

    /// What puts a text on the clipboard holds it in base64, whatever its length
    /// leaves over.
    #[test]
    fn a_text_for_the_clipboard_is_in_base64() {
        assert_eq!(copy_sequence(""), "\x1b]52;c;\x07");
        assert_eq!(copy_sequence("M"), "\x1b]52;c;TQ==\x07");
        assert_eq!(copy_sequence("Ma"), "\x1b]52;c;TWE=\x07");
        assert_eq!(copy_sequence("Man"), "\x1b]52;c;TWFu\x07");
        assert_eq!(
            copy_sequence("≡ a note\nline 2"),
            "\x1b]52;c;4omhIGEgbm90ZQpsaW5lIDI=\x07"
        );
        assert_eq!(copy_sequence("\u{fb}\u{ff}"), "\x1b]52;c;w7vDvw==\x07");
    }

    #[test]
    fn a_release_is_not_a_press() {
        let mut ev = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        ev.kind = KeyEventKind::Release;
        assert_eq!(key_of(&ev), None);
    }

    // What WezTerm (nightly 20261204) sent back to `Session::colors`, in its default
    // colors. Before it, the rest of its answer to crossterm's question about the
    // keyboard, which crossterm had not waited for.
    #[test]
    fn wezterm_tells_its_colors() {
        let answer = b"\x1b[?65;4;6;18;22;52c\x1b]10;rgb:b2b2/b2b2/b2b2\x1b\\\
                       \x1b]11;rgb:0000/0000/0000\x1b\\\x1b[0n";
        assert_eq!(
            Colors::in_answer(answer),
            Some(Colors {
                text: (0xb2, 0xb2, 0xb2),
                background: (0, 0, 0),
            })
        );
    }

    #[test]
    fn a_color_is_three_numbers_of_one_to_four_digits() {
        let color = |text: &str| {
            color_in(
                format!("\x1b]11;rgb:{text}\x07").as_bytes(),
                b"\x1b]11;rgb:",
            )
        };
        assert_eq!(color("fdfd/f6f6/e3e3"), Some((0xfd, 0xf6, 0xe3)));
        assert_eq!(color("fd/f6/e3"), Some((0xfd, 0xf6, 0xe3)));
        assert_eq!(color("f/8/0"), Some((255, 136, 0)));
        assert_eq!(color("fff/800/000"), Some((255, 128, 0)));
        assert_eq!(color("ffff/8000"), None);
        assert_eq!(color("ffff/8000/0000/ffff"), None);
        assert_eq!(color("fffff/8000/0000"), None);
        assert_eq!(color("ffff//0000"), None);
    }

    #[test]
    fn a_terminal_that_tells_one_color_or_none_tells_no_colors() {
        assert_eq!(Colors::in_answer(b"\x1b[0n"), None);
        assert_eq!(
            Colors::in_answer(b"\x1b]11;rgb:0000/0000/0000\x1b\\\x1b[0n"),
            None
        );
    }
}
