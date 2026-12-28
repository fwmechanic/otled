#!/usr/bin/env bash
# watch-otl.sh -- watch one .OTL file OR all .OTL files in a directory.
# - Archives each validated change:
#     <stem>.<YYYYMMDD_HHMMSS_mmm>.OTL          (binary)
#     <stem>.<YYYYMMDD_HHMMSS_mmm>.canon.txt     (raw otl --canon)
# - Shows zero-context unified diffs of canonical output (note bodies omitted).
# - No byte-level diffs.
#
# Env:
#   OTL_ARCHDIR        Override archive dir (default: <dir>/.otl-archive)
#   ALWAYS_ARCHIVE=1   Archive on every write, even if the file is unchanged

set -o pipefail

die() { printf %s "${@+$@$'\n'}" 1>&2 ; exit 1 ; }
see() ( { set -x; } 2>/dev/null ; "$@" )
have() { command -v "$1" &>/dev/null; }

usage() {
  cat 1>&2 <<USAGE
Usage:
  $(basename "$0") <path-to-.OTL | directory> [otl-args...]

Examples:
  $(basename "$0") ~/SKPLUS/OUTLINE.OTL --validate
  $(basename "$0") ~/SKPLUS --validate

Notes:
  - Requires: inotifywait (inotify-tools), diff, flock.
  - Finds 'otl' in PATH; else uses ./target/release/otl.
  - Archives to: <dir>/.otl-archive/<stem>.<YYYYMMDD_HHMMSS_mmm>.{OTL,canon.txt}
USAGE
  exit 2
}

# -------- args --------
[ $# -ge 1 ] || usage
TARGET=$1; shift || true
EXTRA_ARGS=("$@")
[[ ${EXTRA_ARGS[0]:-} == "--" ]] && EXTRA_ARGS=("${EXTRA_ARGS[@]:1}")

# -------- deps --------
have inotifywait || die "Missing 'inotifywait' (sudo apt install inotify-tools)"
have diff        || die "Missing 'diff'"
have flock      || die "Missing 'flock' (util-linux)"

# -------- otl binary --------
supports_note_omission() {
  # An empty outline. An older otl treats --canon-no-notes as a file name.
  printf '\x1a\x93\x1a\x1a' | "$1" --canon-no-notes - >/dev/null 2>&1
}
if have otl && supports_note_omission otl; then OTL=otl
elif [ -x ./target/release/otl ] && supports_note_omission ./target/release/otl; then OTL=./target/release/otl
else die "The watcher needs an otl with --canon-no-notes. Run make build."; fi

# The archive always holds the full canonical text. Reject options that
# would mix in another output format or leave out the note bodies.
for arg in "${EXTRA_ARGS[@]}"; do
  case "$arg" in
    --canon-no-notes|--json|--text|--dump|--offsets|--history|--diff)
      die "Cannot use $arg with the canonical archive" ;;
  esac
done
EXTRA_ARGS=(--canon "${EXTRA_ARGS[@]}")
printf '\x1a\x93\x1a\x1a' | "$OTL" "${EXTRA_ARGS[@]}" - >/dev/null || usage

abspath() { cd "$(dirname "$1")" && pwd -P; }
is_otl() {
  case "$1" in
    *.[oO][tT][lL]) return 0 ;;
    *) return 1 ;;
  esac
}

# Per-dir state: baseline store
STATE_DIR() { local d; d="$(abspath "$1")"; printf %s "$d/.otl-watch"; }
ARCH_DIR()  {
  local d; d="$(abspath "$1")"
  printf %s "${OTL_ARCHDIR:-$d/.otl-archive}"
}

# Build/refresh baseline for a file (if missing)
ensure_baseline() (
  local file="$1"
  [ -f "$file" ] || return 0
  local sdir; sdir="$(STATE_DIR "$file")"
  mkdir -p -- "$sdir" && exec 9<"$sdir" && flock 9 || return 1
  local base="$sdir/$(basename "$file").bin"
  [ -f "$base" ] && return 0
  local tmp
  tmp=$(mktemp "$sdir/.baseline.XXXXXX") || return 1
  if cp -- "$file" "$tmp" && "$OTL" --canon "$tmp" >/dev/null 2>&1; then
    mv -- "$tmp" "$base"
  else
    rm -f -- "$tmp"
  fi
)

