#!/bin/zsh
# Builds the Windows installer on a Mac: target/x86_64-pc-windows-msvc/release/bundle/nsis/Dahba_<version>_x64-setup.exe
#
#   app/windows-on-mac.sh [-j N]
#
# The team also builds it on a Windows machine, where the app is driven through its own window. This script is the way to get the same installer without one.
# What it produces has to be started on Windows before it is handed out: nothing here can run it.
#
# Needs once: `rustup target add x86_64-pc-windows-msvc`, `cargo install --locked cargo-xwin`, and
# Homebrew's llvm (clang-cl, llvm-lib, llvm-rc). cargo-xwin fetches Microsoft's C runtime and SDK
# into ~/Library/Caches/cargo-xwin on its first run. Everything else is put in $TOOLS below:
#   lld-link   the linker, which is Rust's own rust-lld under the name the build looks for
#   ml64.exe   Microsoft's assembler is not on a Mac and llvm-ml cannot read crypto/hashes'
#              keccakf1600_x86-64-msvc.asm, so the same routine is assembled from its GNU-syntax
#              file (keccakf1600_x86-64-mingw64.s, same calling convention) by clang
#   makensis   the installer maker, unpacked from Homebrew's bottle (no `brew install` needed)
set -eu
HERE=${0:a:h}
TOOLS=${DAHBA_WINDOWS_TOOLS:-$HOME/.cache/dahba-windows-tools}
LLVM=${LLVM_BIN:-/opt/homebrew/opt/llvm/bin}
TOOLCHAIN=$(rustup which rustc | sed 's|/bin/rustc$||')
mkdir -p $TOOLS/bin

ln -sf $TOOLCHAIN/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/rust-lld $TOOLS/bin/lld-link

cat > $TOOLS/bin/ml64.exe <<EOF
#!/bin/sh
out=""; src=""
for a in "\$@"; do case "\$a" in -Fo*) out="\${a#-Fo}";; *.asm) src="\$a";; esac; done
case "\$src" in
  *keccakf1600_x86-64-msvc.asm) exec $LLVM/clang --target=x86_64-pc-windows-msvc -c "\${src%msvc.asm}mingw64.s" -o "\$out";;
  *) exec $LLVM/llvm-ml -m64 "\$@";;
esac
EOF
chmod +x $TOOLS/bin/ml64.exe

if [[ ! -x $TOOLS/bin/makensis ]]; then
  brew fetch --force-bottle makensis >/dev/null
  mkdir -p $TOOLS/nsis
  tar -xzf "$(brew --cache --force-bottle makensis)" -C $TOOLS/nsis
  NSIS=$(print -l $TOOLS/nsis/makensis/*(/) | tail -1)
  printf '#!/bin/sh\nNSISDIR=%s exec %s "$@"\n' $NSIS/share/nsis $NSIS/bin/makensis > $TOOLS/bin/makensis
  chmod +x $TOOLS/bin/makensis
fi

export PATH="$TOOLS/bin:$TOOLCHAIN/bin:$HOME/.cargo/bin:$LLVM:$PATH"
# The workspace links the whole C runtime in (.cargo/config.toml); Tauri's half-static runtime must
# stay off or the two fight at link time. A build script that already ran with it on has to run again.
export STATIC_VCRUNTIME=false
# Nothing of the computer it is built on goes into the program (app/no-names.sh). Flags given
# here stand in place of the ones .cargo/config.toml has for this target, so its one is repeated.
NO_NAMES_SHARED=1
. $HERE/no-names.sh
builder_paths ${HERE:h}
export RUSTFLAGS="$REMAP -C target-feature=+crt-static"
# With DAHBA_SCREENS_BUILT=1 the screens in dist/ are taken as they are (see app/mac-download.sh)
SCREENS=()
[[ -n ${DAHBA_SCREENS_BUILT:-} ]] && SCREENS=(--config '{"build":{"beforeBuildCommand":""}}')
touch $HERE/src-tauri/build.rs
cd $HERE
# CARGO_TARGET_DIR names another build folder (see app/mac-download.sh)
BUILT=${CARGO_TARGET_DIR:-$HERE/../target}/x86_64-pc-windows-msvc/release
EXE=$BUILT/dahba.exe

# With DAHBA_TEST_COPY=<folder>, the copy the window tests drive is built first and left there with
# the key its updates are signed with (as the Windows run builds it: an older version number, the
# test hook, updates asked of the machine itself). The installer is built after it, so that what
# stays in target/ is the program that is handed out.
if [[ -n ${DAHBA_TEST_COPY:-} ]]; then
  mkdir -p $DAHBA_TEST_COPY
  rm -f $DAHBA_TEST_COPY/test.key $DAHBA_TEST_COPY/test.key.pub
  pnpm tauri signer generate --ci -p test -w $DAHBA_TEST_COPY/test.key >/dev/null
  node -e '
    const fs = require("fs"), dir = process.argv[1];
    fs.writeFileSync(dir + "/test.conf.json", JSON.stringify({ version: "0.0.1", plugins: { updater: {
      pubkey: fs.readFileSync(dir + "/test.key.pub", "utf8").trim(),
      endpoints: ["http://127.0.0.1:8765/latest.json"],
      dangerousInsecureTransportProtocol: true,
    } } }));' $DAHBA_TEST_COPY
  env -u AR -u CC -u CXX pnpm tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --features e2e --no-bundle --config $DAHBA_TEST_COPY/test.conf.json $SCREENS -- "$@"
  strings $EXE | grep -q DAHBA_E2E || { print "the test copy has no test hook"; exit 1; }
  no_names $EXE
  cp $EXE $DAHBA_TEST_COPY/dahba-test.exe
  touch $HERE/src-tauri/build.rs
fi

env -u AR -u CC -u CXX pnpm tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc $SCREENS -- "$@"

if strings $EXE | grep -q DAHBA_E2E; then print "the test hook is in this build"; exit 1; fi
no_names $EXE
# Only DLLs that come with Windows may be needed: no Visual C++ package
NEEDS=$($LLVM/llvm-objdump -p $EXE | sed -n 's/.*DLL Name: //p' | tr 'A-Z' 'a-z' | sort -u)
if print -r -- "$NEEDS" | grep -qE 'vcruntime|msvcp|ucrtbase|api-ms-win-crt'; then print "the program needs a C runtime DLL:\n$NEEDS"; exit 1; fi
ls -l $BUILT/bundle/nsis/*-setup.exe
