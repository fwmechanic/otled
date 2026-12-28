#!/bin/bash
# Prepare target/skplus/ for tools/skdis.py, tools/skplus-run.sh and the two
# runners of otled (tools/otled-run.sh, tools/otled-pty.py). Nothing is
# installed outside the repo, and running it again does no harm. Run it again
# after `make clean`, which removes target/ and so all of this.
#   target/skplus/venv/   Python with capstone (disassembler), python-xlib (sends keys) and
#                         pyte (reads otled's screen for tools/otled-pty.py)
#   target/skplus/xvfb/   the Xvfb X server, unpacked from its .deb (skipped if Xvfb is installed)
set -euo pipefail
cd "$(dirname "$0")/.."
W=target/skplus
mkdir -p "$W"

[ -x "$W/venv/bin/python" ] || python3 -m venv "$W/venv"
"$W/venv/bin/pip" install -q capstone python-xlib pyte

if ! command -v Xvfb >/dev/null && [ ! -x "$W/xvfb/usr/bin/Xvfb" ]; then
  tmp=$(mktemp -d "$W/package.XXXXXX")
  (cd "$tmp" && apt-get download xvfb >/dev/null)
  dpkg -x "$tmp"/xvfb_*.deb "$W/xvfb"
fi

for t in dosbox import convert; do
  command -v "$t" >/dev/null || echo "missing: $t (tools/skplus-run.sh needs it)"
done
command -v wezterm >/dev/null || echo "missing: wezterm (tools/otled-run.sh needs it)"
echo "ready: $W"
