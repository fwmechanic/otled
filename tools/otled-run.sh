#!/bin/bash
# Run the real otled in a WezTerm off screen, send it keys, and keep what it
# shows, says and saves. For what the tests cannot show: how the screen looks in
# a terminal, what the terminal makes of a key, a paste, a copy.
#
#   tools/otled-run.sh [-p PASTE.txt] [-s SCHEME] [-g COLSxROWS] NAME FILE [TOKEN...]
#
# Copies FILE to a new folder target/otled/NAME.XXXXXX/ (named at the end of
# the output), converts a legacy .OTL input to the new format first with
# target/release/otl-convert, starts target/release/otled on the copy in a
# WezTerm on a private X server, sends the TOKENs, and leaves in that folder:
#   config/     private XDG_CONFIG_HOME for otled, including any URL rules
#   NAME.otl       the copy as otled left it. To save, use c-k d from the
#                  outline or f10 f10 f10 f2 from either view. .kbackup/ beside
#                  the copy has the versions replaced.
#   NAME.png       the window after the last TOKEN, twice its size
#   screen.txt     the same screen as text; screen.ansi with its colors, as
#                  escape sequences
#   keys.log       a line for each key as otled took it (its OTLED_KEYLOG)
#   opened.txt     what otled gave to xdg-open (a stand-in; nothing is opened)
#   clipboard.txt  the X clipboard after the keys: what c-c copied out
#   exit.txt       otled's exit status, if it ended
# TOKENs are those of tools/skplus-keys.py: keys by the handbook's names, one
# key to a token (down kp+ c-k l a-[), text:hello, sleep:0.5, and shot:X for a
# picture X.png along the way. Use away:31 to give another test window
# focus for 31 seconds and then return.
#   -p PASTE.txt   the clipboard holds this file: the token cs-v pastes it as
#                  the terminal's paste. A stand-in wl-paste gives
#                  that file to c-v and a-y.
#   -s SCHEME      one of WezTerm's color schemes by name, e.g. 'Solarized Dark'
#   -g COLSxROWS   the window's size in cells (80x24 if not given)
#
# Run tools/skplus-setup.sh once first, and build otled (make build); $OTLED_BIN
# names another binary. The X display is $OTLED_DISPLAY (default :98). Nothing
# appears on the desktop, and the desktop's clipboard is not touched.
set -euo pipefail
PASTE=; SCHEME=; SIZE=
while getopts p:s:g: opt; do
  case $opt in
    p) PASTE=$OPTARG ;;
    s) SCHEME=$OPTARG ;;
    g) SIZE=$OPTARG ;;
    *) exit 2 ;;
  esac
