#!/bin/bash
# Builds the wallet engine for browsers.
#
#   web/build-engine.sh             the build every browser runs            -> web/pkg
#   web/build-engine.sh --threads   also the one that proves on many cores  -> web/pkg-threads
#
# The second needs Rust nightly with its sources (it rebuilds the standard library with shared
# memory): rustup toolchain install nightly --component rust-src --target wasm32-unknown-unknown
set -e
cd "$(dirname "$0")/../.."
CLEAN_PATH="$HOME/.cargo/bin:$PATH"
TOOLCHAINS="$HOME/.rustup/toolchains"
HOST="$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')"
HOST="${HOST:-aarch64-apple-darwin}"
# rustup's own toolchain ahead of any other cargo on this machine
export PATH="$TOOLCHAINS/stable-$HOST/bin:$CLEAN_PATH"
JOBS="${JOBS:-6}"
# One C library is compiled along the way (secp256k1), and Apple's compiler has no WebAssembly target
LLVM="${LLVM:-/opt/homebrew/opt/llvm/bin}"
export CC_wasm32_unknown_unknown="$LLVM/clang" AR_wasm32_unknown_unknown="$LLVM/llvm-ar"
unset CC AR
# Random bytes come from the browser's crypto.getRandomValues; without this the build stops
RANDOM_FROM_BROWSER='--cfg getrandom_backend="wasm_js"'
# Nothing of the computer it is built on goes into the engine (app/no-names.sh)
NO_NAMES_SHARED=1
. app/no-names.sh
builder_paths "$PWD"
RANDOM_FROM_BROWSER="$RANDOM_FROM_BROWSER $REMAP"
export CFLAGS_wasm32_unknown_unknown="$PREFIX_MAP"

# A work copy's first engines start from the newest ones another work copy built: only this copy's
# own code is built then, not some 300 libraries from nothing (testing/worktree.sh)
for folder in wasm32-unknown-unknown wasm-threads; do
    [ -d "target/$folder" ] || zsh testing/worktree.sh --folder "$folder" || true
done
echo "The engine for every browser"
RUSTFLAGS="$RANDOM_FROM_BROWSER" nice -n 10 wasm-pack build wallet/web --release --target web --no-pack \
    --out-dir ../../app/web/pkg --out-name dahba_web_wallet -- -j "$JOBS"

# Memory that several workers share: the compiler is told to use atomic operations, and the linker
# to make the memory shared, to take it from the page, and to keep what each thread needs for its
# own variables. Up to 2 GB: phones refuse to promise more.
SHARED_MEMORY="-C target-feature=+atomics,+bulk-memory,+mutable-globals \
 -C link-arg=--shared-memory -C link-arg=--import-memory -C link-arg=--max-memory=2147483648 \
 -C link-arg=--export=__wasm_init_tls -C link-arg=--export=__tls_size -C link-arg=--export=__tls_align -C link-arg=--export=__tls_base -C link-arg=--export=__heap_base"

if [ "$1" == "--threads" ]; then
    echo "The engine that proves on several cores"
    CARGO_TARGET_DIR="$PWD/target/wasm-threads" \
    RUSTFLAGS="$RANDOM_FROM_BROWSER $SHARED_MEMORY" \
    PATH="$TOOLCHAINS/nightly-$HOST/bin:$CLEAN_PATH" \
        nice -n 10 wasm-pack build wallet/web --release --target web --no-pack \
        --out-dir ../../app/web/pkg-threads --out-name dahba_web_wallet -- -j "$JOBS" --features threads -Z build-std=panic_abort,std
fi

for built in app/web/pkg app/web/pkg-threads; do
    [ ! -d "$built" ] || no_names "$built"
done

# The thread pool's helper asks for "the engine's folder"; this is what a bundler finds there
if [ -d app/web/pkg-threads ]; then
    printf 'export * from "./dahba_web_wallet.js";\nexport { default } from "./dahba_web_wallet.js";\n' > app/web/pkg-threads/index.js
fi
