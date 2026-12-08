#!/bin/zsh
# Builds the Mac app for one kind of Mac and packs it as the disk image people download:
#
#   app/mac-download.sh arm64|x64 [out folder]     ->  <out>/Dahba-<version>-mac-<arm64|x64>.dmg
#                                                       <out>/Dahba-<version>-mac-<arm64|x64>.app.tar.gz
#
# The .app.tar.gz is the same sealed app, packed the way the app's own updater takes it
# (the release's signing step signs it).
# The app is not signed with a developer certificate. It is sealed with an ad-hoc signature, because
# a bundle whose seal does not check out opens on another Mac as "damaged" with no way past it;
# with the seal, macOS offers "Open Anyway" in System Settings.
# The script stops if the program needs a library that is not part of macOS (Homebrew's liblzma was
# one: .cargo/config.toml now has it compiled in).
set -eu
HERE=${0:a:h}
KIND=${1:?arm64 or x64}
OUT=${2:-$HERE/../target/downloads}
case $KIND in
  arm64) TARGET=aarch64-apple-darwin;;
  x64) TARGET=x86_64-apple-darwin;;
  *) print "arm64 or x64"; exit 2;;
esac
VERSION=$(sed -n 's/.*"version": "\(.*\)".*/\1/p' $HERE/package.json | head -1)
TOOLCHAIN=$(rustup which rustc | sed 's|/bin/rustc$||')
export PATH="$TOOLCHAIN/bin:$HOME/.cargo/bin:$PATH"
cd $HERE
# With DAHBA_SCREENS_BUILT=1 the screens in dist/ are taken as they are (`pnpm build` made them):
# a release builds them once for the app builds it runs side by side, which would otherwise
# each write the same folder while another reads it
SCREENS=()
[[ -n ${DAHBA_SCREENS_BUILT:-} ]] && SCREENS=(--config '{"build":{"beforeBuildCommand":""}}')
# Nothing of the computer it is built on goes into the program (app/no-names.sh)
NO_NAMES_SHARED=1
. $HERE/no-names.sh
builder_paths ${HERE:h}
CARGO_BUILD_JOBS=${JOBS:-6} env -u AR -u CC -u CXX RUSTFLAGS="$REMAP" CFLAGS="$PREFIX_MAP" CXXFLAGS="$PREFIX_MAP" nice -n 10 pnpm tauri build --target $TARGET $SCREENS

# CARGO_TARGET_DIR names another build folder (a release gives each kind of build its own, so
# that they run side by side: builds that share one folder wait for each other)
APP=${CARGO_TARGET_DIR:-$HERE/../target}/$TARGET/release/bundle/macos/Dahba.app
BIN=$APP/Contents/MacOS/dahba
if strings $BIN | grep -q DAHBA_E2E; then print "the test hook is in this build"; exit 1; fi
no_names $APP
FOREIGN=$(otool -L $BIN | tail -n +2 | awk '{print $1}' | grep -v -e '^/usr/lib/' -e '^/System/Library/' || true)
if [[ -n $FOREIGN ]]; then print "the program needs libraries that are not part of macOS:\n$FOREIGN"; exit 1; fi

STAGE=$(mktemp -d)
ditto $APP $STAGE/Dahba.app
codesign --force --deep -s - $STAGE/Dahba.app
codesign --verify --deep --strict $STAGE/Dahba.app
mkdir -p $OUT
TGZ=$OUT/Dahba-$VERSION-mac-$KIND.app.tar.gz
rm -f $TGZ
# Packed as tightly as the tools at hand allow: the download site takes no file over 25 MiB, and
# the Intel app is close to that
TAR=$(mktemp -d)/Dahba.app.tar
# The archive names no owner either: tar writes the user's name beside every file otherwise
COPYFILE_DISABLE=1 tar --uid 0 --gid 0 --uname root --gname wheel -cf $TAR -C $STAGE Dahba.app
if tar -tvf $TAR | grep -q -w "$(id -un)"; then print "the update file names its builder"; exit 1; fi
if command -v 7zz >/dev/null; then 7zz a -tgzip -mx=9 -bso0 -bsp0 $TGZ $TAR; else gzip -9 -c $TAR > $TGZ; fi
rm -rf ${TAR:h}
ln -s /Applications $STAGE/Applications
DMG=$OUT/Dahba-$VERSION-mac-$KIND.dmg
rm -f $DMG
hdiutil create -quiet -volname Dahba -srcfolder $STAGE -fs HFS+ -format ULMO $DMG
rm -rf $STAGE
lipo -archs $BIN
# The Mac this runs on keeps one Dahba app, the owner's own: Spotlight lists every bundle a build
# leaves behind, and a copy from other code opened on the owner's data can harm it
rm -rf $APP
ls -l $DMG $TGZ
