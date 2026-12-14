# What is changed here

This is `pasta_curves` 0.6.1 as published on crates.io, with one change: where the target's
widest product is 64 bits, the two fields multiply on 32-bit halves of their limbs.

## Why

A privacy proof is made of multiplications in these two fields, hundreds of millions of them.
The crate multiplies two 64-bit limbs into a 128-bit product. A processor does that in one
instruction or two. WebAssembly has no such instruction: there every one of those products is a
call to a library routine (`__multi3`), 32 calls for one field multiplication. So a proof in a
browser took several times as long as in the desktop app, and on a phone a payment waited ten
seconds and more for each proof.

Measured on one multiplication, in a browser on an Apple M6:

|                         | Chrome's engine | Safari's engine |
|-------------------------|-----------------|-----------------|
| as published            | 52 ns           | 50 ns           |
| on halves (this change) | 33 ns           | 31 ns           |

## What

- `src/fields/halves.rs` (new): the Montgomery multiplication on eight 32-bit limbs, with the
  bounds that show nothing in it overflows, and the test that holds it to the published one.
- `src/fields/fp.rs`, `src/fields/fq.rs`: `mul_portable` and `square_portable` are the published
  ones under the names `mul_wide` and `square_wide`, and on `wasm32` (or with
  `--cfg pasta_curves_halves`, on any target) they are `mul_halves`. Two constants for it,
  worked out from the ones that were there (`MODULUS_HALVES`, `INV_HALF`).
- `src/fields.rs`: the module's line. `Cargo.toml`: the name of the `cfg`.

Left out of the published crate, as no part of what is built: its book, its Sage scripts, its
notes for contributors and its `rust-toolchain.toml`.

Nothing else differs. On every other target the crate is built as it was published.

## What it answers

The same value in the same form, limb for limb: a field element is the same four limbs
whichever way it was multiplied. Addresses, notes, nullifiers and proofs made in a browser are
the ones the desktop app and the node make and take.

## How it is checked

From this folder:

    cargo test --release --lib halves
    RUSTFLAGS="--cfg pasta_curves_halves" cargo test --release --features glv,serde,zeroize

The first holds the multiplication on halves to the published one, for each field, on every
pair of the values at the borders and on four million rounds of six multiplications and a
squaring each: values made of the limbs that carry in every way, and one operand of any 256
bits, as it is where a value is brought into Montgomery form. The second runs every test of the crate on the halves,
on this machine: the fields' own, the curves', the known answers.

`testing/tests.sh` runs both with the rest of the tests (`testing/vendored.sh`).

## Taking a newer version

Copy the new version over this folder, make the same change to the two fields (it is two
functions in each), keep `src/fields/halves.rs`, and run the two commands above.
