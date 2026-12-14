#!/bin/zsh
# The checks of the crates kept in vendor/, which are changed copies of published ones and no part
# of the workspace: what each change is, and what holds it to the published crate, is in the
# crate's DAHBA.md. testing/tests.sh runs this with all the tests.
set -e
cd ${0:a:h:h}/vendor/pasta_curves
nice -n 10 cargo test --release --lib halves
RUSTFLAGS="--cfg pasta_curves_halves" nice -n 10 cargo test --release --features glv,serde,zeroize
