//! The terminal: raw mode, the kitty keyboard protocol, keys as the library names
//! them, the terminal's own two colors, and the host's clipboard through it.

use crossterm::event::{self, Event};
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange, KeyCode,
    KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::{execute, terminal};
use otl::key::{Base, Key};
use std::io::{self, Write};
use std::time::{Duration, Instant};

/// The terminal while the program has it. Dropping it gives the terminal back as it
/// was, also when the program panics.
pub struct Session {
    modes: Modes,
}

/// Only undo operations that succeeded. In particular, popping an unpushed
/// keyboard setting would change the calling program's protocol.
#[derive(Default)]
struct Modes {
    own_screen: bool,
    keyboard: bool,
    paste: bool,
    focus: bool,
}

impl Session {
    /// Take the terminal: raw mode, and every key reported as a code. SKPlus's keys
    /// need that much of the protocol; at its mildest setting the keypad's + is
    /// still a plain "+". An error says why the terminal will not do.
    pub fn start(own_screen: bool) -> Result<Session, String> {
        terminal::enable_raw_mode().map_err(|e| format!("cannot take the terminal: {e}"))?;
        // From here on a failure gives the terminal back.
        let mut session = Session {
            modes: Modes::default(),
        };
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
            session.modes.own_screen = true;
        }
        // With every key a code, a shifted key arrives as the key and Shift; the
        // alternate keys add the character the two make ("1" and Shift: "!").
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
            | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS;
        execute!(io::stdout(), PushKeyboardEnhancementFlags(flags))
            .map_err(|e| format!("cannot set up the keyboard: {e}"))?;
        session.modes.keyboard = true;
        // A paste then arrives whole and marked as one, not as typed keys.
        execute!(io::stdout(), EnableBracketedPaste)
            .map_err(|e| format!("cannot set up pasting: {e}"))?;
        session.modes.paste = true;
        if own_screen {
            execute!(io::stdout(), EnableFocusChange)
                .map_err(|e| format!("cannot request focus events: {e}"))?;
            session.modes.focus = true;
        }
        Ok(session)
    }

    /// Let Crossterm own the input stream throughout startup. An OSC reply
    /// appears as Alt+] followed by its payload and Alt+\ or Ctrl+G. Keep
    /// unrelated events in order, including a key sent with the final reply.
    pub fn colors(&self) -> (Option<Colors>, Vec<Event>) {
        let mut out = io::stdout();
        if out
            .write_all(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\")
            .and_then(|_| out.flush())
            .is_err()
        {
            return (None, Vec::new());
        }
        let until = Instant::now() + Duration::from_secs(1);
        read_colors(|| {
            let left = until.checked_duration_since(Instant::now())?;
            if event::poll(left).ok()? {
                event::read().ok()
            } else {
                None
            }
        })
    }
}

fn read_colors(mut next: impl FnMut() -> Option<Event>) -> (Option<Colors>, Vec<Event>) {
    // Keep all input in arrival order until we recognize an OSC response.
    // A user's Alt+] (leave hoist) has exactly the same opening event.
    let recognized = |s: &str| s.starts_with("10;") || s.starts_with("11;");
    let discard = |input: &mut [Option<Event>], candidate: &mut Vec<usize>, payload: &str| {
        if recognized(payload) {
            for i in candidate.drain(..) {
                input[i] = None;
            }
        } else {
            candidate.clear();
        }
    };
    let mut input = Vec::new();
    let mut reply = Vec::new();
    let mut candidate = Vec::new();
    let mut payload = String::new();
    let mut esc = None;
    let mut colors = None;
    while let Some(event) = next() {
        let index = input.len();
        input.push(Some(event));
        let Some(Event::Key(key)) = &input[index] else {
            continue;
        };
        let KeyCode::Char(c) = key.code else {
            esc = (key.code == KeyCode::Esc).then_some(index);
            continue;
        };
        let mods = key.modifiers;
        let split = esc.take().filter(|_| mods.is_empty());
        let alt = mods == KeyModifiers::ALT || split.is_some();
        if alt && c == ']' {
            discard(&mut input, &mut candidate, &payload);
            candidate.extend(split);
            candidate.push(index);
            payload.clear();
            continue;
        }
        if candidate.is_empty() {
            continue;
        }
        if (alt && c == '\\') || (mods == KeyModifiers::CONTROL && c == 'g') {
            if recognized(&payload) {
                candidate.extend(split);
                candidate.push(index);
                discard(&mut input, &mut candidate, &payload);
                reply.extend_from_slice(b"\x1b]");
                reply.extend_from_slice(payload.as_bytes());
                reply.push(7);
                colors = Colors::in_answer(&reply);
                if colors.is_some() {
                    break;
                }
            }
            candidate.clear();
            payload.clear();
        } else if !alt && (mods - KeyModifiers::SHIFT).is_empty() {
            payload.push(c);
            let possible = ["10;rgb:", "11;rgb:"].iter().any(|prefix| {
                if prefix.starts_with(&payload) {
                    return true;
                }
                let Some(rgb) = payload.strip_prefix(prefix) else {
                    return false;
                };
                let mut fields = rgb.split('/').peekable();
                for n in 0..3 {
                    let Some(part) = fields.next() else {
                        return true;
                    };
                    if part.len() > 4
                        || (part.is_empty() && fields.peek().is_some())
                        || !part.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return false;
                    }
                    if n == 2 {
                        return fields.peek().is_none();
                    }
                }
                false
            });
            if possible && payload.len() < 32 {
                candidate.push(index);
            } else if recognized(&payload) {
                // Unrelated key inside a split OSC. Leave it in the input.
                payload.pop();
            } else {
                candidate.clear();
            }
        }
    }
    // Do not turn a truncated report into text in the document.
    discard(&mut input, &mut candidate, &payload);
    (colors, input.into_iter().flatten().collect())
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

