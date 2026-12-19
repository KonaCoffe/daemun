#!/usr/bin/env bash
# Runs scripts/loadtest.sh stage by stage and prints one table (docs/LOADTEST.md).
# A stage is EQUIP:USERS:PER_USER. Stops at the first stage with errors, lost lines,
# p99 over LIMIT_MS, or a resource limit hit.
#
#   scripts/loadtest-ladder.sh                     # the default ladder
#   STAGES="40:15:10 40:60:10" DURATION=30 scripts/loadtest-ladder.sh
set -uo pipefail
STAGES=${STAGES:-"40:15:10 40:15:40 80:15:20 160:15:40 40:30:10 40:60:10 40:120:10 40:240:10"}
export DURATION=${DURATION:-20}
LIMIT_MS=${LIMIT_MS:-1000}
HERE=$(cd "$(dirname "$0")" && pwd)
printf "%6s %6s %8s %8s %7s %8s %5s %6s %8s  %s\n" equip users per-user lines/s p99ms poll99ms gaps errors daemunMB result
for st in $STAGES; do
  IFS=: read -r e u k <<<"$st"
  work=$(mktemp -d)
  line=$(EQUIP=$e USERS=$u PER_USER=$k WORK=$work "$HERE/loadtest.sh" 2>&1 | grep '^SUMMARY' || echo "SUMMARY $e $u $k 0 0 0 0 0 0 failed")
  rm -rf "$work"
  read -r _ e u k ls p99 poll gaps errs rss res <<<"$line"
  [[ $res == ok ]] && { (( gaps > 0 || errs > 0 )) && res="errors"; (( p99 > LIMIT_MS )) && res="slow"; }
  printf "%6s %6s %8s %8s %7s %8s %5s %6s %8s  %s\n" "$e" "$u" "$k" "$ls" "$p99" "$poll" "$gaps" "$errs" "$rss" "$res"
  [[ $res == ok ]] || break
done
