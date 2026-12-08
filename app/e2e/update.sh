#!/bin/zsh
# Tries the app's own "Update now" from end to end on a Mac, without the real download site:
#
#   update.sh <old test app> <offer folder> <work folder> [refused|itself|shut]
#
# <old test app>: a bundle that carries an older version number, the test hook, and a test address
# for updates. From app/:
#   pnpm tauri build --features e2e --config '{"version":"0.1.0","plugins":{"updater":{
#     "endpoints":["http://127.0.0.1:8765/latest.json"],"dangerousInsecureTransportProtocol":true}}}'
# Keep it under a name that does not end in .app (the build's own bundle is to be deleted).
# <offer folder>: latest.json and the file it names, signed with the update key (the release's signing step
# makes both for a real release; the address in latest.json must be http://127.0.0.1:8765/<file>).
#
# The old app is copied into the work folder and opened on the local test network. The "update"
# phase of wallet.js presses "Update now" in it. Then this looks at what stands in the copy's
# place: it has to be the newer version, a normal build without the test hook, running again by
# itself with its window. With `refused` the offer is one the app must not take (a changed file,
# or a file offered under a version number it was not signed for): the app has to say so and stay
# as it was. With `itself` nothing is pressed: the old app has a wallet without a password, mines,
# and has to take the newer version by itself and mine on in it. `shut` is `itself` with a wallet
# that has a password: the newer app comes up with the wallet shut and has to mine for it all the same.
set -u
OLD=$1 OFFER=$2 WORK=$3 MODE=${4:-taken}
HERE=${0:a:h}
rm -rf "$WORK"; mkdir -p "$WORK/data"
ditto "$OLD" "$WORK/Dahba.app"
APP="$WORK/Dahba.app"
BIN="$APP/Contents/MacOS/dahba"
version() { /usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP/Contents/Info.plist"; }
WAS=$(version)
WANTED=$(sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' "$OFFER/latest.json" | head -1)
OUT="$WORK/report.txt" LOG="$WORK/app.log" SCRIPT="$WORK/e2e-update.js"
[[ $MODE == refused ]] && EXPECT='{"refused":true}' || EXPECT=null
SHUT=""
[[ $MODE == shut ]] && { MODE=itself; SHUT=1; EXPECT='{"password":"a long password"}'; }
[[ $MODE == itself ]] && PHASE=itself || PHASE=update
# A test build takes no update by itself unless it is told to
[[ $MODE == itself ]] && ITSELF=(--env DAHBA_E2E_UPDATES_ITSELF=1) || ITSELF=()
{ print -r -- "const PHASE = \"$PHASE\"; const EXPECT = $EXPECT;"; cat "$HERE/wallet.js"; } > "$SCRIPT"

python3 -m http.server 8765 --bind 127.0.0.1 --directory "$OFFER" > "$WORK/server.log" 2>&1 &
SERVER=$!
# The copy is deleted at the end, passed or not: no second Dahba app stays on this Mac
finish() { kill $SERVER 2>/dev/null; pkill -f "$BIN" 2>/dev/null; sleep 1; rm -rf "$APP"; }
trap finish EXIT
sleep 1

open -n -g $ITSELF --env DAHBA_APP_DIR="$WORK/data" --env DAHBA_NETWORK=test --env DAHBA_E2E_SCRIPT="$SCRIPT" --env DAHBA_E2E_OUT="$OUT" --stdout "$LOG" --stderr "$LOG" "$APP"
FIRST=""
for i in {1..40}; do FIRST=$(pgrep -f "$BIN" | head -1); [[ -n $FIRST ]] && break; sleep 0.25; done
[[ -z $FIRST ]] && { print "FAIL the old app did not start"; exit 1; }
# Out of the way, with a corner left on screen so that the window keeps drawing: a window in the
# middle of the screen gets pressed by whoever sits at this Mac, and the test is of an app nobody
# presses. Tried for some seconds, until the system knows the window.
aside() {
  for try in {1..40}; do
    osascript -l JavaScript -e "const w = Application('System Events').processes.whose({unixId: $1})[0].windows[0]; w.position = [5000, 5000]; w.position().join(',')" 2>/dev/null | grep -q . && return
    sleep 0.25
  done
}
aside $FIRST &
print "old app: version $WAS, process $FIRST"

for i in {1..240}; do grep -qE '^(PRESSING|WAITING|DONE)' "$OUT" 2>/dev/null && break; sleep 1; done
cat "$OUT" 2>/dev/null
print "the test address was asked for: $(grep -oE '"GET [^"]*"' "$WORK/server.log" | sort | uniq -c | tr '\n' ' ')"

if [[ $MODE == refused ]]; then
  grep -q '^DONE all passed' "$OUT" || { print "FAIL the app did not refuse the offer the way it should"; exit 1; }
  sleep 2
  [[ $(version) == $WAS ]] || { print "FAIL the app was replaced: it is version $(version) now"; exit 1; }
  kill -0 $FIRST 2>/dev/null || { print "FAIL the app is not running any more"; exit 1; }
  print "PASS refused: still version $WAS, still running"
  exit 0
fi

if [[ $MODE == itself ]]; then
  grep -q '^WAITING' "$OUT" || { print "FAIL the old app did not get to mining"; exit 1; }
else
  grep -q '^PRESSING' "$OUT" || { print "FAIL Update now was not pressed"; exit 1; }
fi
SECOND=""
for i in {1..180}; do
  if [[ $(version) == $WANTED ]]; then
    SECOND=$(pgrep -f "$BIN" | grep -vx "$FIRST" | head -1)
    [[ -n $SECOND ]] && ! kill -0 $FIRST 2>/dev/null && { aside $SECOND & break; }
  fi
  sleep 1
done
[[ $(version) == $WANTED ]] || { print "FAIL still version $(version), wanted $WANTED"; tail -5 "$LOG"; exit 1; }
[[ -n $SECOND ]] || { print "FAIL version $WANTED is in place but the app did not reopen"; tail -5 "$LOG"; exit 1; }
sleep 12
kill -0 $SECOND 2>/dev/null || { print "FAIL the new app stopped by itself"; tail -8 "$LOG"; exit 1; }
if strings -a "$BIN" | grep -q DAHBA_E2E; then print "FAIL the app in place still has the test hook"; exit 1; fi
codesign --verify --deep --strict "$APP" 2>/dev/null || { print "FAIL the app in place does not pass its seal check"; exit 1; }
if [[ $MODE == itself ]]; then
  grep -q 'taking the update without a press' "$LOG" || { print "FAIL the app did not say that it took the update by itself"; exit 1; }
  # The newer app is a normal build: what it says is in its node's log, not in the test's
  NEWER=("$WORK"/data/node/*/logs/dahba.log(N))
  grep -qh 'Mining goes on' $NEWER /dev/null || { print "FAIL the newer app does not mine on"; exit 1; }
  if [[ -n $SHUT ]]; then
    grep -h 'Mining for a wallet that waits for its password' $NEWER /dev/null | tail -1 | grep . || { print "FAIL the newer app does not mine for the shut wallet"; exit 1; }
  fi
  MINED=$(sed -n '/Mining goes on/,$p' $NEWER | grep -c 'via submit block')
  (( MINED > 0 )) || { print "FAIL the newer app says it mines on and made no block"; exit 1; }
  print "the newer app mines on: $MINED lines of its own blocks since"
fi
STARTS=$(grep -c 'dahbad v' "$LOG")
print "PASS taken: version $WAS became $(version), process $FIRST became $SECOND, the node started $STARTS times, seal ok, wallet file kept: $(ls "$WORK/data" | tr '\n' ' ')"
