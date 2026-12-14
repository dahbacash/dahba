#!/bin/zsh
# Runs a heavy build or test when it is its turn on this computer:
#
#   testing/turn.sh <command...>
#
# Several work copies build here at the same time, and what they start together all runs slowly
# together: three ten-minute builds side by side each end after half an hour, and the tests on a
# real node time out and start over. With turns the first ends after ten minutes and the last
# after thirty. At most DAHBA_TURNS commands (2) run at a time; one more says that it waits, and
# for which, and runs when one of them ends.
#   - A command started from inside a turn runs at once: a release is one turn for all its steps.
#   - A turn is a lock the system takes back when the command ends, however it ends. Nothing has
#     to be cleared by hand after a crash.
#   - Nobody waits longer than DAHBA_TURN_WAIT seconds (1200): after that the command runs anyway.
#   - DAHBA_TURNS=0 runs it at once.
set -u
(( $# )) || { print -u2 "testing/turn.sh <command...>"; exit 2 }
TURNS=${DAHBA_TURNS:-2}
[[ -n ${DAHBA_TURN:-} || $TURNS == 0 ]] && exec "$@"
DIR=${DAHBA_TURN_DIR:-$HOME/.cache/dahba-turn}
WAIT=${DAHBA_TURN_WAIT:-1200}
mkdir -p $DIR
# Gone once the command has its turn: what tells "it ran and ended with this code" from "the turn was taken"
MARK=$(mktemp $DIR/waiting.XXXXXX)
trap 'rm -f $MARK' EXIT INT TERM
began=$(date +%s) said=0
while :; do
  for turn in {1..$TURNS}; do
    # The command does not keep the lock's file open itself: a program it leaves running behind
    # (a test's node) would hold the turn for as long as it lives
    DAHBA_TURN=$turn lockf -k -s -t 0 $DIR/$turn sh -c '
      rm -f "$0"; print_who="$1"; shift
      echo "$PWD: $*" | cut -c1-200 > "$print_who"
      exec 3>&- 4>&- 5>&- 6>&- 7>&- 8>&- 9>&-
      exec "$@"' $MARK $DIR/$turn.who "$@"
    code=$?
    [[ -e $MARK ]] || exit $code
  done
  waited=$(( $(date +%s) - began ))
  if (( waited >= WAIT )); then
    print -u2 "waited $(( waited / 60 )) min for a turn: running without one"
    rm -f $MARK
    DAHBA_TURN=none exec "$@"
  fi
  if (( ! said )); then
    print -u2 "waiting for a turn, $TURNS run already:"
    for turn in {1..$TURNS}; do [[ -f $DIR/$turn.who ]] && print -u2 "  $(<$DIR/$turn.who)"; done
    said=1
  fi
  sleep 2
done