impl Modes {
    fn restore(&self, mut out: impl Write) {
        if self.focus {
            let _ = execute!(out, DisableFocusChange);
        }
        if self.paste {
            let _ = execute!(out, DisableBracketedPaste);
        }
        if self.keyboard {
            let _ = execute!(out, PopKeyboardEnhancementFlags);
        }
        if self.own_screen {
            let _ = execute!(out, terminal::LeaveAlternateScreen, crossterm::cursor::Show);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.modes.restore(io::stdout());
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

    #[test]
    fn cleanup_undoes_only_the_terminal_modes_that_were_installed() {
        let cleanup = |modes: &Modes| {
            let mut bytes = Vec::new();
            modes.restore(&mut bytes);
            bytes
        };
        let mut modes = Modes::default();
        assert!(cleanup(&modes).is_empty());
        modes.own_screen = true;
        let screen = cleanup(&modes);
        assert_eq!(screen, b"\x1b[?1049l\x1b[?25h");
        modes.keyboard = true;
        let keyboard = cleanup(&modes);
        assert_eq!(keyboard, [b"\x1b[<1u".as_slice(), &screen].concat());
        modes.paste = true;
        let paste = cleanup(&modes);
        assert_eq!(paste, [b"\x1b[?2004l".as_slice(), &keyboard].concat());
        modes.focus = true;
        assert_eq!(
            cleanup(&modes),
            [b"\x1b[?1004l".as_slice(), &paste].concat()
        );
        // The key tester has the keyboard and paste on the main screen.
        assert_eq!(
            cleanup(&Modes {
                keyboard: true,
                paste: true,
                ..Modes::default()
            }),
            b"\x1b[?2004l\x1b[<1u"
        );
    }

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
    fn timing_out_does_not_reorder_user_input() {
        let key = |c, m| Event::Key(KeyEvent::new(KeyCode::Char(c), m));
        let plain = |c| key(c, KeyModifiers::NONE);
        let alt = |c| key(c, KeyModifiers::ALT);
        let ctrl = |c| key(c, KeyModifiers::CONTROL);
        let user = vec![
            alt(']'),
            plain('x'),
            ctrl('4'),
            Event::Paste("xyz".into()),
            alt(']'),
            ctrl('g'),
        ];
        let mut events = user.clone().into_iter();
        assert_eq!(read_colors(|| events.next()), (None, user));
        let mut truncated = vec![alt(']')];
        truncated.extend("10;rgb:ffff".chars().map(plain));
        truncated.extend([Event::FocusLost, alt(']')]);
        truncated.extend("11;rgb:0/0/0".chars().map(plain));
        truncated.extend([ctrl('g'), plain('x')]);
        let mut iter = truncated.into_iter();
        assert_eq!(
            read_colors(|| iter.next()),
            (None, vec![Event::FocusLost, plain('x')])
        );
        let mut events = vec![alt(']')];
        events.extend("10;rgb:ffff/ffff/ffffax".chars().map(plain));
        let esc = Event::Key(KeyCode::Esc.into());
        events.extend([ctrl('g'), esc.clone()]);
        let mut iter = events.into_iter();
        assert_eq!(
            read_colors(|| iter.next()),
            (None, vec![plain('a'), plain('x'), esc])
        );
    }

    #[test]
    fn colors_preserve_joined_split_and_timed_out_input() {
        let plain = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        let alt = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
        let escape = Event::Key(KeyCode::Esc.into());
        let mut events = vec![plain('x'), Event::FocusLost, alt(']')];
        events.extend("10;rgb:f/f/f".chars().map(plain));
        events.extend([
            escape.clone(),
            plain('\\'),
            Event::Paste("paste".into()),
            Event::FocusGained,
            escape,
            plain(']'),
        ]);
        events.extend("11;rgb:0/0/0".chars().map(plain));
        events.extend([alt('\\'), plain('y')]);
        let mut iter = events.into_iter();
        let (colors, early) = read_colors(|| iter.next());
        assert_eq!(
            colors,
            Some(Colors {
                text: (255, 255, 255),
                background: (0, 0, 0)
            })
        );
        assert_eq!(
            early,
            [
                plain('x'),
                Event::FocusLost,
                Event::Paste("paste".into()),
                Event::FocusGained
            ]
        );
        assert_eq!(iter.next(), Some(plain('y')));
        let mut events = [plain('x'), alt(']')].into_iter();
        assert_eq!(
            read_colors(|| events.next()),
            (None, vec![plain('x'), alt(']')])
        );
    }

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
