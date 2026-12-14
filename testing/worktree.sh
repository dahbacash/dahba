#!/bin/zsh
# A work copy of one's own that does not build from nothing:
#
#   testing/worktree.sh <name> [branch]   makes ../dahba-wt-<name> on a new branch (<name> where none
#                                         is given) from origin/main, with a build folder to start from
#   testing/worktree.sh                   in a work copy whose build folders are gone: gives it new ones
#
# Every work copy builds in its own target folder (two that share one take each other's builds
# for their own). Built from nothing, that is some 300 libraries from outside, which are the same
# in every copy. So a new copy's build folders start as copies of the newest ones another work
# copy has: on this disk a copy takes a few seconds and no room until a file changes. Every file
# of the code is then marked as newer than that build, so the compiler builds all of this
# repository's own code again, from this copy, and takes the outside libraries as they are.
# A folder that a build is writing to at that moment is passed over for the next newest.
set -eu
KINDS=(release tests)
MAIN=$(cd $(git rev-parse --git-common-dir)/.. && pwd)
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
  [[ ! -e target/$kind ]] || { print "target/$kind is there: left as it is"; continue }
  from=""
  # Newest first, by when its libraries were last written
  # The tests' folder (testing/tests.sh) is a target folder of its own, with a release folder in it
  inside=""
  [[ $kind != tests ]] || inside=/release
  for other in ${MAIN:h}/dahba-wt-*/target/$kind$inside/deps(N/om); do
    other=${other:h}
    [[ $other != $COPY/* ]] || continue
    # The compiler holds this lock while it builds there
    [[ ! -f $other/.cargo-lock ]] || lockf -k -s -t 0 $other/.cargo-lock true 2>/dev/null || continue
    from=${other%$inside}
    break
  done
  [[ -n $from ]] || { print "target/$kind: no other work copy has one, the first build here is from nothing"; continue }
  cp -Rc $from target/$kind.part && mv target/$kind.part target/$kind
  print "target/$kind starts as a copy of $from"
done
git ls-files -z | xargs -0 touch
print "$COPY is ready"
