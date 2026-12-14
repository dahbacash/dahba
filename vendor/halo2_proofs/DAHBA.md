# What is changed here

This is `halo2_proofs` 0.4.1 as published on crates.io, with two changes to how a proof is
made. Both do the same arithmetic with less work. The proof that comes out is the same bytes,
and checking a proof is as published.

## Why

A wallet makes a privacy proof for every payment out of a private balance, and the payment
waits for it: about a second in a browser on a computer, about two on a phone. Timed step by
step, two steps of the published prover did far more work than their result needs.

**The gates over the rows.** The largest step works every gate of the circuit out over the
rows of the extended domain (16,384 rows for the circuit the wallet proves). The gates are a
tree, and the published code walks it: each part is worked out wherever it stands, into a
vector of its own. For this circuit the tree names 2,316 columns where 96 are different, 1,543
products where 639 are, 1,527 products with a scalar where 231 are: 3,285 multiplications a
row, of which 1,085 are different ones. That step was half of a proof on one thread.

**The fold of the generators.** The opening proof halves its list of generators eleven times:
each point of the upper half times the round's challenge, plus the point below it. That is
2,047 multiplications of a point by a scalar, each done by itself and in constant time, though
the points and the challenge are public. The curve library has a multiplication of many points
by one scalar for just this (`batch_mul_same_scalar_vartime`); the published prover does not
call it yet.

Measured on one proof of one action, on an Apple M6, as a program of the computer itself
(the middle of nine proofs):

| threads | as published | with the two changes |
|---------|--------------|----------------------|
| 1       | 1,283 ms     | 723 ms               |
| 4       | 438 ms       | 286 ms               |
| 6       | 343 ms       | 234 ms               |

The gates' step alone went from 579 ms to 181 ms on one thread, the fold from 145 ms to 49 ms.

## What

- `src/poly/evaluator/program.rs` (new): a tree written down as a list of steps in which every
  different part stands once, and the run of that list over the rows, 64 rows at a time, in
  pieces that the threads take as they come free.
- `src/poly/evaluator.rs`: `Evaluator::evaluate` runs that list. The published walk of the
  tree is kept under the name `evaluate_as_published`, for the tests only, with the tests that
  hold the two to each other.
- `src/poly/commitment/prover.rs`: `parallel_generator_collapse` multiplies the upper half by
  the challenge with `batch_mul_same_scalar_vartime`, and its test holds the points to the
  published line.
- `Cargo.toml`: `pasta_curves` 0.6.1 at least (the first with that multiplication), and a
  feature `glv` that turns the curve library's on, as 0.4.2 has it, for this crate's own tests.
  In the workspace the wallet's crates turn it on. `Cargo.lock`: `pasta_curves` 0.6.1.
- `LICENSE-MIT`, `LICENSE-APACHE`, `COPYING.md`: from the library's repository at the commit
  0.4.1 was published from (the published crate names the licenses and leaves the texts out).

Nothing else differs. The verifier, the keys, the circuit's layout and every other step of the
prover are the published code, line for line.

## What it answers

The same proof. A step of the list is the same additions and multiplications of the same field
elements the walk of the tree does, each done once, and a field element has one form whichever
way it was reached. The folded generators are the same points. So with the same random numbers
the prover writes the same bytes as the published one, and a node that checks proofs cannot
tell which made one.

The fold uses a multiplication that is not constant in time. What it multiplies is public: the
generators are the parameters everyone has, and the challenge is a value of the transcript,
which the proof itself gives away. No step that touches a witness was changed.

## How it is checked

From this folder:

    cargo test --release --features glv

which runs every test of the crate, the published ones and three that are new:

- `each_part_once_gives_what_the_walk_gives`: trees made by chance (sums, products, squares,
  products with a scalar, with one and with minus one, terms folded with a base, the same part
  standing many times) over polynomials of 8 to 512 rows, in all three bases: the list of steps
  and the published walk give the same polynomial, value for value.
- `a_part_named_again_is_no_new_step`: how many steps a tree comes to.
- `generators_fold_to_the_published_points`: lists of 2 to 2,048 generators, six challenges:
  the same points as the published line.

And from the repository, with the wallet's own crates:

    testing/tests.sh -p dahba-shielded a_proof_is_the_published

proves a bundle of one action and one of two from fixed random numbers, and holds each proof to
the fingerprint of the proof the published 0.4.1 made from the same numbers, recorded before
this copy was taken. Every other test of the repository that makes a proof has it checked by
the node's code, which is the published verifier.

`testing/tests.sh` runs both with the rest of the tests (`testing/vendored.sh`).

## Taking a newer version

Copy the new version over this folder. Keep `src/poly/evaluator/program.rs`, give
`Evaluator::evaluate` its two lines again and the published body its name
`evaluate_as_published` under `#[cfg(test)]` (with `get_chunk_params` and the import of
`multicore`), keep the tests at the end of `src/poly/evaluator.rs`, and make the change to
`parallel_generator_collapse` with its test. Where a newer version folds the generators with
the curve's own multiplication itself, that change falls away. Run the commands above: the
fingerprints in `shielded/src/tests.rs` hold as long as the prover draws its random numbers in
the same order, and where a newer version does not, they are recorded anew from the published
crate before its copy is changed.
