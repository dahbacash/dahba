# Reviewing Dahba

For auditors and anyone who reads the code to judge it. Where Dahba's own code is, what it
rests on, which rules changed at which block, and how to check each claim yourself.
[`DESIGN.md`](../DESIGN.md) is the full description; this is the map.

## What is whose

Dahba is a fork of `kaspanet/rusty-kaspa` at v2.1.0. This repository's history goes on from
Kaspa's own commit of that release, so one command shows everything Dahba changed or added:

```
git diff 01b532e8 HEAD --stat
```

| Part | From | Reviewed elsewhere |
|---|---|---|
| Node, GHOSTDAG consensus, pruning, peers, API | rusty-kaspa 2.1.0 | Kaspa's own network runs it |
| Private funds: notes, proofs, the circuit | `orchard` 0.16.0, `halo2_gadgets` 0.6.0, `halo2_proofs` 0.4.1 | Zcash's audits of those crates |
| Hash-based signature of public addresses | `slh-dsa` 0.2.0 (SLH-DSA-SHA2-128s, NIST FIPS 205) | RustCrypto |
| Lattice signature kept beside it | `ml-dsa` (ML-DSA-44, NIST FIPS 204) | RustCrypto |
| Tor in the node | `arti-client` 0.48.0 | the Tor Project |
| Last step of the proof of work | `blake3` | |

No new cryptography is made here. What is Dahba's own, and has had **no outside review yet**,
is the code that joins those parts:

| What | Where | In `DESIGN.md` |
|---|---|---|
| The shielded pool inside the UTXO set of a block DAG: double spends across parallel blocks, reorgs, pruning | `shielded/`, `consensus/core/src/shielded.rs`, `consensus/src/pipeline/virtual_processor/shielded.rs` | "Optional privacy", "The pool lives in the UTXO set", "Rules" |
| Block rewards as notes that every node makes from public data, with no proof | the same files, `reward_note_seeds` | "Private mining" |
| Rewards added up and paid at set blocks | `OwedRewards` in `consensus/core/src/shielded.rs`, `consensus/src/processes/coinbase.rs` | "Rewards are added up" |
| The reward schedule and the supply bound | `consensus/src/processes/coinbase.rs`, `consensus/core/src/config/constants.rs` | "Supply" |
| The proof of work's last step | `consensus/pow/`, `crypto/hashes/src/pow_hashers.rs` | "Mining" |
| Public addresses: a script that asks for a Schnorr and an SLH-DSA signature | `crypto/txscript/src/quantum.rs`, `crypto/txscript/src/opcodes/` | "Quantum computers" |
| The first blocks named by the node; the block a joining node's proof must lead through | `consensus/core/src/config/launch_chain.rs`, `consensus/core/src/config/params.rs` | "The first blocks are fixed", "Joining after the first blocks are gone" |
| Fixed points: one key says which chain is final | `consensus/core/src/fixed_point.rs` | "Fixed points" |
| Tokens with a private side | `shielded/`, `wallet/dahba/src/market.rs` | "Tokens with a private side" |
| The wallet engine | `wallet/dahba/` | "Wallet and desktop app" |
| Seed phrases and keys | `wallet/dahba/src/keys.rs` | |

What is known to be weak or missing is written down too: "Not done yet" and "Quantum
computers" in `DESIGN.md`. Two things a reviewer should know before anything else:

- **Fixed points are a trusted key.** While `fixed_point_key` is in the network's
  parameters, its holder decides which chain nodes follow, within the finality depth. It
  cannot make an invalid block valid or pay anybody more. `DESIGN.md` says how it is ended.
- **Private funds rest on elliptic curves**, as Zcash's do. Public addresses and mining do
  not.

## Mainnet's parameters

| | |
|---|---|
| First block | `546ff66bb750b4b39fafe216a061f5ba98f136fac595d708436a18974000d11e` |
| Blocks | ten a second |
| Peers port | 26111 (Testnet 26211) |
| Seed | `seed.dahba.cash` (Testnet `testnet-seed.dahba.cash`) |
| Address word | `dahba1`, then `q` for public and `z` for private (Testnet `dahbatest1`) |
| Decimals | 8 |
| Most coins there can be | 21,000,000,000 |

All of it is `MAINNET_PARAMS` in `consensus/core/src/config/params.rs` and `GENESIS` in
`consensus/core/src/config/genesis.rs`.

## Rules that changed at a set block

A node of a build from before such a block is on a chain of its own from there.

| From DAA score | What | Parameter |
|---|---|---|
| the first block | A block carries no text after its reward script | `untagged_blocks_activation` |
| the first block | Rewards are paid to private addresses only | `public_rewards` (off) |
| 1,270,000 | Tokens with a private side | `token_pools_activation` |
| 2,060,000 | The lower reward: 1.79 coins a block, a thirtieth less every year | `lower_reward_activation` |
| 3,000,000 | Block levels counted from 250, so that a joining node's proof is short | `more_levels_activation` |
| 5,500,000 | Rewards added up and paid every 6,000 blocks | `pooled_rewards_activation` |

## Checking the supply

Every coin comes from a block reward; the first block pays nobody. Amounts of rewards are
public even though their owners are not, and the private pool's balance is an entry of the
UTXO set, so a node can add the supply up:

- A node's `getCoinSupply` call, or the explorer's figure
  (`https://explorer.dahba.cash/api/supply/circulating`). The explorer's code is public too:
  https://github.com/dahbacash/dahba-explorer (`server/src/schedule.js` holds the same reward table).
- The schedule itself: `consensus/src/processes/coinbase.rs` and its tests. "Supply" in
  `DESIGN.md` has the table and says exactly how far under 21 billion it ends.
- `cargo test --release -p kaspa-testing-integration wallet_` mines on a network that pays
  private addresses only and counts the supply against what the chain shows.

## Running the tests

Rust 1.92 or newer, `protoc`. Always `--release`: making a proof takes minutes without it.

```
cargo test --release --workspace --exclude dahba-app --lib --bins --tests
cargo test --release -p dahba-shielded
cargo test --release -p kaspa-testing-integration
cd miner && cargo test --release -p kaspa-miner
```

"Building and testing" in `DESIGN.md` says what each group covers.

## Libraries with known faults

`cargo audit` reads `Cargo.lock` against the RustSec list. `python3 .github/library-check.py`
runs it and fails on any fault that is not listed in that file with a reason. The reasons are
in `DESIGN.md`, "Libraries with known faults".

## What is not in this repository

How the project's own servers are run, and the steps and keys of a release. Nothing a node,
a wallet or a miner runs is left out.

## Telling us

A fault that could cost somebody coins: privately, see [`SECURITY.md`](../SECURITY.md).
Anything else: an issue on GitHub.
