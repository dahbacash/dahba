#!/bin/zsh
# The checks of the crates kept in vendor/, which are changed copies of published ones and no part
# of the workspace: what each change is, and what holds it to the published crate, is in the
# crate's DAHBA.md. testing/tests.sh runs this with all the tests.
set -e
cd ${0:a:h:h}/vendor/pasta_curves
nice -n 10 cargo test --release --lib halves
RUSTFLAGS="--cfg pasta_curves_halves" nice -n 10 cargo test --release --features glv,serde,zeroize
# The proof library: its published tests, and the ones that hold its two changed steps to the
# published ones. Its lock is the published one with the curve library at 0.6.1.
cd ../halo2_proofs
nice -n 10 cargo test --release --locked --features glv