done
shift $((OPTIND - 1))
[ $# -ge 2 ] || { sed -n '2,33p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
NAME=$1; FILE=$2; shift 2

REPO=$(cd "$(dirname "$0")/.." && pwd -P)
W=$REPO/target/skplus
BIN=${OTLED_BIN:-$REPO/target/release/otled}
CLASS=otl-otled
export DISPLAY=${OTLED_DISPLAY:-:98}
# Not the desktop's Wayland, and not the WezTerm that this may be run from.
unset WAYLAND_DISPLAY WEZTERM_PANE WEZTERM_UNIX_SOCKET WEZTERM_EXECUTABLE WEZTERM_CONFIG_FILE WEZTERM_CONFIG_DIR

die() { echo "otled-run: $*" >&2; exit 1; }
case $NAME in ''|.|..|*/*) die "give the run a name without a path" ;; esac
[[ $DISPLAY =~ ^:[0-9]+$ ]] || die "expected a local X display such as :98"
PY=$W/venv/bin/python
[ -x "$PY" ] || die "run tools/skplus-setup.sh first"
[ -x "$BIN" ] || die "no $BIN (make build)"
BIN=$(realpath -- "$BIN")
[ -f "$FILE" ] || die "no such file: $FILE"
[ -z "$PASTE" ] || [ -f "$PASTE" ] || die "no such file: $PASTE"
command -v wezterm >/dev/null || die "no wezterm"
XVFB=$(command -v Xvfb || echo "$W/xvfb/usr/bin/Xvfb")
[ -x "$XVFB" ] || die "no Xvfb; run tools/skplus-setup.sh"
[ ! -e "/tmp/.X${DISPLAY#:}-lock" ] || die "X display $DISPLAY is in use (set OTLED_DISPLAY)"

mkdir -p "$REPO/target/otled"
RUN=$(mktemp -d "$REPO/target/otled/$NAME.XXXXXX") || die "no folder for the run"
MAGIC=$(head -c 2 -- "$FILE" | od -An -tx1 | tr -d ' \n')
if [ "$MAGIC" = "1a93" ]; then
  CONVERT=${OTL_CONVERT:-$REPO/target/release/otl-convert}
  [ -x "$CONVERT" ] || die "legacy input needs otl-convert: no $CONVERT (make build)"
  cp -- "$FILE" "$RUN/source.OTL"
  "$CONVERT" "$RUN/source.OTL" || die "otl-convert failed on $FILE"
  cp -- "$RUN/source.otl" "$RUN/$NAME.otl"
  rm -f -- "$RUN/source.OTL" "$RUN/source.otl"
else
  cp -- "$FILE" "$RUN/$NAME.otl"
fi
cp -- "$RUN/$NAME.otl" "$RUN/input"
[ -z "$PASTE" ] || cp -- "$PASTE" "$RUN/paste.txt"

# Stand-ins for what otled starts, first in its PATH: the real xdg-open can open a
# window on the desktop even from a private X server, through the session's D-Bus,
# and the real wl-paste would read the desktop's clipboard.
mkdir "$RUN/bin"
cat > "$RUN/bin/xdg-open" <<'STAND'
#!/bin/sh
printf '%s\n' "$@" >> "$(dirname "$0")/../opened.txt"
STAND
cat > "$RUN/bin/wl-paste" <<'STAND'
#!/bin/sh
[ -f "$(dirname "$0")/../paste.txt" ] || { echo "Nothing is copied" >&2; exit 1; }
cat "$(dirname "$0")/../paste.txt"
STAND
chmod +x "$RUN/bin/xdg-open" "$RUN/bin/wl-paste"

XPID=; WPID=; OPID=
cleanup() {
  [ -z "$OPID" ] || kill "$OPID" 2>/dev/null || :
  [ -z "$WPID" ] || kill "$WPID" 2>/dev/null || :
  [ -z "$XPID" ] || kill "$XPID" 2>/dev/null || :
  wait 2>/dev/null
}
trap cleanup EXIT

"$XVFB" "$DISPLAY" -screen 0 1600x1200x24 -nolisten tcp >"$RUN/xvfb.log" 2>&1 &
XPID=$!
sleep 1
kill -0 "$XPID" 2>/dev/null || die "Xvfb did not start (see $RUN/xvfb.log)"

CONFIG=(--config-file "$REPO/tools/otled-wezterm.lua" --config enable_wayland=false)
[ -z "$SCHEME" ] || CONFIG+=(--config "color_scheme=\"$SCHEME\"")
if [ -n "$SIZE" ]; then
  [[ $SIZE =~ ^([0-9]+)x([0-9]+)$ ]] || die "not a size: $SIZE (as in 100x30)"
  CONFIG+=(--config "initial_cols=${BASH_REMATCH[1]}" --config "initial_rows=${BASH_REMATCH[2]}")
fi
# otled gets at most 4 GB, as cargo's runs do (.cargo/config.toml). The window
# stays 30 s after otled has ended, for the last picture.
# The child shell expands its own paths and captures otled's exit status.
# shellcheck disable=SC2016
PATH="$RUN/bin:$PATH" OTLED_KEYLOG="$RUN/keys.log" OTLED_RUN_BIN="$BIN" OTLED_RUN_FILE="$NAME.otl" \
  wezterm "${CONFIG[@]}" start --always-new-process --class "$CLASS" --cwd "$RUN" -- \
  bash -c 'XDG_CONFIG_HOME="$PWD/config" prlimit --as=4294967296 --core=0 "$OTLED_RUN_BIN" "$OTLED_RUN_FILE"; echo $? > exit.txt; sleep 30' \
  >"$RUN/wezterm.log" 2>&1 &
WPID=$!
sleep 4
kill -0 "$WPID" 2>/dev/null || die "WezTerm did not start (see $RUN/wezterm.log)"
"$PY" "$REPO/tools/otled-x.py" focus "$CLASS" || die "no window to send keys to"

if [ -n "$PASTE" ]; then
  "$PY" "$REPO/tools/otled-x.py" own "$RUN/paste.txt" 3600 &
  OPID=$!
  sleep 0.5
fi

SKPLUS_OUT="$RUN" "$PY" "$REPO/tools/skplus-keys.py" "$@" sleep:0.5 "shot:$NAME" || die "sending keys failed"

# The screen as text, from WezTerm itself, through the socket that this WezTerm
# listens on (named by its process); the pane of a window just started is 0.
SOCKS=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/wezterm
SOCK=$SOCKS/gui-sock-$WPID
[ -S "$SOCK" ] || SOCK=$SOCKS/gui-sock-$(pgrep -P "$WPID" -x wezterm-gui | head -1 || :)
WEZTERM_UNIX_SOCKET=$SOCK wezterm cli --no-auto-start get-text --pane-id 0 >"$RUN/screen.txt" 2>"$RUN/screen.err" \
  && WEZTERM_UNIX_SOCKET=$SOCK wezterm cli --no-auto-start get-text --pane-id 0 --escapes >"$RUN/screen.ansi" 2>>"$RUN/screen.err"
[ -s "$RUN/screen.txt" ] || echo "otled-run: no screen.txt (see $RUN/screen.err); the picture is there" >&2

# What otled copied out. The paste's holder goes first, so that the clipboard is
# empty unless otled copied.
if [ -n "$OPID" ]; then kill "$OPID" 2>/dev/null || :; OPID=; sleep 0.3; fi
"$PY" "$REPO/tools/otled-x.py" read >"$RUN/clipboard.txt" 2>/dev/null || : >"$RUN/clipboard.txt"
cleanup
trap - EXIT

[ ! -s "$RUN/opened.txt" ] || { echo "opened:"; sed 's/^/  /' "$RUN/opened.txt"; }
[ ! -s "$RUN/clipboard.txt" ] || echo "clipboard: $(wc -c <"$RUN/clipboard.txt") bytes -> $RUN/clipboard.txt"
if [ -e "$RUN/exit.txt" ]; then echo "otled ended: exit $(cat "$RUN/exit.txt")"; else echo "otled was still running"; fi
if cmp -s "$RUN/input" "$RUN/$NAME.otl"; then echo "file: as given"; else echo "file: differs from the one given -> $RUN/$NAME.otl"; fi
echo "run: $RUN"
if [ -e "$RUN/exit.txt" ]; then exit "$(cat "$RUN/exit.txt")"; fi
