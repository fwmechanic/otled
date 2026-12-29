#!/usr/bin/env python3
"""Run the real otled in a pseudo-terminal, with no X server and no terminal
program: answer its questions as a terminal with the kitty keyboard protocol
does, send it keys as such a terminal sends them, and keep what it says and
saves. A run takes about a second. For a key that works in the tests and did
not in the terminal: the reported keys again, through the real binary, with the
log of what otled took each for.

  tools/otled-pty.py [-g COLSxROWS] NAME FILE [TOKEN...]

Copies FILE to a new folder target/otled/NAME.XXXXXX/ (named at the end of
the output), runs target/release/otled on the copy ($OTLED_BIN names another
binary), and leaves in that folder:
  config/     private XDG_CONFIG_HOME for otled, including any URL rules
  NAME.otl    the copy as otled left it. A legacy .OTL input is converted to
              the new format first with target/release/otl-convert. To save,
              use c-k d from the outline or f10 f10 f10 f2 from either view.
  keys.log    a line for each key as otled took it (its OTLED_KEYLOG), with the
              cursor's headline after it and what the status line said
  screen.txt  the screen after the last TOKEN as text, if otled was still
              running then; needs pyte, which tools/skplus-setup.sh puts in
              target/skplus/venv (this goes on with that Python by itself)
  out.bin     every byte otled wrote to the terminal
  opened.txt  what otled gave to xdg-open (a stand-in; nothing is opened)
  exit.txt    otled's exit status, if it ended by itself
The log is printed too.

TOKENs, as for tools/otled-run.sh:
  f2 enter esc down kp+ c-k a-enter s-tab   a key, named as the handbook names it; one
                                            key to a token, so c-k-d is written: c-k d
  ca-=                                      two modifiers held at once
  text:Hello there                          type the characters (of a US keyboard)
  away:31                                   report focus loss, wait 31 seconds, then report focus gained
  sleep:0.5                                 wait that many seconds
and two that are this tool's own:
  paste:FILE                                terminal paste of FILE (c-v and a-y read
                                            the last FILE pasted, or nothing)
  raw:\\x1b[57441;2u                         these bytes as they are (Python's escapes)

What this cannot show is what a terminal makes of a key: the bytes here are the
ones WezTerm was seen to send. For that, and for pictures, tools/otled-run.sh.
"""
import fcntl
import math
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
from functools import partial
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
# pyte reads the screen out of what otled wrote. The harness's Python has it;
# this goes on there if the Python it was started with has not.
VENV = REPO / "target/skplus/venv/bin/python"
try:
    import pyte
except ImportError:
    pyte = None
    if __name__ == "__main__" and VENV.exists() and "OTLED_PTY_VENV" not in os.environ:
        os.execve(VENV, [str(VENV), __file__, *sys.argv[1:]], dict(os.environ, OTLED_PTY_VENV="1"))

# The kitty keyboard protocol with every key reported as an escape code, and the
# shifted character beside the key's own (the flags otled asks for, term.rs).
LETTER = {"up": "A", "down": "B", "right": "C", "left": "D", "home": "H", "end": "F",
          "kp-center": "E", "f1": "P", "f2": "Q", "f4": "S"}
TILDE = {"ins": 2, "del": 3, "pgup": 5, "pgdn": 6, "f3": 13, "f5": 15, "f6": 17, "f7": 18,
         "f8": 19, "f9": 20, "f10": 21, "f11": 23, "f12": 24}
CODE = {"enter": 13, "tab": 9, "bksp": 127, "esc": 27, "space": 32, "kp.": 57409, "kp/": 57410,
        "kp*": 57411, "kp-": 57412, "kp+": 57413, "kpenter": 57414,
        **{"kp%d" % n: 57399 + n for n in range(10)}}
# A US keyboard's shifted characters, and the key each is on.
SHIFTED = {"_": "-", "+": "=", "{": "[", "}": "]", "|": "\\", ":": ";", '"': "'", "<": ",",
           ">": ".", "?": "/", "~": "`", "!": "1", "@": "2", "#": "3", "$": "4", "%": "5",
           "^": "6", "&": "7", "*": "8", "(": "9", ")": "0"}


