#!/bin/bash
# Sourced by run, record and try. A parent keeps its lock while reading
# the output. Its runner inherits the same descriptor and input snapshot.
skplus_output() {
  local name=$1 input=$2
  case $name in ''|.|..|*/*|*:*) echo "skplus: give the run a name without a path or colon" >&2; return 2 ;; esac
  SKPLUS_OUT=$REPO/target/skplus/out
  export SKPLUS_OUT
  mkdir -p "$SKPLUS_OUT"
  local lock=$SKPLUS_OUT/$name.lock
  if [[ /dev/fd/8 -ef $lock && -n ${SKPLUS_STAGE:-} ]]; then
    flock -n 8
    return
  fi
  exec 8>>"$lock"
  flock -n 8 || { echo "skplus: another run is using $name" >&2; return 1; }
  SKPLUS_STAGE=$(mktemp -d "$SKPLUS_OUT/run.XXXXXX")
  export SKPLUS_STAGE
  if [[ $input != new ]]; then
    [[ -f $input ]] || { echo "skplus: no such file: $input" >&2; return 1; }
    [[ ! $input -ef $SKPLUS_OUT/$name.OTL ]] || { echo "skplus: give the run a different name from its input" >&2; return 1; }
    cp -- "$input" "$SKPLUS_STAGE/in.OTL"
  fi
}
