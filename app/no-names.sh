#!/bin/sh
# Stops a release that names the computer or the person who built it.
#
#   app/no-names.sh <file or folder>...
#
# A compiler writes the full path of every source file into the program (for its error messages),
# and that path holds the builder's home folder, which is their user name. The build scripts tell
# the compiler to write other paths (see `builder_paths` below); this looks at what came out. It
# reads every file as it is, so a packed file (.dmg, .zip, .gz, an installer) has to be checked
# before it is packed. Prints the files that fail and ends with 1.
#
# Sourced with `.` after NO_NAMES_SHARED=1, it only defines what the build scripts share:
#   REMAP        for RUSTFLAGS: the home folder, the toolchains, the registry and the repository
#                each under a short made-up path (of several that fit, the compiler takes the last)
#   PREFIX_MAP   the same for C and C++ (CFLAGS, CXXFLAGS)
builder_paths() {
    ROOT_OF_CODE=$1
    REMAP="--remap-path-prefix=$HOME=/home --remap-path-prefix=$HOME/.rustup=/rustup --remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$ROOT_OF_CODE=/dahba"
    PREFIX_MAP="-ffile-prefix-map=$HOME=/home"
}
no_names() {
    found=$(LC_ALL=C grep -rla -e "$HOME" -e "/Use""rs/" -e "/home/$(id -un)" -e "$(id -un)" "$@" 2>/dev/null || true)
    if [ -n "$found" ]; then
        echo "the builder's folder or name is in:" >&2
        echo "$found" >&2
        return 1
    fi
}
# A build script sets NO_NAMES_SHARED before it sources this, and gets the two functions alone
if [ -z "${NO_NAMES_SHARED:-}" ]; then
    [ $# -gt 0 ] || { echo "usage: $0 <file or folder>..." >&2; exit 2; }
    no_names "$@"
fi