def key_bytes(name):
    """What the terminal sends for a key named as the handbook names it."""
    mods, rest = "", name
    m = re.fullmatch(r"([cas]+)-(.+)", name)
    if m:
        mods, rest = m.groups()
    shifted = len(rest) == 1 and (rest in SHIFTED or rest.isupper())
    bits = 1 + ("s" in mods or shifted) + 2 * ("a" in mods) + 4 * ("c" in mods)
    with_mods = ";%d" % bits if bits > 1 else ""
    low = rest.lower()
    if low in LETTER:
        return ("\x1b[" + ("1" + with_mods if with_mods else "") + LETTER[low]).encode()
    if low in TILDE:
        return ("\x1b[%d%s~" % (TILDE[low], with_mods)).encode()
    if low in CODE:
        return ("\x1b[%d%su" % (CODE[low], with_mods)).encode()
    if len(rest) != 1 or not " " <= rest <= "~":
        sys.exit("otled-pty: not a key: " + name)
    if shifted:
        own = SHIFTED.get(rest, rest.lower())
        return ("\x1b[%d:%d;%du" % (ord(own), ord(rest), bits)).encode()
    return ("\x1b[%d%su" % (ord(rest), with_mods)).encode()


def paste_bytes(run, text):
    """Publish this clipboard only when its turn comes in the input stream."""
    (run / "paste.txt").write_bytes(text)
    # WezTerm sends a paste's line ends as carriage returns.
    return b"\x1b[200~" + text.replace(b"\r\n", b"\r").replace(b"\n", b"\r") + b"\x1b[201~"


def delay(value):
    try:
        seconds = float(value)
        if math.isfinite(seconds) and seconds >= 0:
            return seconds
    except ValueError:
        pass
    sys.exit("otled-pty: expected a finite, nonnegative delay: %s" % value)


def size(value):
    m = re.fullmatch(r"([0-9]{1,5})x([0-9]{1,5})", value)
    if m:
        cols, rows = map(int, m.groups())
        if 1 <= cols <= 65535 and 1 <= rows <= 65535:
            return cols, rows
    sys.exit("otled-pty: not a size: %s (as in 100x30)" % value)


def sends(tokens, run):
    """Validate the tokens before forking. Defer clipboard changes until delivery."""
    out = []
    for tok in tokens:
        if tok.startswith("sleep:"):
            out.append(delay(tok[6:]))
        elif tok.startswith("away:"):
            out.extend([b"\x1b[O", delay(tok[5:]), b"\x1b[I"])
        elif tok.startswith("text:"):
            out.extend(key_bytes("space" if ch == " " else ch) for ch in tok[5:])
        elif tok.startswith("paste:"):
            out.append(partial(paste_bytes, run, Path(tok[6:]).read_bytes()))
        elif tok.startswith("raw:"):
            out.append(tok[4:].encode("latin-1").decode("unicode_escape").encode("latin-1"))
        else:
            out.append(key_bytes(tok))
    return out


def stand_ins(run):
    """An xdg-open and a wl-paste of the run's own, first in otled's PATH."""
    (run / "bin").mkdir()
    for name, body in (
        ("xdg-open", 'printf \'%s\\n\' "$@" >> "$(dirname "$0")/../opened.txt"\n'),
        ("wl-paste", '[ -f "$(dirname "$0")/../paste.txt" ] || { echo "Nothing is copied" >&2; exit 1; }\n'
                     'cat "$(dirname "$0")/../paste.txt"\n'),
    ):
        path = run / "bin" / name
        path.write_text("#!/bin/sh\n" + body)
        path.chmod(0o755)


# Keyboard flags, terminal attributes, the two colors and terminal status.
ANSWERS = {
    b"\x1b[?u": b"\x1b[?0u",
    b"\x1b[c": b"\x1b[?62;c",
    b"\x1b]10;?": b"\x1b]10;rgb:b2b2/b2b2/b2b2\x1b\\",
    b"\x1b]11;?": b"\x1b]11;rgb:0000/0000/0000\x1b\\",
    b"\x1b[5n": b"\x1b[0n",
}
QUERIES = re.compile(b"|".join(map(re.escape, ANSWERS)))
OVERLAP = max(map(len, ANSWERS)) - 1


def answers(seen, start):
    """Reply in order, once per question, even across two or more reads."""
    return b"".join(ANSWERS[q.group()] for q in QUERIES.finditer(seen, max(start - OVERLAP, 0))
                    if q.end() > start)


def send(fd, data):
    pending = memoryview(data)
    while pending:
        pending = pending[os.write(fd, pending):]


