<p align="center"><img src="assets/dahba-logo.svg" width="96" alt="Dahba"></p>

# Dahba (DAH)

A proof-of-work coin: Kaspa's fast block DAG, with Zcash's optional privacy.

- **Fast.** Ten blocks a second on the GHOSTDAG protocol, from the Kaspa node this is built on.
- **Private when you want it.** Every wallet has a public balance and a private one. Private payments hide sender, receiver and amount, using Zcash's Orchard shielded pool.
- **Private mining.** A block's reward is paid into the private balance, at an address that is named once. The chain shows that a block was found and what it paid, not who mined it. A node can reach its peers through Tor, which is built in (`--tor`), so that they do not see its address either.
- **Proof of work, no pre-sale.** The first block pays nobody, no coin was sold before launch, and the rules give no founder or development share. Every coin comes from a block reward. Its own mining algorithm (Kaspa's with the last step swapped), so machines built for Kaspa cannot mine it.
- **21 billion coins**, all of them mined. The reward schedule is in [`DESIGN.md`](DESIGN.md#supply).

Mainnet has been running since December 5, 2026. There is a Testnet beside it, with coins that are worth nothing.

| | |
|---|---|
| Apps (Mac, Windows, browser, Chrome extension) | https://dahba.cash/download |
| Block explorer | https://explorer.dahba.cash (its code: https://github.com/dahbacash/dahba-explorer) |
| Nodes online | https://dahba.cash/nodes |
| Run a node (guide, and the node for Linux) | https://dahba.cash/run-a-node |
| Mine (the miner kit for Windows and Linux) | https://dahba.cash/mining |
| White paper | https://dahba.cash/whitepaper |
| Testnet coins | https://dahba.cash/faucet |

| For | Read |
|---|---|
| Miners, and writers of mining software | [`docs/mining.md`](docs/mining.md) |
| Exchanges: deposits, withdrawals, the signing tool | [`docs/exchanges.md`](docs/exchanges.md) |
| Auditors and reviewers | [`docs/review.md`](docs/review.md) |
| Reporting a security fault | [`SECURITY.md`](SECURITY.md) |

## What is in here

| Path | What |
|---|---|
| `kaspad/` | The node, built as `dahbad` |
| `shielded/` | Private transaction rules, on the `orchard` crate |
| `consensus/` | Consensus, including the shielded pool |
| `wallet/dahba/` | The wallet engine: one seed phrase, public and private funds |
| `app/` | The desktop app (node, wallet and miner in one window), the wallet for browsers and the Chrome extension |
| `bridge/`, `miner/` | The pool bridge and the miner |
| `signer/` | `dahba-signer`: addresses by number and offline signing, for exchanges |
| `keeper/` | The keeper of the dollar token and of the market that trades coins for it |
| `placer/` | Runs beside a node and writes what lets a new wallet start where the chain is |
| `reader/` | Follows the markets of launched tokens: lists, trades, chart bars |
| `docs/` | Guides for miners, exchanges and reviewers. The files about Kaspa's own networks are Kaspa's. |
| `DESIGN.md` | How it works, what is done, what is not |

Crates keep Kaspa's names (`kaspa-*`) so that upstream improvements keep merging cleanly.

## Building

Rust 1.92 or newer (from rustup), plus `protoc`. For the app also Node.js and `pnpm`.

```
cargo build --release --bin dahbad               # the node
cargo build --release --bin stratum-bridge       # the mining bridge (a node with a mining port)
cargo build --release -p dahba-signer            # the signing tool for exchanges
cd miner && cargo build --release                # the miner
cd app && pnpm install && pnpm tauri build       # the desktop app
```

## Running a node

The desktop app runs a node by itself. To run one without the app:

```
target/release/dahbad --utxoindex
```

It finds the network through `seed.dahba.cash`, fetches the chain and follows it. Its data goes to `~/.dahba` (`--appdir` puts it elsewhere). `--testnet` runs it on Testnet. `dahbad --help` lists every option.

- **Reach peers through Tor:** add `--tor`. Peers then do not see the node's address. Such a node connects out and takes no connections.
- **Take connections from others (a public node):** the node has to be reachable on port 26111 (Testnet: 26211). Open that port and name the address others reach it at: `--externalip=<address>`. A network needs nodes that take connections: every new node finds the network through them.
- **Serve wallets:** `--rpclisten-borsh=0.0.0.0:27110`. On a port that anybody can reach, also `--hidepeers` (the node then tells no caller who its peers are); `--nominingrpc` if nobody should mine through it; never `--unsaferpc`.
- **Keep every block:** `--archival`. Without it a node drops old blocks, as a Kaspa node does.

## Tests

Tests that create zero-knowledge proofs need `--release`:

```
cargo test --release -p dahba-shielded -p dahba-app
cargo test --release -p kaspa-testing-integration
```

More in `DESIGN.md`, "Building and testing".

## Credits and licence

Dahba is a fork of [rusty-kaspa](https://github.com/kaspanet/rusty-kaspa) by the Kaspa developers (ISC licence, see `LICENSE`), and uses the [orchard](https://github.com/zcash/orchard) crate by the Zcash developers (MIT or Apache 2.0). Kaspa's original README is kept at `docs/kaspa-README.md`.
