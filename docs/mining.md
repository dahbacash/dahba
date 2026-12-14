# Mining Dahba

For miners, for people who run rigs, and for anyone who writes mining software. The miner kit
and its steps are at https://dahba.cash/mining; this is what stands behind them.

## At a glance

| | |
|---|---|
| Proof of work | Dahba's own: Kaspa's kHeavyHash with BLAKE3 as its last step |
| Mined with | graphics cards (OpenCL), and processors |
| Kaspa ASICs | cannot mine it |
| Blocks | about ten a second, in a block DAG |
| Difficulty | follows the hash power within about an hour |
| Reward | 1.79487291 DAH a block, a thirtieth less once a year. The schedule: [`DESIGN.md`](../DESIGN.md#supply) |
| Paid | every 6,000 blocks (about ten minutes), one coin for each address named |
| Paid to | a private address of the miner's wallet. The chain does not show who mined a block. |
| Dev fee, founder share | none |
| Pool | none needed. A rig runs its own node. |
| The network now | `https://explorer.dahba.cash/api/summary`: difficulty, hash rate, reward |

## The algorithm

1. The block header, with the nonce, is hashed with cSHAKE256, as in Kaspa.
2. The result is multiplied by a 64 by 64 matrix made from the header, as in Kaspa.
3. The product is hashed with BLAKE3, keyed with the text `DahbaHeavyHash` filled up with
   zeroes to 32 bytes. Kaspa uses a second cSHAKE256 here.

A block is found when that last hash, read as a number, is at or under the block's target.

In the code: `consensus/pow/src/matrix.rs` (`Matrix::heavy_hash`) and
`crypto/hashes/src/pow_hashers.rs` (`DahbaHeavyHash`). The test `test_heavy_hash` in
`consensus/pow/src/matrix.rs` holds a fixed input and its answer. A miner that gives the same
answer for that input has the algorithm right. `miner/` carries the same test, and the OpenCL
kernel is `miner/plugins/opencl/resources/dahba-opencl.cl`.

## The mining key

A miner does not need the wallet's seed phrase and should never have it. It needs the
wallet's **mining key**: a text that starts with `dahbamine1` (Testnet: `dahbaminetest1`),
shown in the Dahba app under Settings.

- The key makes private addresses of the wallet. A miner names one in the blocks it finds and
  moves on to a new one every hour.
- The key cannot spend. Whoever has it can see what the wallet receives.
- On Mainnet the bridge takes a mining key and nothing else. A plain address would be in
  every block the miner finds, and all its blocks could be told to be one miner's.

## How rewards are paid

- A block's reward is its subsidy and the fees of its transactions.
- Rewards are added up on the chain, by address, and paid every 6,000 blocks. A reward
  reaches its miner about ten minutes after the block at most. So a wallet shows nothing for
  the first minutes of mining, and then one coin for each payout.
- A reward is a private coin from the moment it is paid. The chain shows that a block was
  found, when, and what it paid. It does not show whose it is.
- To send to an exchange, pay the exchange's address from the wallet, as any payment.

The rules are in `DESIGN.md`: "Private mining" and "Rewards are added up".

## The software

| | |
|---|---|
| The Dahba app | wallet, node and miner in one window. Start mining is one button. https://dahba.cash/download |
| The miner kit | for rigs: `stratum-bridge` and `dahba-miner`, for Windows x64 and Linux x64. https://dahba.cash/mining |
| From the code | below |

```
cargo build --release --bin stratum-bridge      # the bridge, with a node inside it
cd miner && cargo build --release               # the miner, a workspace of its own
```

```
target/release/stratum-bridge
miner/target/release/dahba-miner --opencl-enable -a dahbamine1... -s 127.0.0.1:5555
```

- **The bridge** (`bridge/`) is a Dahba node with a mining port. It fetches the chain, keeps
  it, and hands out work. It reaches the network through Tor unless started with `--no-tor`.
  Its settings are in `config.yaml` in the folder it is started in (the kit has one), and
  `stratum-bridge --help` lists every option.
- **The miner** (`miner/`) runs the cards and takes its work from the bridge. Every nonce a
  card reports is checked on the processor before it is sent. `miner/README.md` says what was
  changed from the Kaspa miner it comes from.
- One bridge serves many rigs: give it `stratum_port: ":5555"` and point each rig's miner at
  it. The mining key travels to the bridge as plain text, so keep that port inside your own
  network.
- One app or one bridge hands the network at most 20 blocks a second.

## For writers of mining software

**Stratum.** The bridge speaks the stratum of Kaspa's bridge (`mining.subscribe`,
`mining.authorize`, `mining.notify`, `mining.set_difficulty`, `mining.submit`), with these
differences:

- The name a miner signs in with is a mining key. On Mainnet anything else is refused at
  `mining.authorize` with error 24.
- The bridge sends no extra nonce. The miner picks the whole 64-bit nonce, and should start
  each job at a random one: a start anyone can work out would mark a miner's blocks.
- The bridge never asks for a share harder than a block.
- Look for new work after every find. Work changes with every block of the network, ten times
  a second.

**Straight from a node.** `getBlockTemplate` and `submitBlock` are Kaspa's calls. The pay
address is a private address (an `Address` of version `Shielded`), which is what a mining key
makes. A public address is refused. A block carries no text after its reward script: the node
writes none and drops what is asked for.

**A pool.** Nothing in this repository is a pool: the bridge pays nobody, each miner's blocks
name that miner's own wallet. A pool would name addresses of its own wallet in its blocks and
pay its miners from that wallet. Rewards are private coins, and a payment spends at most
eleven coins at once, so a pool's wallet has to combine what it receives; with rewards paid
every 6,000 blocks that is one coin a payout for each address it names.

## Staying on the network

The network changes its rules at set blocks now and then. A node or miner that was not
updated in time is on a chain of its own from that block, and what it mines there is worth
nothing. The app updates itself. For a rig, take the newest kit from https://dahba.cash/mining
when one is out. Every release is posted at https://github.com/dahbacash/dahba/releases, and
one that changes the rules names the block it changes them at: watch the repository there
(Watch, Custom, Releases) to be told by mail. The rule changes so far and their blocks are
listed in [`review.md`](review.md).

## Questions

contact@dahba.cash, or the Discord linked from https://dahba.cash.
