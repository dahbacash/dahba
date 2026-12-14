#!/bin/zsh
# A work copy of one's own that does not build from nothing:
#
#   testing/worktree.sh <name> [branch]   makes ../dahba-wt-<name> on a new branch (<name> where none
#                                         is given) from origin/main, with a build folder to start from
#   testing/worktree.sh                   in a work copy whose build folders are gone: gives it new ones
#   testing/worktree.sh --folder <kind>   gives this work copy that one build folder, where it has
#                                         none (app/release.sh, for the app builds)
#
# Every work copy builds in its own target folder (two that share one take each other's builds
# for their own). Built from nothing, that is some 300 libraries from outside, which are the same
# in every copy. So a new copy's build folders start as copies of the newest ones another work
# copy has: on this disk a copy takes a few seconds and no room until a file changes. Every file
# of the code is then marked as newer than that build, so the compiler builds all of this
# repository's own code again, from this copy, and takes the outside libraries as they are.
# A folder that a build is writing to at that moment is passed over for the next newest.
set -eu
# Each build folder a work copy fills, and where in it the compiler keeps the libraries it built:
#   release                  the programs that ship, and the node the browser tests run on
#   tests                    testing/tests.sh: a target folder of its own, with a release folder in it
#   wasm32-unknown-unknown   the browser engine that runs everywhere (app/web/build-engine.sh)
#   wasm-threads             the browser engine that proves on several cores: a target folder of its own
#   side/<kind>              the app builds of app/release.sh, each in a target folder of its own
# The engines and the app builds were left out once: a work copy's first release built the Intel
# Mac and Windows apps from nothing, some 700 libraries each, in place of the few of its own code.
typeset -A INSIDE=(
  release ""
  tests /release
  wasm32-unknown-unknown /release
  wasm-threads /wasm32-unknown-unknown/release
  side/mac-arm64 /aarch64-apple-darwin/release
  side/mac-x64 /x86_64-apple-darwin/release
  side/windows /x86_64-pc-windows-msvc/release
)
KINDS=(release tests wasm32-unknown-unknown wasm-threads side/mac-arm64 side/mac-x64 side/windows)
MAIN=$(cd $(git rev-parse --git-common-dir)/.. && pwd)
# One build folder of this work copy's, from the newest another one has; none where no other has one
folder() {
  local kind=$1 inside=${INSIDE[$1]} from="" other
  [[ ! -e target/$kind ]] || { print "target/$kind is there: left as it is"; return }
  # Newest first, by when its libraries were last written
  for other in ${MAIN:h}/dahba-wt-*/target/$kind$inside/deps(N/om); do
    other=${other:h}
    [[ $other != $COPY/* ]] || continue
    # The compiler holds this lock while it builds there
    [[ ! -f $other/.cargo-lock ]] || lockf -k -s -t 0 $other/.cargo-lock true 2>/dev/null || continue
    from=${other%$inside}
    break
  done
  [[ -n $from ]] || { print "target/$kind: no other work copy has one, the first build here is from nothing"; return }
  mkdir -p target/${kind:h}
  cp -Rc $from target/$kind.part && mv target/$kind.part target/$kind
  print "target/$kind starts as a copy of $from"
}
if [[ ${1:-} == --folder ]]; then
  # This copy's own code builds anew in it as it is: its place on the disk is part of what names
  # each of its libraries
  COPY=$(git rev-parse --show-toplevel)
  cd $COPY
  (( ${+INSIDE[${2:-}]} )) || { print -u2 "no such build folder: ${2:-}"; exit 1 }
  folder $2
  exit 0
fi
if (( $# )); then
  NAME=$1 BRANCH=${2:-$1}
  COPY=${MAIN:h}/dahba-wt-$NAME
  [[ ! -e $COPY ]] || { print -u2 "$COPY is there already"; exit 1 }
  git -C $MAIN fetch -q origin
  git -C $MAIN worktree add -q $COPY -b $BRANCH origin/main
  # The screens' packages, as installed once beside the main folder
  [[ ! -d $MAIN/app/node_modules || -e $COPY/app/node_modules ]] || ln -s $MAIN/app/node_modules $COPY/app/node_modules
else
  COPY=$(git rev-parse --show-toplevel)
fi
cd $COPY
mkdir -p target
for kind in $KINDS; do
  folder $kind
done
git ls-files -z | xargs -0 touch
print "$COPY is ready"
