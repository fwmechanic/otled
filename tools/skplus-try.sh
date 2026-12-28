#!/bin/bash
# Try keys in the real SKPlus and read what it did, without recording a case: to
# find out what a command does before deciding which cases are worth keeping.
#
#   tools/skplus-try.sh NAME INPUT.OTL [KEY...]
#   tools/skplus-try.sh NAME new [KEY...]         SKPlus starts with no file
#
# Runs the KEYs as tools/skplus-record.sh does (the screen is read after the last
# KEY, then f2 twice saves), and prints SKPlus's screen as text, with the
# cursor's place and the rows that have a colored background, and then what
# differs between INPUT.OTL and the file that SKPlus saved (otl --diff; for the
# raw fields, compare two otl --canon outputs). Nothing is written but under
# target/skplus/out/: NAME.OTL and the pictures NAME_a.png and NAME_b.png.
#
# Several can run at once, each with an X display of its own in $SKPLUS_DISPLAY.
# Needs what tools/skplus-run.sh needs (tools/skplus-setup.sh once), and the otl
# program built (make build).
set -euo pipefail
[ $# -ge 2 ] || { sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
NAME=$1; IN=$2; shift 2

REPO=$(cd "$(dirname "$0")/.." && pwd -P)
# shellcheck source=tools/skplus-output.sh
source "$REPO/tools/skplus-output.sh"
skplus_output "$NAME" "$IN"

"$REPO/tools/skplus-run.sh" "$NAME" "$IN" "$@" sleep:0.4 "blink:${NAME}:1280x720+0+16" f2 sleep:0.6 f2 sleep:1 || exit 1
echo "--- the screen after the last key"
# The window's empty rows are left out but for the first of each run of them.
"$REPO/tools/skplus-screen.py" read "$SKPLUS_OUT/${NAME}"_[ab].png | sed 's/ *$//' \
  | awk '/^║ *║$/ { if (blank++) next } !/^║ *║$/ { blank = 0 } { print }' | cat -s
[ -e "$SKPLUS_OUT/$NAME.OTL" ] || exit 0
OTL=$REPO/target/release/otl
[ -x "$OTL" ] || { echo "skplus-try: no $OTL (make build); the saved file is $SKPLUS_OUT/$NAME.OTL" >&2; exit 1; }
if [ "$IN" = new ]; then
  echo "--- the file SKPlus saved"
  "$OTL" --text "$SKPLUS_OUT/$NAME.OTL"
else
  echo "--- what differs in the file SKPlus saved"
  "$OTL" --diff "$SKPLUS_STAGE/in.OTL" "$SKPLUS_OUT/$NAME.OTL"
fi
