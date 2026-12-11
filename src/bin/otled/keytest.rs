//! `otled --keytest`: asks for SKPlus's keys one at a time and says how each arrived.

use crate::term::{key_of, Session};
use crossterm::event::{read, Event};
use otl::key::Key;
use std::io::{self, Write};

/// The keys to ask for, with what to press. The first lines are the ones a terminal
/// is most likely to get wrong.
const WANTED: [(&str, &str); 30] = [
    ("kp-center", "keypad 5 with Num Lock off"),
    ("kp+", "plus on the numeric keypad"),
    ("kp-", "minus on the numeric keypad"),
    ("kp*", "star on the numeric keypad"),
    ("c-kp+", "Ctrl with keypad plus"),
    ("c-kp-", "Ctrl with keypad minus"),
    ("+", "the ordinary plus (Shift with =)"),
    ("-", "the ordinary minus"),
    ("tab", "Tab"),
    ("c-i", "Ctrl with I"),
    ("s-tab", "Shift with Tab"),
    ("enter", "Enter"),
    ("c-m", "Ctrl with M"),
    ("a-enter", "Alt with Enter"),
    ("bksp", "Backspace"),
    ("c-h", "Ctrl with H"),
    ("del", "Delete"),
    ("c-left", "Ctrl with left arrow"),
    ("c-right", "Ctrl with right arrow"),
    ("c-up", "Ctrl with up arrow"),
    ("c-down", "Ctrl with down arrow"),
    ("c-pgup", "Ctrl with Page Up"),
    ("F2", "F2"),
    ("F9", "F9"),
    ("c-k", "Ctrl with K"),
    ("c-q", "Ctrl with Q"),
    ("c-s", "Ctrl with S"),
    ("a-=", "Alt with ="),
    ("ca--", "Ctrl and Alt with the ordinary minus"),
    ("esc", "Esc"),
];

/// The next key press; what is not one (a release, a modifier alone) is passed over.
fn next_key() -> io::Result<Key> {
    loop {
        if let Event::Key(ev) = read()? {
            if let Some(key) = key_of(&ev) {
                return Ok(key);
            }
        }
    }
}

// Raw mode: a line ends with CR LF.
fn say(text: &str) -> io::Result<()> {
    let mut out = io::stdout();
    write!(out, "{}", text.replace('\n', "\r\n"))?;
    out.flush()
}

/// Run the test. `Ok(true)` if every key arrived as expected.
pub fn run() -> Result<bool, String> {
    let session = Session::start(false)?;
    let result = ask_all().map_err(|e| e.to_string());
    drop(session);
    let (wrong, skipped) = result?;

    let good = WANTED.len() - wrong.len() - skipped.len();
    println!();
    println!("{good} of {} keys arrived as expected.", WANTED.len());
    for (want, got) in &wrong {
        println!("  wrong: wanted {want}, got {got}");
    }
    if !skipped.is_empty() {
        println!("  skipped: {}", skipped.join(" "));
    }
    Ok(wrong.is_empty() && skipped.is_empty())
}

type Wrong = Vec<(&'static str, String)>;

fn ask_all() -> io::Result<(Wrong, Vec<&'static str>)> {
    say("otled key test. Press each key asked for, once.\n")?;
    say("Space skips a key your keyboard does not have.\n\n")?;
    let space = Key::parse("space").expect("a key");
    let (mut wrong, mut skipped) = (Vec::new(), Vec::new());
    for (name, how) in WANTED {
        let want = Key::parse(name).expect("the list holds keys");
        say(&format!("{name:8} {how:38} "))?;
        let got = next_key()?;
        if got == want {
            say("ok\n")?;
        } else if got == space {
            say("skipped\n")?;
            skipped.push(name);
        } else {
            say(&format!("WRONG: arrived as {got}\n"))?;
            wrong.push((name, got.to_string()));
        }
    }
    Ok((wrong, skipped))
}
