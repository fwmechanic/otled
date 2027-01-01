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
supports_watcher() {
  # Empty version 1 outline. Legacy-only releases also knew --canon-no-notes.
  printf '\x1a\x95\x01\x01\x00\x00\x00\x00\x00\xff\xff\xff\xff' |
    "$1" --canon-no-notes - >/dev/null 2>&1
}
if have otl && supports_watcher otl; then OTL=otl
elif [ -x ./target/release/otl ] && supports_watcher ./target/release/otl; then OTL=./target/release/otl
else die "The watcher needs an otl with new-format support and --canon-no-notes. Run make build."; fi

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

is_otl() {
  case "$1" in
    *.[oO][tT][lL]) return 0 ;;
    *) return 1 ;;
  esac
}

# Watching the archive itself would create an endless chain of archives.
# Check the effective folder again at publication in case a link changed.
check_archive() {
  if [[ -z $FILE && $1 -ef $DIR ]]; then
    die "Choose an archive folder outside the files watched in this directory."
  fi
}

# NAME_MAX counts bytes. A valid source name may have no room for
# the suffix of the baseline or the longer half of the archive pair.
fits_name() {
  local LC_ALL=C limit
  limit=$(getconf NAME_MAX "$1") || return 1
  [[ $limit == undefined ]] || (( ${#2} <= limit ))
}

# Only the fixed names we created inside one private work directory.
clear_work() {
  (cd -- "$1" && rm -f -- bin raw previous current warn) && rmdir -- "$1"
}

# Some mktemp implementations reject paths with non-UTF-8 bytes. Create
# a private scratch folder with mkdir and a random name instead.
new_scratch() {
  local var=$1 parent=$2 prefix=$3 dir
  umask 077
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    dir="$parent/$prefix.$$.$RANDOM$RANDOM"
    if mkdir -- "$dir" 2>/dev/null; then
      printf -v "$var" '%s' "$dir"
      return 0
    fi
  done
  return 1
}

# Lock the baseline and work on a single copy of this event.
baseline_folder() {
  if [[ -L $1 ]] || ! mkdir -p -- "$1" || [[ $1 -ef $DIR ]]; then
    die "Cannot use $1 as a baseline folder."
  fi
}

start_event() {
  baseline_folder "$STATE"
  exec 9<"$STATE" && flock 9 || return 1
  local name=${1##*/}
  base="$STATE/$name.bin"
  if ! fits_name "$STATE" "$name.bin"; then
    baseline_folder "$STATE/long"
    base="$STATE/long/$name"
  fi
  if [[ -L $base || -e $base && ! -f $base || $base -ef $1 ]]; then
    die "Cannot use $base as a baseline for $1."
  fi
  new_scratch work "$STATE" .event || return 1
  trap 'clear_work "$work"' EXIT
}

# The CLI accepts UTF-8 arguments. Keep raw Unix filenames in the
# shell by reading every snapshot on standard input.
snapshot() {
  local file=$1
  shift
  "$OTL" "$@" - <"$file"
}

# Build/refresh baseline for a file (if missing)
ensure_baseline() (
  local file=$1 base work
  [ -f "$file" ] || return 0
  umask 077
  start_event "$file" || return 1
  [ -f "$base" ] && return 0
  cp -- "$file" "$work/bin" || return 1
  if snapshot "$work/bin" --canon >/dev/null 2>&1; then
    mv -T -- "$work/bin" "$base"
  fi
)

# Serialize archive names across watchers that share OTL_ARCHDIR.
archive_pair() (
  local file=$1 bin=$2 canon=$3
  mkdir -p -- "$ARCH" || return 1
  check_archive "$ARCH"
  if [[ ! $ARCH -ef $STATE ]]; then
    exec 8<"$ARCH" && flock 8 || return 1
  fi
  local name stem ext ts serial=1 suffix="" bin_out canon_out
  name=${file##*/}; stem=${name%.*}; ext=${name##*.}
  is_otl "$file" || { stem=$name; ext=OTL; }
  ts=$(date +%Y%m%d_%H%M%S_%3N) || return 1
  local dir=$ARCH prefix=$stem.
  while :; do
    if [[ $dir == "$ARCH" ]] && ! fits_name "$ARCH" "$prefix$ts$suffix.canon.txt"; then
      dir="$ARCH/long/$name"
      mkdir -p -- "$dir" || return 1
      check_archive "$dir"
      prefix=
    fi
    bin_out="$dir/$prefix$ts$suffix.$ext"
    canon_out="$dir/$prefix$ts$suffix.canon.txt"
    [[ ! -e $bin_out && ! -L $bin_out && ! -e $canon_out && ! -L $canon_out ]] && break
    suffix="-$((++serial))"
  done
  # Stage both copies before publishing either. Cleanup is confined to
  # this scratch directory even if a destination appeared during copying.
  local stage
  new_scratch stage "$dir" .pair || return 1
  trap 'clear_work "$stage"' EXIT
  cp -- "$bin" "$stage/bin" && cp -- "$canon" "$stage/raw" || return 1
  # A no-clobber move can report success on a skipped file. Check that
  # it moved, including on filesystems that do not support hard links.
  if ! mv -nT -- "$stage/raw" "$canon_out" || [[ -e $stage/raw ]] ||
     ! mv -nT -- "$stage/bin" "$bin_out" || [[ -e $stage/bin ]]; then
    printf 'Could not publish the archive pair for %q\n' "$file" >&2
    return 1
  fi
  printf 'Archived: %q\n' "$bin_out" "$canon_out"
)

# Read a single completed snapshot for display, archiving and the next baseline.
handle_file_event() (
  local file=$1 base work
  [ -f "$file" ] || return 0
  umask 077
  start_event "$file" || return 1
  local tries=12
  until cp -- "$file" "$work/bin" &&
        snapshot "$work/bin" "${EXTRA_ARGS[@]}" >"$work/raw" 2>"$work/warn"; do
    if (( --tries == 0 )); then
      printf 'Could not read a complete outline from %q\n' "$file" >&2
      return 1
    fi
    sleep 0.07
  done

  if [[ ${ALWAYS_ARCHIVE:-} == 1 ]] || ! cmp -s -- "$base" "$work/bin"; then
    archive_pair "$file" "$work/bin" "$work/raw" || return 1
  fi

  local label
  printf -v label '%q' "${file##*/}"
  printf '\n=== %s -- %q ===\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$file"
  : >"$work/previous"
  if [[ -f $base ]] && ! snapshot "$base" "${EXTRA_ARGS[@]}" --canon-no-notes >"$work/previous" 2>/dev/null; then
    echo 'Previous snapshot could not be read for the diff.' >&2
  elif ! snapshot "$work/bin" "${EXTRA_ARGS[@]}" --canon-no-notes >"$work/current" 2>/dev/null; then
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
  mv -fT -- "$work/bin" "$base"
)

# -------- main --------
# A save replaces the inode. Watch the resolved directory in both modes
# and select one name or all outline names. NUL separates filenames, since
# blanks, backslashes and even newlines can be part of a name.
IFS= read -r -d '' resolved < <(realpath -ze -- "$TARGET") || die "Cannot resolve $TARGET"
FILE=
if [[ -d $resolved ]]; then
  DIR=$resolved
elif [[ -f $resolved ]]; then
  FILE=$resolved
  DIR=${FILE%/*}
  DIR=${DIR:-/}
else
  die "Target is neither a file nor a directory: $TARGET"
fi
STATE=${DIR%/}/.otl-watch
ARCH=${OTL_ARCHDIR:-${DIR%/}/.otl-archive}
check_archive "$ARCH"
if [[ -n $FILE ]]; then
  ensure_baseline "$FILE" || die "Cannot prepare the baseline for $FILE"
  printf 'Watching file: %q\n' "$FILE"
else
  shopt -s nullglob dotglob
  for f in "${DIR%/}"/*.[oO][tT][lL]; do
    ensure_baseline "$f" || die "Cannot prepare the baseline for $f"
  done
  shopt -u nullglob dotglob
  printf 'Watching directory: %q\n' "$DIR"
fi
printf 'Using otl:'; printf ' %q' "$OTL" "${EXTRA_ARGS[@]}"; printf '\n'
printf 'Archive base: %q\n\n' "$ARCH"

inotifywait -m -q -e close_write -e moved_to --format '%f%0' --no-newline -- "$DIR" \
| while IFS= read -r -d '' name; do
    path="${DIR%/}/$name"
    if [[ -n $FILE ]]; then
      [[ $path == "$FILE" ]] || continue
    else
      is_otl "$name" || continue
    fi
    handle_file_event "$path"
  done
