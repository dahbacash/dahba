#!/bin/zsh
# The node's and the wallets' own tests, built with the tests' settings and run in turn:
#
#   testing/tests.sh                          all of them (the desktop app's are apart: cargo test --release -p dahba-app)
#   testing/tests.sh --no-run                 builds them and runs none
#   testing/tests.sh -p dahba-shielded        what follows is `cargo test`'s own: one package,
#   testing/tests.sh -p dahba-wallet spends     tests by name, -- --nocapture
#
# The tests' settings are a release's without the pass that optimizes each program as a whole
# (link-time optimization). There are 85 test programs, and after any change every one of them
# took that pass: most of what a build of the tests cost. What a test proves is the same: the
# same code, as optimized within each library, the same checks for overflow, the same tests.
# They build into target/tests, apart from the programs that ship (target/release), so neither
# rebuilds the other's libraries. The programs that ship, and the node the browser tests run on,
# are built as before.
#
# The settings are given here and not as a profile in Cargo.toml: that file is part of what names
# the browser engine (app/web/engine-of.sh), and a change to it would have every screen wait for
# a new engine.
#
# It takes its turn (testing/turn.sh): of the builds several work copies start, two run at a time.
# JOBS sets how many compilers run at once (6).
set -u
HERE=${0:a:h}
cd ${HERE:h}
TOOLCHAIN=$(rustup which rustc | sed 's|/bin/rustc$||')
export PATH="$TOOLCHAIN/bin:$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS=${JOBS:-6}
export CARGO_TARGET_DIR=$PWD/target/tests
export CARGO_PROFILE_RELEASE_LTO=off
# A test that panics names the functions it came through
export CARGO_PROFILE_RELEASE_STRIP=false
ALL=(--workspace --exclude dahba-app --lib --bins --tests)
case ${1:-} in
  ""|--no-run|--no-fail-fast|--) WHAT=($ALL);;
  *) WHAT=();;
esac
# The crates kept in vendor/ are no part of the workspace: with all the tests, theirs run first
if [[ ${#WHAT} -gt 0 && ${1:-} != --no-run ]]; then
  zsh $HERE/turn.sh zsh $HERE/vendored.sh || exit 1
fi
exec zsh $HERE/turn.sh nice -n 10 cargo test --release $WHAT "$@"
