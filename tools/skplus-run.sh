#!/bin/bash
# Run the real SideKick Plus outliner on an .OTL file, off screen, and keep what
# it saves and shows.
#
#   tools/skplus-run.sh NAME INPUT.OTL [KEY...]
#   tools/skplus-run.sh NAME new [KEY...]         with no outline file to open
#
# Copies SKPOTL.EXE and INPUT.OTL (as OUTLINE.OTL) to a scratch C: drive, starts
# DOSBox on a private X server, opens the outline, sends the KEYs, and leaves in
# target/skplus/out/:
#   NAME.OTL     the outline file as SKPlus left it (none if it wrote none)
#   NAME_0.png   the screen once the outline is open
#   NAME_1.png   the screen after the last KEY
# SKPlus writes the file on f2 (even when nothing changed) and on esc, so to see
# what it saves, end the KEYs with:  f2 sleep:1
# KEYs are named as the handbook names them (see tools/skplus-keys.py), one key to a
# token, e.g.  down kp+ c-k l text:hello
#
# Run tools/skplus-setup.sh once first. SKPOTL.EXE comes from $SKPLUS_DIR
# (default ~/SKPLUS), which is only read. The X display is $SKPLUS_DISPLAY
# (default :97); runs on different displays can go on at the same time, each
# with a C: drive of its own. Nothing appears on the desktop.
set -euo pipefail
[ $# -ge 2 ] || { sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
NAME=$1; IN=$2; shift 2

REPO=$(cd "$(dirname "$0")/.." && pwd -P)
# shellcheck source=tools/skplus-output.sh
source "$REPO/tools/skplus-output.sh"
skplus_output "$NAME" "$IN"
W=$REPO/target/skplus
SRC=${SKPLUS_DIR:-$HOME/SKPLUS}
export DISPLAY=${SKPLUS_DISPLAY:-:97}
unset WAYLAND_DISPLAY

die() { echo "skplus-run: $*" >&2; exit 1; }
[[ $DISPLAY =~ ^:[0-9]+$ ]] || die "expected a local X display such as :97"
[ -x "$W/venv/bin/python" ] || die "run tools/skplus-setup.sh first"
[ -f "$SRC/SKPOTL.EXE" ] || die "no SKPOTL.EXE in $SRC (set SKPLUS_DIR)"
XVFB=$(command -v Xvfb || echo "$W/xvfb/usr/bin/Xvfb")
[ -x "$XVFB" ] || die "no Xvfb; run tools/skplus-setup.sh"
[ ! -e "/tmp/.X${DISPLAY#:}-lock" ] || die "X display $DISPLAY is in use (set SKPLUS_DISPLAY)"

# Every run gets a fresh drive. Keep the per-display lock and the
# evidence from earlier runs, even if an earlier drive is this run's input.
exec 9>>"$W/display-${DISPLAY#:}.lock"
flock -n 9 || die "another SKPlus run is using $DISPLAY"
C=$SKPLUS_STAGE/drive
mkdir "$C"
OUT=$SKPLUS_OUT/$NAME.OTL
cp -- "$SRC/SKPOTL.EXE" "$C/"
if [ "$IN" != new ]; then
  IN=$SKPLUS_STAGE/in.OTL
  cp -- "$IN" "$C/OUTLINE.OTL"
  chmod u+w "$C/OUTLINE.OTL"
fi

# DOSBox's keys, without the ones it keeps for itself: alt-enter is its switch to
# the full screen, and SKPlus's Insert Headline Deeper Level. A mapper file
# replaces every default, so it names each key: DOSBox's name, SDL's key number.
{
  n=282; for k in f1 f2 f3 f4 f5 f6 f7 f8 f9 f10 f11 f12; do echo "key_$k \"key $n\""; n=$((n+1)); done
  for k in 0 1 2 3 4 5 6 7 8 9; do echo "key_$k \"key $((48+k))\""; done
  n=97; for k in a b c d e f g h i j k l m n o p q r s t u v w x y z; do echo "key_$k \"key $n\""; n=$((n+1)); done
  n=256; for k in 0 1 2 3 4 5 6 7 8 9 period divide multiply minus plus enter; do echo "key_kp_$k \"key $n\""; n=$((n+1)); done
  while read -r k n; do echo "key_$k \"key $n\""; done <<KEYS
bspace 8
tab 9
enter 13
pause 19
esc 27
space 32
quote 39
comma 44
minus 45
period 46
slash 47
semicolon 59
lessthan 60
equals 61
lbracket 91
backslash 92
rbracket 93
grave 96
delete 127
up 273
down 274
right 275
left 276
insert 277
home 278
end 279
pageup 280
pagedown 281
numlock 300
capslock 301
scrolllock 302
rshift 303
lshift 304
rctrl 305
lctrl 306
ralt 307
lalt 308
printscreen 316
KEYS
  echo 'mod_1 "key 306" "key 305"'
  echo 'mod_2 "key 308" "key 307"'
} > "$C.map"

cat > "$C.conf" <<CONF
[sdl]
fullscreen=false
output=surface
usescancodes=false
mapperfile=$C.map
[dosbox]
machine=svga_s3
memsize=16
[render]
aspect=false
scaler=none
[cpu]
core=auto
cycles=20000
[mixer]
nosound=true
[midi]
mpu401=none
mididevice=none
[sblaster]
sbtype=none
[gus]
gus=false
[speaker]
pcspeaker=false
tandy=off
disney=false
[dos]
xms=true
ems=true
umb=true
fcbs=16,8
[autoexec]
mount c "$C"
c:
SKPOTL.EXE /G
exit
CONF

XPID=; DPID=
cleanup() {
  [ -z "$DPID" ] || kill "$DPID" 2>/dev/null || :
  [ -z "$XPID" ] || kill "$XPID" 2>/dev/null || :
  wait 2>/dev/null
}
trap cleanup EXIT

"$XVFB" "$DISPLAY" -screen 0 800x600x24 -nolisten tcp >"$C.xvfb.log" 2>&1 &
XPID=$!
sleep 1
kill -0 "$XPID" 2>/dev/null || die "Xvfb did not start (see $C.xvfb.log)"
SDL_VIDEODRIVER=x11 SDL_AUDIODRIVER=dummy dosbox -conf "$C.conf" -noconsole >"$C.dosbox.log" 2>&1 &
DPID=$!
sleep 4
kill -0 "$DPID" 2>/dev/null || die "DOSBox did not start (see $C.dosbox.log)"

# The first enter picks Outlook from the opening menu, the second opens outline 1.
"$W/venv/bin/python" "$REPO/tools/skplus-keys.py" \
  enter sleep:1.5 enter sleep:1.5 "shot:${NAME}_0" "$@" sleep:0.6 "shot:${NAME}_1" || die "sending keys failed"
sleep 0.5
cleanup
trap - EXIT

if [ ! -e "$C/OUTLINE.OTL" ]; then
  if [[ -f $OUT || -L $OUT ]]; then mv -T -- "$OUT" "$C/previous.OTL"; fi
  echo "$NAME: SKPlus wrote no file"
else
  # A failed copy must not publish a partial file or remove an older result.
  [[ -s $C/OUTLINE.OTL ]] || die "SKPlus left an empty file for $NAME"
  cp -- "$C/OUTLINE.OTL" "$C/result.OTL"
  mv -T -- "$C/result.OTL" "$OUT"
  if [ "$IN" = new ]; then
    echo "$NAME: new file ($(stat -c %s "$OUT") bytes) -> $OUT"
  elif cmp -s -- "$IN" "$OUT"; then
    echo "$NAME: file identical to the input ($(stat -c %s -- "$IN") bytes)"
  else
    echo "$NAME: file differs from the input -> $OUT"
  fi
fi
echo "screens: $SKPLUS_OUT/${NAME}_0.png  $SKPLUS_OUT/${NAME}_1.png"
