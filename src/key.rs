//! A key, named as the handbook names it (about_skplus/cmds_key_mappings.md):
//! `kp+`, `c-kp-`, `c-i`, `a-enter`, `s-tab`, `F2`, `left`, or a plain character.
//! A function key is written with a capital, `F2`, and read with a small `f`
//! too, which is how the recordings and the tools write it.
//!
//! The handbook has no way to write two modifiers held at once, and its `c-k-d` means
//! `c-k` and then `d`. So two modifiers are written run together before one dash:
//! `ca-=` is Ctrl and Alt held with `=`.

use std::fmt;

/// The key without its modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Base {
    /// A character from the main keys, as typed: `a`, `A`, `+`, a space.
    Char(char),
    /// A character key of the numeric keypad: `+ - * / .` and the digits.
    Keypad(char),
    /// Also the keypad's Enter: the two are one key here, with any modifier.
    Enter,
    Tab,
    Backspace,
    Esc,
    Insert,
    KeypadCenter,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    F(u8),
}

/// A group of commands in the list of keys that `f1` shows: its title, and each
/// command's keys and name. Keys are written as everywhere here, with ", "
/// between keys that do the same thing and a space before a command's second
/// key: "pgup, c-r", "c-q r".
#[derive(Debug, Clone, PartialEq)]
pub struct KeyGroup {
    pub title: &'static str,
    pub commands: Vec<(String, &'static str)>,
    /// Lines of behavior shown after the group's commands.
    pub note: &'static str,
}

/// One press: a key and the modifiers held with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub base: Base,
    pub ctrl: bool,
    pub alt: bool,
    /// Shift on a non-character key or an Alt chord. A typed character
    /// carries its own case, so `A` is `Char('A')` with `shift` false.
    pub shift: bool,
}

const NAMED: [(&str, Base); 15] = [
    ("enter", Base::Enter),
    ("tab", Base::Tab),
    ("bksp", Base::Backspace),
    ("esc", Base::Esc),
    ("ins", Base::Insert),
    ("kp-center", Base::KeypadCenter),
    ("del", Base::Delete),
    ("home", Base::Home),
    ("end", Base::End),
    ("pgup", Base::PageUp),
    ("pgdn", Base::PageDown),
    ("up", Base::Up),
    ("down", Base::Down),
    ("left", Base::Left),
    ("right", Base::Right),
];

impl Key {
    /// A key as a terminal reports it, brought to the one form each key has here.
    /// SKPlus, like DOS, cannot tell Ctrl-K from Ctrl-Shift-K, nor does it see Shift
    /// apart from the character it produces.
    pub fn new(base: Base, ctrl: bool, alt: bool, shift: bool) -> Key {
        match base {
            Base::Char(c) if ctrl || alt => Key {
                base: Base::Char(c.to_ascii_lowercase()),
                ctrl,
                alt,
                shift: shift && alt && !ctrl,
            },
            Base::Char(_) | Base::Keypad(_) => Key {
                base,
                ctrl,
                alt,
                shift: false,
            },
            _ => Key {
                base,
                ctrl,
                alt,
                shift,
            },
        }
    }

    /// Read one key in the handbook's notation. `None` if it is not one.
    pub fn parse(s: &str) -> Option<Key> {
        let (mods, rest) = match s.split_once('-') {
            Some((m, rest))
                if !m.is_empty() && !rest.is_empty() && m.chars().all(|c| "cas".contains(c)) =>
            {
                (m, rest)
            }
            _ => ("", s),
        };
        let base = parse_base(rest)?;
        Some(Key::new(
            base,
            mods.contains('c'),
            mods.contains('a'),
            mods.contains('s'),
        ))
    }
}

fn parse_base(s: &str) -> Option<Base> {
    if let Some((_, base)) = NAMED.iter().find(|(name, _)| *name == s) {
        return Some(*base);
    }
    if s == "space" {
        return Some(Base::Char(' '));
    }
    // The keypad's Enter, as the recordings and the tools name the key that
    // SKPlus was sent. Here it is Enter.
    if s == "kpenter" {
        return Some(Base::Enter);
    }
    let mut chars = s.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(c), None, _) => return Some(Base::Char(c)),
        (Some('k'), Some('p'), Some(c)) if chars.next().is_none() => {
            return "+-*/.=,0123456789".contains(c).then_some(Base::Keypad(c));
        }
        _ => {}
    }
    let n: u8 = s.strip_prefix(['f', 'F'])?.parse().ok()?;
    (1..=12).contains(&n).then_some(Base::F(n))
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut mods = String::new();
        for (held, letter) in [(self.ctrl, 'c'), (self.alt, 'a'), (self.shift, 's')] {
            if held {
                mods.push(letter);
            }
        }
        if !mods.is_empty() {
            write!(f, "{mods}-")?;
        }
        match self.base {
            Base::Char(' ') => write!(f, "space"),
            Base::Char(c) => write!(f, "{c}"),
            Base::Keypad(c) => write!(f, "kp{c}"),
            Base::F(n) => write!(f, "F{n}"),
            other => {
                let name = NAMED.iter().find(|(_, base)| *base == other);
                write!(f, "{}", name.map_or("?", |(name, _)| name))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handbook_names_read_and_print_the_same() {
        for name in [
            "kp+",
            "kp-",
            "kp*",
            "c-kp+",
            "c-kp-",
            "c-i",
            "c-m",
            "c-h",
            "a-enter",
            "s-tab",
            "tab",
            "enter",
            "bksp",
            "del",
            "ins",
            "esc",
            "F2",
            "F10",
            "left",
            "c-left",
            "c-pgup",
            "home",
            "a-1",
            "a-=",
            "a--",
            "ca-=",
            "ca--",
            "-",
            "+",
            "a",
            "A",
            "space",
            "c-space",
            "kp-center",
            "as-c",
        ] {
            let key = Key::parse(name).unwrap_or_else(|| panic!("{name} is a key"));
            assert_eq!(key.to_string(), name);
        }
    }

    #[test]
    fn keys_have_one_form() {
        assert_eq!(Key::parse("c-K"), Key::parse("c-k"));
        assert_eq!(
            Key::new(Base::Char('A'), false, false, true),
            Key::parse("A").unwrap()
        );
        assert_ne!(Key::parse("kp+"), Key::parse("+"));
        assert_ne!(Key::parse("c-i"), Key::parse("tab"));
        assert_ne!(Key::parse("c-m"), Key::parse("enter"));
        // A function key is read with a small f too, and written with a capital.
        assert_eq!(Key::parse("f2"), Key::parse("F2"));
        assert_eq!(Key::parse("s-f10").unwrap().to_string(), "s-F10");
        // The keypad's Enter is Enter, with any modifier.
        assert_eq!(Key::parse("kpenter"), Key::parse("enter"));
        assert_eq!(Key::parse("a-kpenter"), Key::parse("a-enter"));
        let k = Key::parse("ca-=").unwrap();
        assert!(k.ctrl && k.alt && k.base == Base::Char('='));
    }

    #[test]
    fn what_is_not_a_key() {
        for name in [
            "", "c-", "f0", "f13", "F0", "F13", "Ff1", "kp", "kpx", "enterr", "x-a",
        ] {
            assert_eq!(Key::parse(name), None, "{name:?}");
        }
    }
}