# Serialize archive names across watchers that share OTL_ARCHDIR.
archive_pair() (
  local arch=$1 file=$2 bin=$3 canon=$4
  mkdir -p -- "$arch" || return 1
  if [[ ! $arch -ef $5 ]]; then
    exec 8<"$arch" && flock 8 || return 1
  fi
  local name stem ext ts serial=1 suffix="" bin_out canon_out
  name=$(basename "$file"); stem=${name%.*}; ext=${name##*.}
  is_otl "$file" || { stem=$name; ext=OTL; }
  ts=$(date +%Y%m%d_%H%M%S_%3N)
  while :; do
    bin_out="$arch/${stem}.${ts}${suffix}.${ext}"
    canon_out="$arch/${stem}.${ts}${suffix}.canon.txt"
    [[ ! -e $bin_out && ! -L $bin_out && ! -e $canon_out && ! -L $canon_out ]] && break
    suffix="-$((++serial))"
  done
  if ! cp -- "$bin" "$bin_out" || ! cp -- "$canon" "$canon_out"; then
    rm -f -- "$bin_out" "$canon_out"
    return 1
  fi
  printf 'Archived: %q\n' "$bin_out" "$canon_out"
)

# Read a single completed snapshot for display, archiving and the next baseline.
handle_file_event() (
  local file=$1 sdir base work arch
  [ -f "$file" ] || return 0
  sdir=$(STATE_DIR "$file")
  mkdir -p -- "$sdir" && exec 9<"$sdir" && flock 9 || return 1
  base="$sdir/$(basename "$file").bin"
  umask 077
  work=$(mktemp -d "$sdir/.event.XXXXXX") || return 1
  trap 'rm -f -- "$work/bin" "$work/raw" "$work/previous" "$work/current" "$work/warn"; rmdir -- "$work"' EXIT
  local tries=12
  until cp -- "$file" "$work/bin" &&
        "$OTL" "${EXTRA_ARGS[@]}" "$work/bin" >"$work/raw" 2>"$work/warn"; do
    if (( --tries == 0 )); then
      printf 'Could not read a complete outline from %q\n' "$file" >&2
      return 1
    fi
    sleep 0.07
  done

  if [[ ${ALWAYS_ARCHIVE:-} == 1 ]] || ! cmp -s -- "$base" "$work/bin"; then
    arch=$(ARCH_DIR "$file")
    archive_pair "$arch" "$file" "$work/bin" "$work/raw" "$sdir" || return 1
  fi

  local label
  printf -v label '%q' "$(basename "$file")"
  printf '\n=== %s -- %q ===\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$file"
  : >"$work/previous"
  if [[ -f $base ]] && ! "$OTL" "${EXTRA_ARGS[@]}" --canon-no-notes "$base" >"$work/previous" 2>/dev/null; then
    echo 'Previous snapshot could not be read for the diff.' >&2
  elif ! "$OTL" "${EXTRA_ARGS[@]}" --canon-no-notes "$work/bin" >"$work/current" 2>/dev/null; then
    echo 'Current snapshot could not be rendered for the diff.' >&2
  elif cmp -s -- "$work/previous" "$work/current"; then
    echo 'Canonical diff: (none)'
  else
    echo 'Canonical diff (no context; note bodies omitted):'
    diff -U0 --label "prev($label)" --label "curr($label)" "$work/previous" "$work/current" | sed 's/^/  /'
  fi
  if [[ -s $work/warn ]]; then
    echo 'Validator:'
    sed 's/^/  /' "$work/warn"
  fi
  mv -f -- "$work/bin" "$base"
)

# -------- main --------
if [ -d "$TARGET" ]; then
  DIR="$(cd "$TARGET" && pwd -P)"
  if [[ -n ${OTL_ARCHDIR:-} && $OTL_ARCHDIR -ef $DIR ]]; then
    die "Choose an archive folder outside the files watched in this directory."
  fi
  # Baselines for existing *.OTL files
  shopt -s nullglob dotglob
  for f in "$DIR"/*.[oO][tT][lL]; do ensure_baseline "$f"; done
  shopt -u nullglob dotglob

  printf 'Watching directory: %q\n' "$DIR"
  printf 'Using otl:'; printf ' %q' "$OTL" "${EXTRA_ARGS[@]}"; printf '\n'
  printf 'Archive base: %q\n' "${OTL_ARCHDIR:-$DIR/.otl-archive}"
  echo

  inotifywait -m -q -e close_write -e moved_to --format '%e %w%f' -- "$DIR" \
  | while read -r ev path; do
      is_otl "$path" || continue
      handle_file_event "$path"
    done

elif [ -f "$TARGET" ]; then
  FILE="$(realpath -e -- "$TARGET")" || die "Cannot resolve $TARGET"
  ensure_baseline "$FILE"
  printf 'Watching file: %q\n' "$FILE"
  printf 'Using otl:'; printf ' %q' "$OTL" "${EXTRA_ARGS[@]}"; printf '\n'
  printf 'Archive base: %q\n' "$(ARCH_DIR "$FILE")"
  echo

  # Watch the file's directory, not the file: a save that writes a new file and
  # moves it over the old one (as otled's does) leaves a watch on the old file
  # watching nothing.
  inotifywait -m -q -e close_write -e moved_to --format '%w%f' -- "$(dirname "$FILE")" \
  | while read -r path; do
      [ "$path" = "$FILE" ] || continue
      handle_file_event "$path"
    done
else
  die "Target is neither a file nor a directory: $TARGET"
fi
