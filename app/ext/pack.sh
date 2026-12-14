#!/bin/bash
# Builds the extension for the main network and packs the file the Chrome Web Store takes.
#
#   ext/pack.sh [out folder]      -> <out>/Dahba-<version>-chrome.zip   (default: ../target/downloads)
#
# The wallet engine must have been built first (web/build-engine.sh --threads).
# DAHBA_NODE names another node, DAHBA_TEST_NODE another node of the test network (the switch in
# Settings); the store's file talks to those two nodes and to nothing else.
set -e
cd "$(dirname "$0")/.."
NODE="${DAHBA_NODE:-wss://node.dahba.cash}"
TEST_NODE="${DAHBA_TEST_NODE:-wss://testnet-node.dahba.cash}"
# The desk dollars come in and go out at, as src/desks.ts names it
DESK="https://dex.dahba.cash"
# Where it reports to while "Share diagnostics" is on, as src/desks.ts names it
DIAGNOSTICS="https://diagnostics.dahba.cash"
OUT="$(mkdir -p "${1:-../target/downloads}" && cd "${1:-../target/downloads}" && pwd)"
for engine in web/pkg web/pkg-threads; do
    if [ ! -f "$engine/dahba_web_wallet_bg.wasm" ]; then
        echo "missing $engine: run web/build-engine.sh --threads first" >&2
        exit 1
    fi
done
VITE_DAHBA_NETWORK=mainnet VITE_DAHBA_NODE="$NODE" VITE_DAHBA_TEST_NODE="$TEST_NODE" pnpm ext:build
VERSION="$(node -p 'require("./dist-ext/manifest.json").version')"
# What went into the file is what was asked for
if ! grep -q "connect-src 'self' $NODE $TEST_NODE $DESK $DIAGNOSTICS;" dist-ext/manifest.json; then
    echo "the built manifest does not name $NODE, $TEST_NODE, $DESK and $DIAGNOSTICS" >&2
    exit 1
fi
# Nothing of the computer it was built on is in it
sh ./no-names.sh dist-ext
ZIP="$OUT/Dahba-$VERSION-chrome.zip"
rm -f "$ZIP"
# Same bytes from the same files: no extra fields, files in one order, one file time
find dist-ext -exec touch -t 202601010000 {} +
(cd dist-ext && find . -type f | LC_ALL=C sort | zip -X -q -9 "$ZIP" -@)
echo "$ZIP"
shasum -a 256 "$ZIP"
