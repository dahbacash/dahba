#!/bin/bash
# The wallet engine for browsers, built once for each state of its code and taken from there after.
#
#   web/engine.sh [--threads]     -> web/pkg (and web/pkg-threads), as web/build-engine.sh makes them
#   web/engine.sh keep            keeps the engine that is in web/pkg and web/pkg-threads now
#
# web/engine-of.sh names the code the engine is built from. An engine built for that name before is
# copied from ~/.cache/dahba-engine/<name> in a second; one that was not is built
# (web/build-engine.sh) and kept there. So a commit that changes the screens alone never builds an
# engine, and never has to borrow one from another folder by hand.
# DAHBA_ENGINE_FRESH=1 builds all the same. Code with changes that are not in a commit has no
# name: it is built and not kept.
set -e
cd "$(dirname "$0")/.."
KEPT="${DAHBA_ENGINES:-$HOME/.cache/dahba-engine}"
NAME="$(web/engine-of.sh)" || NAME=""
whole() { [ -f "$1/pkg/dahba_web_wallet_bg.wasm" ] && { [ "$2" != "--threads" ] || [ -f "$1/pkg-threads/dahba_web_wallet_bg.wasm" ]; }; }
# keep <built folders>: puts them under the code's name
keep() {
    [ -n "$NAME" ] || { echo "not kept: the engine's code has changes that are not in a commit"; return 0; }
    rm -rf "$KEPT/$NAME.new"
    mkdir -p "$KEPT/$NAME.new"
    for built in "$@"; do
        cp -cR "web/$built" "$KEPT/$NAME.new/$built"
    done
    # One built for every browser alone leaves the many-core one that was kept before where it is
    [ -d "$KEPT/$NAME.new/pkg-threads" ] || [ ! -d "$KEPT/$NAME/pkg-threads" ] || cp -cR "$KEPT/$NAME/pkg-threads" "$KEPT/$NAME.new/pkg-threads"
    git rev-parse HEAD > "$KEPT/$NAME.new/commit"
    rm -rf "$KEPT/$NAME"
    mv "$KEPT/$NAME.new" "$KEPT/$NAME"
    echo "kept as $KEPT/$NAME"
}
if [ "$1" == "keep" ]; then
    whole web --threads || { echo "no whole engine in web/pkg and web/pkg-threads" >&2; exit 1; }
    keep pkg pkg-threads
    exit 0
fi
if [ -n "$NAME" ] && [ -z "$DAHBA_ENGINE_FRESH" ] && whole "$KEPT/$NAME" "$1"; then
    for built in pkg pkg-threads; do
        [ -d "$KEPT/$NAME/$built" ] || continue
        rm -rf "web/$built"
        cp -cR "$KEPT/$NAME/$built" "web/$built"
    done
    echo "the engine for this code was built before ($(cut -c1-8 "$KEPT/$NAME/commit")): taken from $KEPT/$NAME"
    exit 0
fi
bash web/build-engine.sh "$@"
if [ "$1" == "--threads" ]; then keep pkg pkg-threads; else keep pkg; fi
