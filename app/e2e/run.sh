#!/bin/zsh
# Runs one phase of wallet.js in the test build of the app, on the local test network, in a data
# folder of its own. The window is put at the edge of the screen and nothing is clicked for real.
#   run.sh <app bundle built with --features e2e> <phase> <data folder> <report file> ['<expect json>']
# Only the copy started here is stopped afterwards; a copy that is already open is left alone.
#
# E2E_NETWORK=settings starts the app on the network its settings name (in a new folder: the main
# one) and not on the local test network. That is for the phase "network", which presses the
# switch between the two public networks: put a peer.txt and a peer-testnet.txt into the data
# folder first, so that the app's node stays with nodes of this machine. The app stays open
# through every press.
set -u
APP=$1 PHASE=$2 DIR=$3 OUT=$4 EXPECT=${5:-null}
HERE=${0:a:h}
mkdir -p "$DIR"
# Combining by itself is on in a new folder, and pays fees whenever it likes: the phases count on
# balances to the last coin, so a folder that says nothing of it starts with it switched off
[[ -f "$DIR/settings.json" ]] || print -r -- '{"combine_by_itself":false}' > "$DIR/settings.json"
SCRIPT="$DIR/../e2e-$PHASE.js"
{ print -r -- "const PHASE = \"$PHASE\"; const EXPECT = $EXPECT;"; cat "$HERE/wallet.js"; } > "$SCRIPT"
rm -f "$OUT"
BEFORE=" $(pgrep -f 'Dahba.app/Contents/MacOS/dahba' | tr '\n' ' ')"
NETWORK=(--env DAHBA_NETWORK=test)
[[ ${E2E_NETWORK:-test} == settings ]] && NETWORK=()
open -n -g --env DAHBA_APP_DIR="$DIR" $NETWORK --env DAHBA_E2E_SCRIPT="$SCRIPT" --env DAHBA_E2E_OUT="$OUT" --stdout "$OUT.app.log" --stderr "$OUT.app.log" "$APP"
# The copies started here: every process of the app that was not there before
ours() {
  for p in $(pgrep -f 'Dahba.app/Contents/MacOS/dahba'); do [[ "$BEFORE" == *" $p "* ]] || print $p; done
}
# Out of the way, with a corner left on screen so that the window keeps drawing. The process is
# looked for at every try: asked about before the system knows it, it would be an error, and the
# window would stay where it opened. A second of tries; why none was found goes to a file.
aside() {
  osascript -l JavaScript -e "const all = Application('System Events').processes; let w; for (let i = 0; i < 4 && !w; i++) { try { w = all.whose({unixId: $1})[0].windows[0]; w.position(); } catch (e) { w = undefined; delay(0.25); } } if (!w) throw new Error('none'); w.position = [5000, 5000]; w.position().join(',')" 2>>"$OUT.aside.log" | sed 's/^/window at /' | grep .
}
SEEN=" "
for i in {1..40}; do
  [[ -n "$(ours)" ]] && break
  sleep 0.25
done
[[ -z "$(ours)" ]] && { print "the app did not start"; exit 2; }
for i in {1..${E2E_SECONDS:-540}}; do
  # A copy whose window is not there yet is looked at again at the next turn
  for p in $(ours); do
    [[ "$SEEN" == *" $p "* ]] || { aside $p && SEEN+="$p "; }
  done
  grep -q '^DONE' "$OUT" 2>/dev/null && break
  if [[ -z "$(ours)" ]]; then
    # A copy that starts itself again is gone for a moment between the two
    sleep 3
    [[ -z "$(ours)" ]] && { print "the app stopped by itself"; break; }
  fi
  sleep 1
done
for p in $(ours); do kill $p 2>/dev/null; done
cat "$OUT" 2>/dev/null
grep -q '^DONE all passed' "$OUT" 2>/dev/null
