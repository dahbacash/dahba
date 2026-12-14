#!/bin/bash
# Names the program the browser engine is built from, as it stands in this folder's commit.
#
#   web/engine-of.sh                 -> sixteen letters, the same for every commit whose engine is the same
#   web/engine-of.sh parts [crate]   -> the folders of the crates a crate is made of, one a line
#                                       (the engine's crate where none is named; dahba-app is the desktop app)
#
# The engine (web/build-engine.sh) is made of the crate wallet/web and the crates of this
# repository it draws in, about a third of them, with the lock file and the build's own scripts.
# Two commits that agree in all of those give the same engine, whatever else differs between them:
# the screens, the node, the desktop app. So an engine built once is kept under this name
# (~/.cache/dahba-engine/<name>) and taken again by any commit of the same name: build-engine.sh
# does that, and the release tooling sends screens out on the strength of it.
#
# It refuses (exit 3) when one of those files has a change that is not in a commit: such an engine
# has no name.
set -eu
cd "$(dirname "$0")/../.."
HOST="$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')"
export PATH="$HOME/.rustup/toolchains/stable-${HOST:-aarch64-apple-darwin}/bin:$HOME/.cargo/bin:$PATH"
CRATE=dahba-web-wallet
[ "${1:-}" != parts ] || CRATE="${2:-$CRATE}"
PARTS="$(cargo metadata --format-version 1 --offline 2>/dev/null | python3 -c '
import json, sys
meta = json.load(sys.stdin)
root = meta["workspace_root"]
packages = {package["id"]: package for package in meta["packages"]}
nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
seen, left = set(), [package["id"] for package in meta["packages"] if package["name"] == sys.argv[1]]
if not left:
    sys.exit("no crate " + sys.argv[1] + " in this workspace")
while left:
    one = left.pop()
    if one in seen:
        continue
    seen.add(one)
    for dep in nodes[one]["deps"]:
        # What only a crate'"'"'s own tests use is not in the engine
        if all(kind.get("kind") == "dev" for kind in dep["dep_kinds"]):
            continue
        left.append(dep["pkg"])
for folder in sorted(packages[one]["manifest_path"][len(root) + 1:].rsplit("/", 1)[0] for one in seen if packages[one]["source"] is None):
    print(folder)
' "$CRATE")"
[ -n "$PARTS" ] || { echo "could not ask cargo which crates $CRATE is made of" >&2; exit 1; }
if [ "${1:-}" = parts ]; then
    echo "$PARTS"
    exit 0
fi
# With them: what fixes the versions of everything from outside, and the build itself
PARTS="$PARTS
Cargo.toml
Cargo.lock
app/web/build-engine.sh
app/no-names.sh"
for more in rust-toolchain.toml rust-toolchain .cargo; do
    [ ! -e "$more" ] || PARTS="$PARTS
$more"
done
CHANGED="$(echo "$PARTS" | tr '\n' '\0' | xargs -0 git status --porcelain --untracked-files=all -- | head -5)"
if [ -n "$CHANGED" ]; then
    echo "the engine's code has changes that are not in a commit:" >&2
    echo "$CHANGED" >&2
    exit 3
fi
echo "$PARTS" | tr '\n' '\0' | xargs -0 git ls-tree -r HEAD -- | shasum -a 256 | cut -c1-16
