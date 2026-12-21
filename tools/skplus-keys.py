#!/usr/bin/env python3
"""Send keys to the program on the X display in $DISPLAY and take pictures of it.
Used by tools/skplus-run.sh; needs python-xlib (tools/skplus-setup.sh).

  skplus-keys.py TOKEN...

  f2 enter esc down kp+ c-k a-enter s-tab   a key, named as the handbook names it
                                            (about_skplus/cmds_key_mappings.md); one key
                                            to a token, so c-k-d is written: c-k d
  ca-=                                      two modifiers held at once
  text:Hello there                          type the characters
  sleep:0.5                                 wait that many seconds
  away:31                                   switch away from the test WezTerm for 31 seconds, then back
  shot:NAME                                 save the window, twice its size, as $SKPLUS_OUT/NAME.png
  blink:NAME[:WxH+X+Y]                      save it as NAME_a.png, then again as NAME_b.png once it
                                            looks different (the cursor blinked), in that part of
                                            the picture if one is given; gives up after 5 s
"""
import os
import re
import subprocess
import sys
import time


MODS = {"c": "Control_L", "a": "Alt_L", "s": "Shift_L"}
NAMED = {"enter": "Return", "tab": "Tab", "bksp": "BackSpace", "esc": "Escape", "ins": "Insert",
         "del": "Delete", "home": "Home", "end": "End", "pgup": "Prior", "pgdn": "Next",
         "up": "Up", "down": "Down", "left": "Left", "right": "Right", "space": "space",
         "kp-center": "KP_Begin", "kpenter": "KP_Enter", "kp+": "KP_Add", "kp-": "KP_Subtract", "kp*": "KP_Multiply",
         "kp/": "KP_Divide", "kp.": "KP_Decimal"}
# Characters of a US keyboard: the key's X name, and whether Shift is held.
PLAIN = {" ": "space", "-": "minus", "=": "equal", "[": "bracketleft", "]": "bracketright",
         "\\": "backslash", ";": "semicolon", "'": "apostrophe", ",": "comma", ".": "period",
         "/": "slash", "`": "grave"}
SHIFTED = {"_": "minus", "+": "equal", "{": "bracketleft", "}": "bracketright", "|": "backslash",
           ":": "semicolon", '"': "apostrophe", "<": "comma", ">": "period", "?": "slash",
           "~": "grave", "!": "1", "@": "2", "#": "3", "$": "4", "%": "5", "^": "6", "&": "7",
           "*": "8", "(": "9", ")": "0"}


def x_key(name):
    """A handbook key name as (X key name, modifier letters), or None."""
    mods, rest = "", name
    m = re.fullmatch(r"([cas]+)-(.+)", name)
    if m:
        mods, rest = m.groups()
    if rest in NAMED:
        return NAMED[rest], mods
    if re.fullmatch(r"[fF]([1-9]|1[0-2])", rest):
        return rest.upper(), mods
    if re.fullmatch(r"kp[0-9]", rest):
        return "KP_" + rest[2], mods
    if len(rest) != 1:
        return None
    if rest in PLAIN:
        return PLAIN[rest], mods
    if rest in SHIFTED:
        return SHIFTED[rest], mods + "s"
    if rest.isascii() and rest.isalnum():
        return rest.lower(), mods + ("s" if rest.isupper() else "")
    return None


def keycode(name):
    code = d.keysym_to_keycode(XK.string_to_keysym(name))
    if code == 0:
        sys.exit("skplus-keys: no such key: " + name)
    return code


def press(name, down):
    xtest.fake_input(d, X.KeyPress if down else X.KeyRelease, keycode(name))
    d.sync()
    time.sleep(0.05)


def tap(name):
    key = x_key(name)
    if key is None:
        sys.exit("skplus-keys: not a key: " + name)
    xname, mods = key
    held = [MODS[m] for m in "cas" if m in mods]
    for m in held:
        press(m, True)
    press(xname, True)
    press(xname, False)
    for m in reversed(held):
        press(m, False)
    time.sleep(0.12)  # SKPlus drops keys that come faster


def away(seconds):
    """Give a second window focus on otled-run's private display."""
    current = d.get_input_focus().focus
    if not hasattr(current, "get_wm_class") or "otl-otled" not in (current.get_wm_class() or ()):
        sys.exit("skplus-keys: away needs the focused test WezTerm")
    other = d.screen().root.create_window(0, 0, 1, 1, 0, X.CopyFromParent)
    other.map()
    try:
        other.set_input_focus(X.RevertToParent, X.CurrentTime)
        d.sync()
        time.sleep(seconds)
    finally:
        current.set_input_focus(X.RevertToParent, X.CurrentTime)
        other.destroy()
        d.sync()


def shot(name):
    if not name or "/" in name:
        sys.exit("skplus-keys: give the picture a name without a path")
    # The program's window is the largest one showing; with none, take the whole screen.
    root = d.screen().root
    showing = [w for w in root.query_tree().children if w.get_attributes().map_state == X.IsViewable]
    target = max(showing, key=lambda w: w.get_geometry().width * w.get_geometry().height, default=None)
    out = os.path.join(os.environ.get("SKPLUS_OUT", "."), name + ".png")
    subprocess.run(["import", "-display", os.environ["DISPLAY"], "-window",
                    hex(target.id) if target else "root", out], check=True)
    subprocess.run(["convert", out, "-scale", "200%", out], check=True)
    return out


def pixels(png, part):
    """A hash of the picture's pixels (the file itself also holds the time it was made)."""
    crop = ["-crop", part, "+repage"] if part else []
    return subprocess.run(["convert", png, *crop, "-format", "%#", "info:"], check=True, capture_output=True).stdout


def blink(name, part):
    first = pixels(shot(name + "_a"), part)
    until = time.time() + 5
    while time.time() < until:
        time.sleep(0.07)
        second = shot(name + "_b")
        if pixels(second, part) != first:
            return
    os.remove(second)


if __name__ == "__main__":
    from Xlib import X, XK, display
    from Xlib.ext import xtest

    d = display.Display()
    for tok in sys.argv[1:]:
        if tok.startswith("sleep:"):
            time.sleep(float(tok[6:]))
        elif tok.startswith("away:"):
            away(float(tok[5:]))
        elif tok.startswith("shot:"):
            shot(tok[5:])
        elif tok.startswith("blink:"):
            name, _, part = tok[6:].partition(":")
            blink(name, part)
        elif tok.startswith("text:"):
            for ch in tok[5:]:
                tap("space" if ch == " " else ch)
        else:
            tap(tok)
