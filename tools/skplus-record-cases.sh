#!/bin/bash
# Record the cases that tools/skplus-cases.py lists and testdata/cases/ does not
# have yet, three at a time.
#
#   tools/skplus-record-cases.sh [-a] [PATTERN]
#
# PATTERN is an extended regular expression that a case's name must match (every
# case if none is given). A recorded case has its keys, its outline files
# and a screen with a known cursor. With -a those are recorded again too: git status
# then shows whether SKPlus still does what the recording has.
# Each of the three streams has an X display of its own, from $SKPLUS_DISPLAYS
# (default ":95 :96 :97"). A case takes about 18 s, so 100 take ten minutes.
# What each recording printed is in target/skplus/log/CASE.log; a case that
# failed is named, and so are those that are still not recorded at the end
# (a cursor that was not found is the usual reason: run it again).
#
# The usual round for a new command: add its cases to tools/skplus-cases.py, run
# this with a pattern for them, read testdata/cases/CASE/screen.txt of each, then
# write the command and let the replay (recorded_cases_replay) compare.
#
# Needs what tools/skplus-run.sh needs (tools/skplus-setup.sh once).
set -euo pipefail
AGAIN=
if [ "${1:-}" = -a ]; then AGAIN=1; shift; fi
case "${1:-}" in -*) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;; esac
PATTERN=${1:-.}

cd "$(dirname "$0")/.." || exit 1
LOG=target/skplus/log
mkdir -p "$LOG"
read -r -a DISPLAYS <<<"${SKPLUS_DISPLAYS:-:95 :96 :97}"

[[ -n ${DISPLAYS[0]:-} ]] || { echo "no X displays given" >&2; exit 2; }
if [[ '' =~ $PATTERN ]]; then :; elif (( $? == 2 )); then
  echo "invalid case pattern: $PATTERN" >&2; exit 2
fi

# skplus-cases prints shell commands, with an optional -n before the case name.
read_case() {
  local fields=${1#tools/skplus-record.sh }
  fields=${fields#-n }
  read -r name input _ <<<"$fields"
}
recorded() {
  local dir=testdata/cases/$name
  [[ -f $dir/keys.txt && -s $dir/out.OTL ]] &&
    { [[ $input == new && ! -e $dir/in.OTL ]] || [[ $input != new && -s $dir/in.OTL ]]; } &&
    grep -qs '^cursor: row ' "$dir/screen.txt"
}

plan=$(mktemp "$LOG/plan.XXXXXX")
tools/skplus-cases.py >"$plan"
todo=()
while IFS= read -r line; do
  [[ $line == 'tools/skplus-record.sh '* ]] || continue
  read_case "$line"
  [[ $name =~ $PATTERN ]] || continue
  if [[ -n $AGAIN ]] || ! recorded; then todo+=("$line"); fi
done <"$plan"
echo "to record: ${#todo[@]}"

record_stream() {
  local index=$1 display=${DISPLAYS[$1]} failed=0
  for (( ; index < ${#todo[@]}; index += ${#DISPLAYS[@]} )); do
    read_case "${todo[index]}"
    if ! SKPLUS_DISPLAY="$display" sh -c "${todo[index]}" >"$LOG/$name.log" 2>&1; then
      echo "FAILED $name (see $LOG/$name.log)" >&2
      failed=1
    fi
  done
  return "$failed"
}
pids=()
for i in "${!DISPLAYS[@]}"; do
  record_stream "$i" &
  pids+=("$!")
done
status=0
for pid in "${pids[@]}"; do wait "$pid" || status=1; done
left=()
for line in "${todo[@]}"; do
  read_case "$line"
  recorded || left+=("$name")
done
echo "not recorded: ${left[*]:-none}"
[[ ${#left[@]} == 0 ]] || status=1
exit "$status"