def drive(binary, run, file, todo, cols, rows):
    """Runs otled on the file; gives all it wrote and its exit status (None if
    it had to be stopped)."""
    env = dict(os.environ, PATH="%s:%s" % (run / "bin", os.environ["PATH"]), TERM="xterm-256color",
               XDG_CONFIG_HOME=str(run / "config"), OTLED_KEYLOG=str(run / "keys.log"))
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(run)
        # At most 4 GB, as cargo's runs get (.cargo/config.toml).
        os.execvpe("prlimit", ["prlimit", "--as=4294967296", "--core=0", str(binary), file], env)
    seen = bytearray()
    alive = True

    def pump(wait):
        nonlocal alive
        until = time.monotonic() + wait
        while alive and time.monotonic() < until:
            ready, _, _ = select.select([fd], [], [], 0.02)
            if fd not in ready:
                continue
            try:
                data = os.read(fd, 65536)
            except OSError:
                data = b""
            if not data:
                alive = False
                return
            start = len(seen)
            seen.extend(data)
            send(fd, answers(seen, start))

    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        pump(0.6)
        for step in todo:
            if not alive:
                break
            if isinstance(step, float):
                pump(step)
            else:
                send(fd, step() if callable(step) else step)
                pump(0.05)
        pump(0.3)
    finally:
        os.close(fd)
        if alive:
            # The terminal is gone. Reap the child even on a driver error.
            for sig in (None, signal.SIGTERM, signal.SIGKILL):
                if sig:
                    os.kill(pid, sig)
                if gone(pid, 2):
                    break
        else:
            status = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    return seen, None if alive else status


def gone(pid, seconds):
    """Waits that long for the process to end."""
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        if os.waitpid(pid, os.WNOHANG)[0] != 0:
            return True
        time.sleep(0.05)
    return False


def screen_text(seen, cols, rows):
    """The screen that those bytes leave, or None without pyte."""
    if pyte is None:
        return None
    screen = pyte.Screen(cols, rows)
    pyte.Stream(screen).feed(seen.decode("utf-8", "replace"))
    return "\n".join(line.rstrip() for line in screen.display) + "\n"


def main():
    args = sys.argv[1:]
    cols, rows = 80, 24
    if args[:1] == ["-g"] and len(args) > 1:
        cols, rows = size(args[1])
        args = args[2:]
    if len(args) < 2 or args[0].startswith("-"):
        sys.exit(__doc__.split("\n\n")[1].strip("\n"))
    name, given, tokens = args[0], Path(args[1]), args[2:]
    if name in ("", ".", "..") or "/" in name:
        sys.exit("otled-pty: give the run a name without a path")
    binary = Path(os.environ.get("OTLED_BIN", REPO / "target/release/otled"))
    if not binary.exists():
        sys.exit("otled-pty: no %s (make build)" % binary)
    if not given.is_file():
        sys.exit("otled-pty: no such file: %s" % given)
    (REPO / "target/otled").mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix=name + ".", dir=REPO / "target/otled"))
    file = name + ".otl"
    original = given.read_bytes()
    if original[:2] == b"\x1a\x93":
        converter = REPO / "target/release/otl-convert"
        if not converter.is_file():
            sys.exit("otled-pty: legacy input needs %s (make build)" % converter)
        source = run / "source.OTL"
        source.write_bytes(original)
        result = subprocess.run([str(converter), str(source)])
        if result.returncode != 0:
            sys.exit("otled-pty: otl-convert failed on %s" % given)
        original = (run / "source.otl").read_bytes()
    (run / file).write_bytes(original)
    stand_ins(run)
    todo = sends(tokens, run)
    seen, status = drive(binary.resolve(), run, file, todo, cols, rows)
    (run / "out.bin").write_bytes(seen)
    if status is not None:
        (run / "exit.txt").write_text("%d\n" % status)
    text = None if status is not None else screen_text(seen, cols, rows)
    if text is not None:
        (run / "screen.txt").write_text(text)
    log = run / "keys.log"
    if log.exists():
        sys.stdout.write(log.read_text(errors="replace"))
    if (run / "opened.txt").exists():
        print("opened:\n" + "".join("  " + line for line in (run / "opened.txt").open()), end="")
    print("otled ended: exit %d" % status if status is not None else "otled was still running")
    same = (run / file).read_bytes() == original
    print("file: as given" if same else "file: differs from the one given -> %s" % (run / file))
    if text is None and status is None:
        print("no screen.txt: no pyte (tools/skplus-setup.sh puts it in target/skplus/venv)")
    print("run:", run)
    if status:
        sys.exit(status if status > 0 else 128 - status)


if __name__ == "__main__":
    main()
