# Design

Name: **Dahba**, ticker **DAH**.

A proof-of-work layer 1 that takes its speed and security model from Kaspa and its
optional privacy from Zcash, and keeps Kaspa's path to smart contracts.

## What is reused, and from where

| Piece | Source | Licence | Status here |
|---|---|---|---|
| Node, GHOSTDAG consensus, pruning, p2p, RPC, wallet | `kaspanet/rusty-kaspa` v2.1.0 | ISC | forked |
| Shielded pool (private notes, zero-knowledge proofs) | `orchard` crate 0.16 (Zcash's shielded pool, Halo 2, no trusted setup), set to its newest pool version, Ironwood v3 | MIT / Apache-2.0 | in consensus, tested through real blocks |
| Quantum-safe signature of public addresses | `slh-dsa` crate 0.2.0 (RustCrypto): SLH-DSA-SHA2-128s, the hash-based signature standardized as NIST FIPS 205 | MIT / Apache-2.0 | in consensus (`OpCheckSigSlhDsa`), tested through real blocks |
| A second quantum-safe signature, kept beside it | `ml-dsa` crate 0.1.2 (RustCrypto): ML-DSA-44, the lattice signature standardized as NIST FIPS 204 | MIT / Apache-2.0 | in consensus (`OpCheckSigMlDsa`), tested through real blocks |
| Smart contracts | Kaspa "Toccata" features already in v2.1.0: covenants, the `OpZkPrecompile` opcode (Groth16 proofs; RISC Zero's are refused, see "Smart contracts"), sequencing commitments with lanes (KIP-16, 17, 20, 21) | ISC | inherited; tokens and their markets run on them, see "Tokens with a private side" |

Nothing cryptographic is invented here. The new engineering is the glue between
the shielded pool and a block DAG, described below.

## Optional privacy

Two kinds of funds, like Zcash:

- **Transparent**: ordinary Kaspa UTXOs and addresses. Public.
- **Shielded**: Orchard notes. Sender, receiver and amount are hidden.

A **shielded transaction** is an ordinary transaction on a reserved subnetwork
(`SUBNETWORK_ID_SHIELDED`) whose payload is one Orchard bundle in a fixed byte
layout (`consensus/core/src/shielded.rs`). No wire, database or RPC format
changed: the payload field already travels everywhere. The bundle's value balance
is the net amount leaving the pool. It counts as an input when positive and as an
output when negative, so one transaction can shield, unshield, or move funds
fully inside the pool. A fully private transaction has no transparent inputs at
all; its fee comes out of the pool.

The bundle's signatures cover the whole transaction except what authorizes it
(`shielded_sighash`), and the transparent signatures cover the payload, so
neither half can be lifted onto another transaction.

Privacy is optional for payments. It is not optional for mining: every block
reward is born in the shielded pool (see "Private mining").

## The pool lives in the UTXO set

This is the one real design decision. The pool's state is stored as UTXO entries
that no transaction can create or spend (script version `0xffff`, which no
output and no miner's payout script may use):

| Record | Key | Meaning |
|---|---|---|
| Nullifier | hash of the nullifier | this note is spent |
| Anchor | hash of a tree root | spends may be proven against this root |
| Tip | hash of its own contents | tree frontier and pool balance; exactly one exists |

A transaction that names a record as an input is refused, in a block and at a
node's door alike, and at the door that is settled before the transaction is
weighed: the nullifier and anchor records hold no coins, and the storage mass of
a transaction divides by the coins of its inputs (`calc_storage_mass` answers
"incomputable" for an input without coins, whoever asks).

Kaspa already knows how to do everything hard with UTXO entries, so the pool gets
all of it without new machinery:

- **Parallel blocks and reorgs.** Records sit in each chain block's UTXO diff.
  Reverting or merging a branch moves them like any coin.
- **Header commitment.** They are part of the `utxo_commitment` every header
  carries, so pool state is bound into proof of work.
- **Pruning and sync.** A node that syncs from a pruning point downloads them
  inside the UTXO set it already verifies against the header, and recovers the
  tip from that set (tested with two real nodes).
- **Supply audit.** The tip record's amount is the pool balance, so the sum of
  all UTXO amounts still equals every coin in existence.

The only addition beside the UTXO set is a small per-block store that says which
tip record belongs to which block (`shielded_tips`), and one field on the
virtual state.

## Rules

1. **Stateless** (`dahba_shielded::check_in_isolation`, on every node for
   every transaction once): the payload is a well-formed bundle of this chain's
   pool version, and its proof and signatures are valid for this transaction.
   The proofs of one block are verified together.
2. **Per block body**: no nullifier appears twice in one block. Like the
   double-spend check, this keeps a block's transactions independent so they can
   be validated in parallel.
3. **Against the UTXO view** (`check_in_utxo_context`): the anchor has a record
   (or is the empty tree's root) and no nullifier has one. Two parallel blocks
   that spend the same note are resolved exactly like a UTXO spent twice: first
   in GHOSTDAG order wins.
4. **Through the pool, in order** (`PoolHead::apply`): the balance never goes
   below zero, whatever the proofs say, and the tree is not full. A flaw in the
   shielded maths can therefore never mint more than was shielded. The mempool
   and the block builder run the same pass, so a transaction the pool refuses
   is neither kept nor mined.
5. **Per chain block**: if its mergeset moved the pool, the tip record is
   replaced; otherwise the records are left alone. The new root becomes an
   anchor if the mergeset had a shielded transaction, and otherwise once every
   100 of blue score (ten seconds of blocks, `REWARD_ANCHOR_INTERVAL`). Block
   rewards move the pool with every chain block, and an anchor record for each
   would add up to 315 million records a year to the UTXO set for nothing. A spend
   can use any anchor; wallets should pick one a few seconds deep. Where
   rewards are added up (see "Rewards are added up") they enter the pool at the
   block after a payout and at no other, which is seldom the block that reaches
   the interval. So there the block that reaches it makes the root an anchor
   whether or not its own mergeset moved the pool, if the root is not one yet
   (`seal_shielded`), and the wallet's own count of anchors says the same
   (`State::apply_block`). Without that a payout could not be spent before
   somebody's shielded transaction came by.
6. **Mempool**: a nullifier is tracked like a spent outpoint, so re-spending a
   note is an ordinary double spend, replace-by-fee included.

## Private mining

On a public chain every block names the address its reward goes to, so anyone
can list a miner's blocks, its balance, and what it does with its coins. Here a
block names a shielded address, and the reward is a note in the pool from the
moment it exists.

How it works:

1. **The block names a shielded address.** The miner's payout script in the
   coinbase payload has script version `0xfffe` and holds the 43 raw bytes of
   an Orchard address (`SHIELDED_REWARD_SPK_VERSION`). A block naming anything
   else is refused (`CoinbaseManager::check_miner_script`, checked with the
   block body and before a template is built). Only coinbase outputs may carry
   that version.
2. **Rewards are paid as Kaspa pays them.** The coinbase transaction of a chain
   block has one output per blue block it merged, carrying that block's script
   and its subsidy plus fees. Nothing about amounts or the coinbase transaction
   changed. (From DAA score 5,500,000 the rewards are added up first and paid
   at set blocks: "Rewards are added up" below. What a coinbase output becomes
   is the same.)
3. **The output becomes a note, not a UTXO.** When the next chain block accepts
   that coinbase transaction, each output with the reward version is turned
   into an Orchard note: the receiver is the address in the script, the value
   is the output's, and the note's remaining parts (`rho`, random seed) are
   hashes of the coinbase transaction id and the output index
   (`reward_note_seeds`). Every node computes the same note commitment and
   appends it to the tree; the pool balance grows by the value. There is no
   proof and no ciphertext, because nothing about the note is secret.
4. **Spending it is an ordinary shielded spend.** The owner proves the spend
   like any other, which reveals a nullifier nobody can link to the reward.

What the chain shows of a reward: that a block was found and when, the amount
(set by the reward schedule and the fees), and an address. What it does not
show: who owns the address, whether the blocks of one hour and those of the
next were found by the same miner (a miner moves on to a new address every
hour, any of the 2^88 its wallet has), and where the coins go afterwards. The supply stays checkable: amounts are
public and the pool balance is a UTXO entry.

Nothing else in a block points to its miner either:

- **No tag.** Kaspa lets a block carry text after its reward script, where
  its node wrote its version and pool software its own name and the pool's,
  so every block said which software found it and a pool's blocks could be
  picked out. Here a block carries none (`Params::untagged_blocks_activation`,
  checked with the block body and before a template is built). The node writes
  none and drops any a miner asks for. The rule holds from the first block on
  every network.
- **Nonces from random starts.** The nonce is in the block, so a start anyone
  can work out would mark a miner's blocks. Every miner Dahba ships starts at
  random: the app for every block, the bridge's processor miner for every
  template, `dahba-miner` for every job on the processor and for every run on
  the card. Kaspa's bridge gave every miner that connected the next number of
  a counter to put at the front of all its nonces, so one miner's blocks
  shared a number; Dahba's bridge gives none (the miner then picks the whole
  nonce).

What it does not hide:

- **The network address** a block is first announced from, unless the node
  reaches its peers through Tor (see "Hiding the network address").
- **Coins leaving the pool.** A payment to a public address shows its amount
  and time, as in Zcash. With few users, an exit is easy to guess to be a
  miner's.
- **A lone miner.** If one group mines alone, every reward is theirs whatever
  the chain shows.
- **Other software.** A miner that runs software of its own can still mark its
  own blocks, in the way it picks nonces for instance. That shows its blocks,
  not anyone else's.
- **Two finds on one template.** A miner that finds a second block before its
  next template arrives sends two blocks with the same parents, time and
  address. Those can be told to be one miner's. Templates change with every
  block on the network, ten a second, so this ties together the few blocks one
  miner finds within the same tenth of a second, not its blocks in general.
  Refusing the second find would lose the miner that block.

Where this differs from Zcash: its shielded coinbase (ZIP 213) also reveals
receiver and amount, but carries a proven bundle in the coinbase transaction.
Here a block's reward is paid by a later block of another miner, ten times a
second, and a proof takes most of a second, so the note is made by consensus
from public data instead. The `rho` of such a note is 254 bits of a hash where
Zcash uses the nullifier of a spent note; a chain accepts a coinbase transaction
once and its id commits to the block's blue score, so no two rewards of a chain
share one. This is the one place where a note enters the pool without Zcash's
own construction, and like the rest of the join it has had no outside review.

What it costs:

- **Every mined block was its own piece** before rewards were added up, and
  still is for a miner that names a new address in every block. Unlinkable
  blocks mean separate notes, and a transaction can spend eleven notes (what
  fits in a block). A
  wallet that mines has to combine pieces to send more at once. Proving costs
  0.34 seconds per reward on an Apple M2 Max (`reward_spend_cost` in
  `dahba-shielded` prints it): a miner with 1% of the network needs about 50
  minutes of it a day, and the one minute of the launch phase is 600 rewards,
  about three and a half minutes of one such machine to combine in full. Only what is
  spent has to be combined. Any cheaper way to combine would show which
  blocks belong together.
- **Node work.** A note commitment takes a node 0.6 ms, ten times a second.
- **Tree room.** Rewards use ten of the tree's leaves a second, 7% of it a
  year.

For miners:

- A wallet gives out a **mining key** (`dahbamine1...`, in the app under
  Settings). A miner holding it names an address of the wallet in its blocks
  and moves on to a new one every hour (`REWARD_ADDRESS_KEPT`). The key can see what the wallet receives and cannot spend. The pool
  bridge takes it wherever it takes an address, keeps it in memory only, and
  shows the wallet's first address in its logs and statistics instead.
- On the main network the bridge takes nothing else: a miner that signs in
  with an address is told to use its mining key and gets no work, because the
  address would be named in every block it finds and all its blocks could be
  told to be by one miner. The test networks also take a plain private address
  (`dahbatest1z...`, `dahbadev1z...`).
- The node's mining RPC and addresses in RPC answers use the same text: a
  shielded address is an `Address` of version `Shielded`.

`Params::public_rewards` turns the old behaviour back on (a public script is
paid a UTXO). It is off on the main, test and development networks. It is on
for the simulation network and inside the consensus test harness, because the
tests inherited from Kaspa mine to public scripts.

### Rewards are added up

Paid block by block, a miner with a large part of the blocks holds a quarter of
a million coins after a day. Each is a note with a path of its own in the
wallet, a transaction spends eleven, and a wallet that mines for weeks grows
past what a computer holds in memory. So from DAA score 5,500,000
(`Params::pooled_rewards_activation`) a block's reward is not paid by the block
that merges it:

1. **A list in the UTXO set.** A chain block works out what each block it
   merges is owed exactly as before (subsidy and fees to the script the block
   named, a block outside the DAA window its fees alone, red blocks to the
   merging miner). It adds the amounts to a list, by script, in the order the
   scripts first came (`OwedRewards`, `seal_owed_rewards`). The list is one
   record of the UTXO set, so the UTXO commitment, a reorg, pruning and a node
   that joins through the proof all carry it with what was there. Like the tip
   of a token's pool it is keyed by its own contents and found through four
   pointer records: two entries at one outpoint are told apart by their DAA
   score alone, which two chains can share.
2. **Paid at set blocks.** The chain block that reaches a multiple of 6,000 in
   blue score (`Params::reward_payout_interval`, ten minutes of blocks) pays
   the list as its selected parent left it: one coinbase output a script, in
   the order of the list. Every other block's coinbase transaction has no
   outputs. An output becomes a note when the next chain block accepts it, as
   before, so wallets, the explorer and what a node tells a wallet are as they
   were.
3. **Nothing depends on who mines the block.** A block template is handed to
   any miner, so the state a block leaves cannot name its own miner. The
   reward of the red blocks a block merges is therefore kept on the list under
   no script, and the next chain block, which has its selected parent's
   coinbase payload, puts it under that miner's.
4. **The list holds 32 scripts** (`REWARD_SCRIPTS_AT_MOST`). A full one pays
   the scripts owed the least at once and keeps the 16 owed the most
   (`OwedRewards::take_payout`). A miner that names a new address in every
   block is thus paid block by block, as every miner was, and does not bring
   the payout of the others forward. The bound is for storage: every chain
   block that adds to the list writes its record anew, and a node keeps what
   every block wrote for as long as it keeps blocks. At 32 scripts the record
   is under two thousand bytes, about what the pool's tip record took in
   every block when every block paid into the pool.
5. **The supply is exact.** Nothing is drawn by lot and nothing is lost: at
   any block the coins paid, the list and what the next block must pay add up
   to what the blocks earned. A reward reaches its miner ten minutes later at
   most.

What a miner gives up: one address named for an hour says that the blocks of
that hour are one miner's, and the payout shows what they earned together. An
address is named once and for nothing else, so nothing ties the hours to one
another or to a wallet. A new address in every block still works and is still
one coin a block.

A node of the rules before does not follow the first block that pays nothing.
Its chain stops under the switch or goes on with blocks that pay one by one,
and it is told from a chain of the present rules by its UTXO set holding no
list (`left_behind` in `other_rules.rs`): the node deletes it at its next start
and fetches the network's.

Rejected: a lottery (one block in so many paid so many times over), because a
miner that publishes only its winning blocks inflates the supply if the draw
is the block's own hash, a draw by a later block gives a miner with most of
the blocks an edge, and pay by lot is hard on a small miner. A balance kept
for every address for ever, because the state has no bound. Paying rewards to
public scripts, because it gives up private mining.

## Hiding the network address

Whoever a node connects to sees the address it connects from, and sees it
announce the blocks it mined, and the transactions sent from it, before anyone
else does. A node started with `--tor` shows its peers a Tor relay's address
instead.

- **Tor is inside the node.** It is Arti, the Tor Project's own library, so
  nothing has to be installed. Its files are under the node's data folder.
  `--proxy=IP[:PORT]` uses a SOCKS5 proxy instead, such as a Tor that already
  runs on the machine.
- **A hidden node shows no address.** To a peer on the open internet Tor
  carries the connection and lets it out through one of its exits. The node
  opens no port to the outside, tells its peers no address of the machine and
  asks the router for nothing. Its own machine looks no
  name up either: the network's seed names are asked through Tor, where the
  relay the question leaves through does the lookup (`Outbound::lookup`).
  Through a plain proxy (`--proxy`) no seed name is asked, and peers come from
  `--addpeer` or `--connect` and from what those peers tell it. If Tor cannot
  be started the node stops rather than connect in the open.
- **Hidden nodes take connections through Tor.** A node with `--tor` runs a
  Tor onion service inside its own Tor (`--no-onion` turns it off). Whoever
  knows the service's key reaches the node through Tor, and neither side
  learns where the other is. What arrives is handed to a server of the node
  that listens on this machine alone, on a free port. The key is kept in
  Tor's files, so a node has the same onion name each time it starts. Only
  the network's port is answered, and at most 64 connections are carried at
  once before the node has looked at them.
- **Onion peers in the books.** Such a peer has no IP address. It is kept
  under an address that stands in for it: `fd87:d87e:eb43::/48` (the range
  Bitcoin used for the same) and the first ten bytes of its key
  (`kaspa_utils::onion`). The range is private by its number, so it is never
  anybody's address on the internet. The key is kept beside it, on disk too
  (`OnionKeys` in the node's database). Over the wire goes the key, never the
  stand-in: a node tells its own in its version message
  (`VersionMessage.onion`) and passes on the ones it knows in a list of their
  own (`AddressesMessage.onionList`). Both are added fields, so a node of an
  older version reads past them and the protocol version is the same. A peer
  can also be named by its onion name: `--addpeer=<56 letters>.onion`.
- **Who connects to onion peers.** A node behind Tor (or behind a proxy,
  which is taken to be a Tor) does. A node on the open internet keeps their
  keys to pass on and connects to none, so the always-on nodes are where
  hidden nodes learn of each other. The limits: a hidden node takes 8 peers
  through its service, gives at most half of its outgoing connections to
  onion peers (the rest stays for open nodes, which are many times faster),
  and keeps at most 1,024 onion peers in its book of 4,096. When that part is
  full a peer it never reached makes room: keys cost nothing to make up. Two
  hidden nodes that connect to each other at once keep one connection, the
  one made by the node with the lower id. A chain to fetch is left to an open
  node while one is connected, for up to a minute: through an onion service
  it comes several times slower.
- **Finding the network.** A node that is given no peer asks for the seed
  names in the code (`dns_seeders`; the main network's is `seed.dahba.cash`)
  when it starts and whenever it is short of peers, and connects to the
  addresses behind them on the network's port (26111). The addresses can
  change without a release; another name needs one. `--nodnsseed` turns it
  off, which the always-on nodes behind the name use so that they do not call
  themselves. Behind a hosting service's balancer every newcomer arrives from
  the balancer's private address, so the limit of two unfinished handshakes
  for one address does not apply to private addresses (the limit of 32 for
  all of them does).
- **Miners get it without asking.** The pool bridge starts its built-in node
  with `--tor` on the main network (`--no-tor` turns that off), and the app's
  node uses it on a public network. A node that hands out blocks to mine on a
  public network while connecting directly says so once in its log.

Measured from one Mac on a home connection, against the real Tor network
(`through_the_real_tor_network` in `kaspa-p2p-lib`, run by name): 3.6 seconds
to join Tor from nothing and open the first connection, then 0.17 seconds for
a question and its answer over an open connection (0.16 to 0.23) and 0.2
seconds to open another. The chain is built for five seconds of network delay
(`NETWORK_DELAY_BOUND`), so a block found behind Tor arrives well in time to be
paid. A whole network of nodes talking over Tor has not been measured.

Onion peers, tried on the test network on December 6, 2026 with three hidden
nodes on one computer, each with a Tor of its own, and the network's server: a node
has its onion name 3 to 9 seconds after it starts and is reached by it some 10
seconds later. A new node that was told nothing got the others' keys from the
server and connected to them. A node whose only peer was an onion peer fetched
the chain of 6,200 blocks through it in 47 seconds (18 from the server through
an exit) and had each new block about 1.5 seconds after that peer; with the
server connected as well, all three had a block within 50 ms of each other.
After a restart each node had the same name and found the others from its own
book. Not tried: many nodes, other machines, a day of ten blocks a second.

What it does not do:

- **Fewer paths.** About a third of Tor's exits carry connections to port
  26111 (Bitcoin's port is carried by two thirds), so a hidden node has fewer
  to choose from.
- **Someone has to be open at the start.** A new node finds the network
  through the seed name, which leads to nodes that show their address. Hidden
  nodes that know each other stay connected without them, and a node that
  kept its book finds them again, but a node with an empty book and no open
  node to ask finds nobody unless it is given an onion name.
- **An onion name is a lasting name.** It says nothing of where a node is,
  but it is the same from start to start, so a peer can tell that it met the
  same node again.
- **Tor has limits of its own.** It is blocked in some countries, and a
  watcher of both ends of a connection can still match them up.
- **The library can stop the program** when the Tor network declares its
  version too old to be safe, so a node that uses Tor has to be kept up to date.

A node that connects through a stand-in proxy is tested in
`hidden_node_tests`: it takes the chain through the proxy, opens no port,
sends and receives new blocks over that one connection, and cannot be
connected to.

### New blocks go whole

Passing a new block on used to take three messages: its hash, the peer's
request for it, the block. Through Tor one message takes about a quarter of a
second to cross, so a hidden miner's block reached the network most of a second
after it was made, and the network's blocks reached that miner as late.

Measured on the main network on December 10, 2026, when two miners made nearly
all blocks (one on its own node, one handing blocks in at a server): a block
was 0.6 to 1.0 s old when the servers had it (one in a hundred: 9 s), each
miner built on the other's blocks 1.1 to 1.3 s late, and the chain under the
newest block changed all the while: at half of the changes 8 blocks deep, at
one in ten over 80, at the worst 230 to 400 (20 to 40 seconds). No block was
lost by it (3 in 1,000 were left out), but what a wallet had just read was
another chain a moment later, and a payment could not be called final for most
of a minute.

Why: each miner builds on its own newest block, because that one stands for
more work than anything it has heard of from the other, which is a second old.
Two lines of blocks run side by side with nearly the same work, the heavier of
the two changes, and with each change the chain is the other line's back to
where they last met. A small model of the rule (blocks made at the measured
rate and heard at the measured delays) gives the same depths, and says the
depth goes with the square of the delay counted in blocks: with 0.25 s it is
26 blocks at the worst, and it is the same with twenty small miners as with
two large ones.

So from protocol version 13 a block crosses a link in one message
(`RelayBlockMessage`, `protocol/flows/src/flowcontext/whole_blocks.rs`):

- A block the node made itself goes whole to every peer that knows the message.
- A block passed on goes whole to the peers that asked for it
  (`WholeBlocksMessage`). A node asks two of its peers, and another when one
  of them leaves; the rest tell it of blocks by hash as before. A block of the
  main network is about 3 kB, mostly the parents its header names, so each
  such peer costs 30 kB a second.
- A block over 32 kB is told of by hash to everybody.
- With a peer of version 12 nothing changes.

`slow_link_tests` passes ten blocks a second over a link that holds every
message back 150 ms each way: they came 458 ms late before, and come 155 ms
late now, in both directions.

## Speed

Measured on one machine (Apple M6, December 2026) against a real node finding a
block every 100 ms, with `cargo test --release -p kaspa-testing-integration speed -- --nocapture`:

| | Public payment | Private payment |
|---|---|---|
| Prepared on the sender's machine | 75 ms (the hash-based signature) | 0.6 s (the proof) |
| Then seen by the receiver | 0.2 s | 0.2 s |
| Room in one block | 30 | 5 |
| Room in one second (ten blocks) | 300 | 50 |

- 0.2 s is two block times: the next block carries the payment and the block
  after it accepts it. That is the chain's own delay. Across a real worldwide
  network, add the time blocks take to travel; Kaspa, with the same consensus,
  shows payments in about a second.
- For comparison, a block takes 75 seconds on Zcash, 2 minutes on Monero and 10
  minutes on Bitcoin.
- A public payment is from a quantum-safe address (see "Quantum computers"):
  two signatures and a script, 7,995 bytes for each address it spends. From
  one address it is 8,247 bytes and weighs 16,494 grams, which is its size:
  a block holds 250 KB of transactions. The table before those addresses,
  on an Apple M2 Max: 2 ms, 0.2 s, 245 a block. A payment from an address
  of the Schnorr-only kind still takes that little.
- A private payment is about 9 KB and carries a zero-knowledge proof, so it
  costs about 5 times the fee of a public one (0.089 against 0.016 DAH at
  the least fee).

What keeps private payments cheap for nodes:

- **Cheap checks first.** A block that declares more shielded actions than fit
  is refused before any proof is looked at, and a payment arriving at a node is
  first checked against the pool (a few lookups), so replaying old payments at a
  node costs it next to nothing.
- **Proofs of a block are verified together.** One private payment alone takes
  21.5 ms of one core (8 ms on four cores). The five of a full block together
  take 30 ms of one core (14 ms on four): `verification_cost` in
  `dahba-shielded` prints these.
- **A proof is verified once.** A node remembers the payments it verified when
  they arrived and does not verify them again in a block.

Each shielded action is charged 40,000 grams of compute mass
(`GRAMS_PER_SHIELDED_ACTION`), which sets the five per block. What limits it now
is the check on arrival, one payment at a time: 50 a second keeps a four-core
node at about 40% in the worst case. Verifying arrivals in batches too would
allow about 100 a second; block size allows 26 per block.

## Identity

| | Mainnet | Testnet | Simnet | Devnet |
|---|---|---|---|---|
| Addresses start with | `dahba1` | `dahbatest1` | `dahbasim1` | `dahbadev1` |
| Network name | `dahba-mainnet` | `dahba-testnet-10` | `dahba-simnet` | `dahba-devnet` |
| Ticker | DAH | TDAH | SDAH | DDAH |
| P2P port | 26111 | 26211 | 26511 | 26611 |
| gRPC port | 26110 | 26210 | 26510 | 26610 |
| wRPC ports (Borsh, JSON) | 27110, 28110 | 27210, 28210 | 27510, 28510 | 27610, 28610 |

The node program is `dahbad`, the command-line wallet `dahba-cli`, the data folder
`~/.dahba`. Its settings can also be given as `DAHBAD_...` environment
variables. Peers see the node as `/dahbad:<version>/`. Ports are Kaspa's plus
10,000, so both can run on one machine.

Crate names, module names and the smallest unit (`sompi`, 100,000,000 to a coin)
keep upstream's names on purpose: Kaspa's fixes then merge without conflicts.

Every network runs ten blocks a second with all of Kaspa's upgrades on from the
first block; there is no switch-over history. The local test network pays the
main network's rewards, and like it only to private addresses (the app turns
the simulation network's public rewards off).

## Addresses

An address is one unbroken lowercase text, the way Bitcoin writes them: the
network's word, the digit `1`, then the body.

| | Looks like | Length |
|---|---|---|
| Public | `dahba1q...` | 67 |
| Private | `dahba1z...` | 85 |

- **No colon.** Kaspa writes `kaspa:q...`, and people copy only the part after
  the colon. The digit `1` is not a letter of the address alphabet, so the last
  `1` of a text is always where the body starts, and a double click picks the
  whole address. The colon form is not read.
- **One word for both kinds.** The first letter of the body tells them apart:
  `q` is public, `z` is private. The letter is the upper five bits of the
  version byte, which is why the three public kinds are numbered 0, 1 and 2
  (Kaspa numbers script addresses 8, which would start them with `p`) and the
  private kind is 16.
- **The word is part of the checksum**, as in Kaspa, so an address of a test
  network is refused on the main network and the other way around. The body's
  alphabet and checksum are Kaspa's, unchanged.
- **A mining key** is not an address and has its own word: `dahbamine1...`.
- **A public address is the hash of a script**, not a key (Kaspa's kind 2). The
  script asks for two signatures, see "Quantum computers". The kind Kaspa
  wallets hand out, the Schnorr key itself (kind 0), is still read and paid,
  and looks the same: same first letter, same length.

## Quantum computers

A large quantum computer breaks elliptic curves and nothing else this chain
rests on. What that means for each part, and what was done about it:

| Part | Rests on | Against a quantum computer |
|---|---|---|
| Mining, block ids, the DAG | hashes | holds |
| Public addresses | Schnorr and a hash-based signature (SLH-DSA), both, behind a hash | holds |
| Private funds | elliptic curves (Orchard, Halo 2) | can be forged; recoverable afterwards, as on Zcash |
| What private payments hide | elliptic curves | can be read later, for an address the reader knows |

**Mining.** Proof of work is hashing. The known quantum speed-up for it
(Grover's) is a square root that does not survive the cost of the machine, and
the difficulty adjusts to whatever hardware mines.

**Public addresses.** Kaspa's ordinary address is the public key itself, on
the chain from the moment it is paid, which is the worst case: a quantum
computer has as long as the funds sit there to work out the secret key. A
Dahba wallet does not hand that kind out. Its public address is the hash of
this script:

```
<Schnorr key> OpCheckSigVerify <SLH-DSA key> OpCheckSigSlhDsa
```

- `OpCheckSigSlhDsa` (`0xfc`, `crypto/txscript/src/quantum.rs`) checks an
  SLH-DSA-SHA2-128s signature of the same hash a Schnorr signature of that
  input signs, with the context `dahba-tx`. SLH-DSA is the hash-based
  signature the United States standardized in 2024 (FIPS 205, from
  SPHINCS+). It is made of SHA-256 hashes and nothing else, so it rests on
  what mining and every address already rest on: no newer mathematics has
  to hold. It is on for every network from the first block: no block of
  the main network used the opcode while it was invalid.
- **A second kind, kept.** `OpCheckSigMlDsa` (`0xf9`) checks ML-DSA-44
  (FIPS 204), a lattice signature a third of the size. It was built first,
  and the wallet handed out addresses of that kind for part of one day
  (December 4, 2026). They stay valid, and the wallet watches and spends
  them. The wallet hands out the hash-based kind because lattices are the
  younger mathematics: new results on the lattice problems behind ML-DSA
  were published in November 2026. They do not reach its parameters, and
  nothing is broken, but a hash-based signature does not depend on how
  that research goes on. Zcash's proposal for its own public addresses
  (December 2026) is hash-based as well.
- **Both signatures, not one.** The mathematics of SLH-DSA is as old as
  hashing; its libraries are young, as every post-quantum library is (the
  ML-DSA one had two verification flaws fixed in early 2026, before its
  first stable release). With both required, a spend is safe while either
  holds: against a quantum computer because of the second signature,
  against a flaw in its code because of Schnorr.
- **Nothing shows until the funds move.** The chain holds the script's hash.
  The two keys appear when the address is spent, in the same transaction
  that empties it.
- **Keys.** The Schnorr key is the BIP 44 key the address always had. The
  SLH-DSA key pair is made from 48 bytes (the standard's three seeds),
  which are a BLAKE3 keyed hash of the address's place in the wallet under
  a root derived from the seed phrase (`wallet/dahba/src/keys.rs`). The
  ML-DSA key pair of the same place comes from a root of its own. Hashes
  only: what a quantum computer learns from a Schnorr key leads to no
  second key. Signing draws no random number. One key signs as often as
  needed (the standard allows 2^64 signatures).
- **Opening a wallet.** Making an SLH-DSA key pair is hundreds of times the
  work of a Schnorr one: 9 ms on an Apple M6, 55 to 80 ms in a browser, and
  a wallet watches 22 addresses. So the keys are made on all cores, and
  once: the public keys are saved with what the wallet read from the chain
  (encrypted like the rest), and a wallet that opens again finds its funds
  by the saved ones. The two addresses it hands out are the exception, the
  one it shows and the one its change goes to. Their keys are made from the
  seed phrase in every session, since coins paid to an address with a wrong
  key in it are lost. A saved key that differs from them makes the wallet
  drop everything saved and read the chain again (`watch_addresses`). A
  saved key can so at worst hide a payment for a while; it never gets into
  an address that is paid. In a browser a wallet unlocks in 0.2 s this way
  (1.3 to 1.8 s without), and making a new one takes 0.3 to 1.3 s, once.
- **Cost.** A key is 32 bytes, as a Schnorr key is, and a signature 7,856
  against 64. A spend of one such address carries 7,995 bytes of
  signatures and script. Checking takes 63 microseconds against 13 for
  Schnorr (Apple M6), so the check counts as five signature operations: a
  block full of them takes a node no longer to verify than a block full of
  Schnorr ones. An input declares six. A payment from one address weighs
  16,494 grams, which at the least fee is 0.016 DAH, and 30 of them fit in
  a block. Signing takes the wallet 64 ms.

  | Address kind | Signatures and script | Least fee | Room in a block |
  |---|---|---|---|
  | Schnorr and SLH-DSA (handed out) | 7,995 bytes | 0.016 DAH | 30 |
  | Schnorr and ML-DSA | 3,843 bytes | 0.011 DAH | 46 |
  | Schnorr alone (not quantum-safe) | 66 bytes | 0.002 DAH | 245 |

  The 63 microseconds are those of a processor with SHA-256 instructions,
  which those of the last years have. Without them the check takes four
  times as long (250 microseconds on the same machine), and the most a
  block has room for, 100 checks, takes 25 ms.
- **Change too small to carry.** The fee of two such addresses is above the
  smallest output the network carries, so a wallet that pays out nearly
  everything leaves change that is worth less than its own output costs to
  the miners (`without_change`), where it used to refuse the payment.
- **Addresses handed out before** (the lattice kind, and the Schnorr key
  itself) stay the wallet's: it watches all three kinds at every place,
  and spends each with the signatures it asks for. Change always goes to
  the hash-based kind.
- **A damaged signature does not leave the wallet.** Before a payment is
  handed to a node, the wallet verifies the quantum-safe signature it just
  made against the key in the address's script, and that script against
  the address (`check_signature`). A hash-based signature that came out
  wrong (a bit flipped in memory while it was made), seen beside a good
  one of the same key, tells a forger more than either alone; it is
  refused on the machine that made it. The Schnorr signature is made with
  fresh random bytes every time, so a damaged one gives nothing away.
- **Checked** against a second library of each signature, written by
  other people (`fips205`, `fips204`): same keys, same signatures byte for
  byte, each accepts the other's, and they agree on 7,200 and 14,400
  damaged signatures (`a_second_library_agrees_on_slh_dsa`,
  `a_second_library_agrees_on_ml_dsa`).

**Private funds.** The shielded pool is Zcash's, and its proofs and keys are
elliptic curves. A quantum computer could forge a proof and spend notes that
do not exist. Two things bound that:

- Rule 4 above: the pool never pays out more than was paid in. Forged notes
  take from the pool's holders, they do not add to the supply.
- The pool is pinned to Zcash's Ironwood notes (version 3, ZIP 2005), made
  to be **recoverable**: every note's randomness is derived from its
  contents, and the wallet's keys from the seed phrase, by hashes. When
  Zcash ships its post-quantum recovery protocol, the pool's elliptic-curve
  spending can be switched off and each holder can claim their notes with a
  proof that needs no elliptic curve. The wallet makes its notes and keys
  the specified way (`orchard` does it for version 3), and the notes of
  block rewards go through the same derivation.

This is where Zcash itself stands. It is not a quantum-safe pool: there is
none in production to reuse, and Dahba invents no cryptography. To follow:
Zcash's recovery protocol and its post-quantum proof system, announced for
2027.

**Privacy.** Notes are encrypted to an address with an elliptic-curve key
exchange. Whoever records the chain today and knows one of a wallet's private
addresses could, with a quantum computer, later read the payments made to
that wallet. Spending and amounts of wallets whose addresses the reader does
not know stay hidden. Same as Zcash and Monero.

**Also elliptic curves, and left as they are:**

- Schnorr-only scripts (the Schnorr-key address kind, multisignature)
  remain valid for whoever chooses them.
- `OpZkPrecompile`'s Groth16 proofs, the one kind a script can ask for. The
  hash-based kind, RISC Zero's, is refused (see "Smart contracts").
- The UTXO commitment in every header is a MuHash, whose collision
  resistance is a discrete logarithm. A quantum computer could hand a node
  that joins through a pruning proof a false UTXO set under real headers.
  Nodes that read every block are not affected. Inherited from Kaspa.
- Tor's key exchange, which hides a node's network address.

## Wallet and desktop app

`wallet/dahba` (`dahba-wallet`) is the wallet engine. One seed phrase of 12 or
24 words (BIP 39) gives public addresses (BIP 44 under coin type 0x444148, "DAH") and one private
address (ZIP 32). Both kinds are written the same way, see Addresses below. It follows the chain through a node's RPC and builds the four
payments: public to public, public to private, private to private, private to
public. What is on disk is encrypted with the password (Argon2id,
XChaCha20-Poly1305).

The apps make a wallet with 12 words and restore from 12 words only (`SEED_WORDS` in
`app/src/api.ts`): one length, so the words on the setup screen are the wallet's words. Going back
from that screen and coming again shows the same words. The engine itself still reads 24, which a
wallet made before this keeps opening with.

- **New seed phrases** take their random bytes straight from the operating
  system's generator (`OsRng`), with no generator of our own in between and no
  weaker source to fall back on: if the system cannot give them, no phrase is
  made. Bytes that repeat like a stuck generator's are refused. Tests check the
  BIP 39 vectors, that phrases never repeat and that every word of the list
  comes up. Twelve words carry 128 bits, as much as the keys made from them;
  24 carry 256.
- **The password is optional.** A wallet made without one is sealed with the
  empty password: it opens by itself when the app starts and cannot be locked,
  and whoever can read the files of this computer can read its seed phrase.

- **Fees** are priced on the real transaction mass at the node's fee estimate.
  The app sends only if the fee is still no higher than the one it showed.
- **Small change.** The network refuses very small public outputs (below about
  0.02 coins). Change that small goes to the miners with the fee, and an amount
  that small cannot be sent publicly.
- **Restoring from the seed phrase** finds every public address that was paid.
  The wallet makes sure of it: a new address is only handed out while it is
  within twenty of the last one that was paid.
- **Mined funds** arrive in the private balance, one piece per block, and can
  be spent once an anchor covers them (ten seconds at most). One transaction
  spends up to eleven pieces. A payment that needs more goes as several
  transactions, up to fifty (`plan_all`); the receiver is paid in as many parts.
- **A payment in several transactions** is not one thing on the chain: each
  transaction lands by itself. So the wallet makes all of them, proofs and all,
  before it hands the first to the node: one that cannot be made stops the
  payment with nothing sent. The fee the form showed is the most the whole
  payment costs, also where the wallet's other balance sends coins over first
  and the payment is worked out again once they came (`FromBoth::fee_with`):
  at a higher fee it stops there, with the coins moved between the wallet's own
  balances and nothing sent. Where the node still turns a transaction down part
  of the way, the wallet asks whether the node holds it after all (an answer
  lost on the way is no refusal), and else says how much went and how much did
  not (`sent_in_part`). The screens are told the amount paid after each
  transaction, keep what went as a payment on its way, and put the rest in the
  form: sent again as it stands, it pays what is still owed and nothing twice.
  Where the node stops answering right as a transaction is handed over, the
  wallet says that it does not know, and to look at Transactions first.
- **Combining.** `plan_combine` turns the eleven smallest pieces into one.
  With its setting on, the app does it in the background while the balance is
  in more than eleven pieces: one transaction on its way at a time, not while mining. A proof runs
  on a quarter of the cores (eight seconds on three cores of an Apple M2 Max),
  in a browser on all the engine has, and the app then rests until the proofs
  have taken a sixteenth of the processor over time (`rest_after_combining`):
  a wallet left open must not keep a computer hot. A combining the node turns
  down is followed by a longer rest each time, up to half an hour
  (`rest_after_refusals`): it means another app holds the same wallet and is
  combining the same pieces, and two that do so at full pace only burn each
  other's proofs. Combining pressed by hand does not rest. It is a
  setting, on at first: a payment out of one piece is the quickest there is,
  and the rows combining writes stay out of the list of transactions unless
  they are asked for. (In 0.2.17 and 0.2.18 it was off at first, because
  those rows filled the list. What versions up to 0.2.15 kept is not read: a
  wallet that never chose is on, one switched off since stays off.)
- **A block the wallet read leaves the chain.** The tree only grows, so the
  wallet cannot take a block back out. It puts what it knows aside every
  minute, two deep and at least a hundred blocks apart, and goes back to the
  newest of those (`wallet/dahba/src/earlier.rs`); only with none of use does
  it read from the first block, which is minutes on every core. On the main
  network the newest one to four blocks changed places all the time (23 times
  in ten minutes for a reader right at the newest block, never for one thirty
  blocks behind), and a wallet reads right up to the newest block whenever
  none has come for four seconds.
- **Saving.** What the wallet read is saved as a whole. A wallet that mined is
  large (a reward it holds is some 340 bytes), so the time between
  two saves grows with the last one's size and length: no more than 256 KB a
  second on average and a fiftieth of the wallet's time (`between_saves`).
  Closing saves at once, and waits for a wallet that is busy five seconds at
  most.
- **The tree.** The wallet follows the note commitment tree leaf by leaf but
  keeps only its right edge and, for each of its own notes, the nodes beside
  the note's path: about 400 bytes a note, whatever the age of the chain
  (`wallet/dahba/src/tree.rs`). The notes of a stretch of block rewards are
  worked out on all cores before the stretch is applied, and so is the
  nullifier of each that is the wallet's: 6,500 blocks a second for a wallet
  that owns every reward, where working it out while applying gave 2,400.
- **A wallet that mined a great deal keeps so many notes.** Every block pays
  its miner a coin of its own, and nothing combines them while the computer
  mines. A note with its path is some 350 bytes saved and several times that
  in memory, the wallet's state is written whole at every save and put aside
  twice more to go back to, so a wallet that kept every one grew with every
  block it found and the app with it. The app keeps 100,000 notes
  (`AWAKE_AT_MOST` in `app/src-tauri/src/main.rs`), a browser 20,000. A reward
  past them is only counted (`Dormant` in `wallet/dahba/src/state.rs`): its
  nullifier, its place in the tree and its amount, 48 bytes. It is in the
  balance, it leaves the balance when the chain shows its nullifier, and it is
  not in what the wallet can spend, which has no path for it. A wallet that
  held more notes than that when it was opened turns the ones worth the least
  into counted coins (`Wallet::count_past`), at once and whenever it goes back
  to a state that still holds them all; a note that a payment on its way
  spends stays a note. Measured on a wallet of 286,000 notes: 98 MB saved
  before, 26 MB after with 41,000 notes kept, turned in a fifth of a second.
- **The proof** of a private payment is made away from the wallet
  (`Wallet::prepare`, then `Unsealed::seal`), so the app goes on following the
  chain and showing balances meanwhile.
- **The size of a proof.** The private side of a payment is a bundle of
  actions: one for every note it spends or makes, whichever is more. Its proof
  takes about as long as it has actions, and it is charged by them. A payment
  between two private addresses has two at least: nearly every one makes two
  notes, the payment and its change, and one that leaves no change is filled up
  to two so that it looks like the rest. Any other bundle has as many as it
  needs and no more (`bundle_of` in `wallet/dahba/src/send.rs`): a move into or
  out of the private balance, a trade paid out of it, and the coins that pay a
  token payment's fee say in public what they move, so a second action would
  hide only that one note was enough. Where one note holds such a payment it is
  one action: a smaller proof, and a lower fee. The chain shows of it that one
  note was spent and one came back at most. Nodes take a bundle of any number
  of actions from one up, and always did. Measured in Safari's engine on four
  cores: a proof of two actions 1.9 s, of one 1.1 s; a swap of private dollars
  pressed the moment its price shows 2.6 s with two, 1.5 s with one.
- **The list of transactions.** The wallet keeps its history in two lists: its
  mining rewards (`State::activity`, the newest 10,000 to 20,000) and everything
  else (`State::payments`: the newest 10,000 to 20,000 payments and the newest
  1,000 to 2,000 of its own combinings). A wallet that mines gets a reward with
  every block it finds, ten a second at most, and combines every few seconds;
  in one list its payments were gone from the screen within a minute and from
  the wallet within the hour. The screens ask for the kinds they show
  (`transactions`, by the names in `Kind`) and the wallet reads both lists for
  them, so a filter never sifts only the newest rows. A combining is told from
  a payment by what the pool lost: where the wallet's private balance went down
  by exactly the fee, nothing public moved and one note came back, nobody was
  paid (a payment to an address of the wallet's own comes back as two notes and
  stays "Sent privately"). Combinings are the wallet's own housekeeping: the
  list leaves them out, under "All" too, until "Combined" is ticked under
  "More" (`QUIET` in `App.tsx`). `payments` is
  the last field of the saved state (`Added`): a state saved before it existed
  ends there and reads back with none, its older payments still among the
  rewards, from where they move over before the rewards would push them out.
  The place is called Transactions in every app. Its presses (All, Sent,
  Received, Moved, Mined) and the tick boxes under More are one pick, kept in
  the browser or the app's own storage by the kinds left out, so that a kind a
  later version adds (a token made, a swap) shows without anybody ticking it.
- **Trouble with the node** (still syncing, connection lost) leaves what the
  wallet has read untouched. It reads the chain again only when the node no
  longer has the block the wallet stopped at.
- **Starting on a node that has dropped the first blocks.** A wallet with no
  history asks for the chain from the first block. A node that no longer has
  it (it joined through a proof, or dropped old blocks) says so, and the wallet
  starts at the node's oldest block instead (`Wallet::start_late`):
  - It asks the node for the note commitment tree's right edge at that block
    (`get_shielded_frontier`) and goes on from it. Any note it receives from
    there on it can prove and spend like a wallet that read every block.
  - It reads its unspent public funds, of any age, from the node's index of
    them (`get_utxos_by_addresses`; the node runs with `--utxoindex`, the
    app's does). An address past the current one that holds funds moves the
    wallet up to it, as reading the blocks would.
  - Private funds paid before that block it does not see (`State::partial`).
    A node that has kept the chain from the first block shows them; see "Not
    done yet".
  A wallet that was closed while its node dropped the block it had stopped at
  starts again the same way.
- **`get_shielded_frontier`** (RPC 154, over gRPC and wRPC) takes a block of
  the chain between the pruning point and the newest block, or none for the
  newest, and answers with that block's hash, blue score and DAA score, the
  pool's balance, and the tree's right edge: the position of the newest leaf (8
  bytes, little endian), that leaf, then from the leaves up the root of every
  full subtree left of the leaf's path (32 bytes each); empty for an empty
  tree. The node reads it from the pool's tip record: at the pruning point out
  of the UTXO set it keeps for that block, above it out of the UTXO diff of the
  chain block that last moved the pool. It is the first of the calls a browser
  wallet needs; the others are named under "Not done yet".

`app/` is the Mac desktop app (Tauri: the engine and a full node inside one
process, screens in React). Nothing listens for RPC; the screens talk to the
backend over Tauri's own channel and are told about changes by events. The
backend follows the chain on the node's own new-block signal, not on a timer.

```
cd app
pnpm install
pnpm tauri dev      # run the app from source
pnpm tauri build    # target/release/bundle/macos/Dahba.app
pnpm dev            # the screens alone in a browser, on a stand-in backend
```

The whole app, screens and backend together, is tested by a script that runs
inside its own window (`app/e2e/wallet.js`): first launch, mining, moving,
sending, receiving, settings, lock, then the same folder after a restart, and a
restore from the words. It also watches every frame for anything that blinks.
It needs the test build, which is never the one handed out:

```
cd app
pnpm tauri build --features e2e
./e2e/run.sh ../target/release/bundle/macos/Dahba.app fresh /tmp/dahba-e2e/data /tmp/dahba-e2e/report.txt
pnpm tauri build    # back to the build without the hook
```

`run.sh` uses the local test network and a data folder of its own, puts the
window at the edge of the screen, and stops only the copy it started. The
phases `reopen` and `restore` take the `FACTS` line of the `fresh` report as
their last argument.

Data lives in `~/Library/Application Support/org.dahba.wallet` (the wallet
file, its cache, and the chain under `node/`). Setting `DAHBA_APP_DIR`
names another folder, for running a second copy beside the first.

The app runs the main network. `DAHBA_NETWORK=test` starts it on a test network
that lives on the machine only, where a block is found at once; the same wallet
file opens on both, each network has its own cache file and its own chain
folder (`node/dahba-mainnet`, `node/dahba-simnet`). On the main network:

- **Start mining** does real proof of work on half of the processor's cores
  until **Stop mining** is pressed. Nothing else is needed: no pool, no second
  program. The app's node finds the network by itself, and it builds blocks
  only once it has the chain: it is connected, it is not fetching blocks it
  lacks, and the node counts itself as caught up (`is_synced` of the block
  template). A block built before that would stand on an old piece of the
  chain, and a fresh node's own first blocks are refused outright (the launch
  list). Only a copy that is given one node to stay with (`peer.txt`)
  mines on whatever it has, unless the network's
  always-on node says the chain goes more than a hundred blocks further.
- **Mining does not wait for the chain.** Fetching the chain takes a new
  machine minutes, and more with every day the chain grows (measured on the
  first day: half an hour for 215,000 blocks through Tor). Until its own node
  is done, the app asks the network's always-on node for the block to work on
  and hands the finished block back (`app/src-tauri/src/server.rs`,
  `App::mine_through_server`): the calls a miner makes, over that node's
  wallet port. The connection goes the way the node's own connections go,
  through Tor, and inside TLS to the name the web wallet uses. The rewards
  are paid to the wallet's own addresses, a new one for each block, exactly
  as when it mines on its own node. What the server learns is which blocks
  one miner found, as the first peer a miner announces to would; not where
  the miner is. A block to work on that is two seconds old is given up for a
  new one, since through Tor the question and the answer take most of a
  second each way. If the server does not answer, the app waits for its own
  node as before and tries the server again every five seconds; the line
  under the button reads "Looking for the network", then "Catching up with
  the network". Either way the line says how far the fetching is and about
  how long it still takes (`Fetching::measure`: headers are a third of the
  way, the speed is the one of the last half minute). The figure is the part
  of what was missing when the fetching began, not of the whole chain: against
  the whole chain a node that was away for some hours reads 99% from the first
  second to the last. How long the chain
  is comes from the network's node; where that cannot be asked, from the age
  of the node's own newest block at ten blocks a second; the headers the node
  holds are never the measure, since it is given them a stretch at a time. The
  moment its own node has the chain the app mines on that and closes the
  connection to the server. A copy that is given one node to stay with
  (`peer.txt`) mines through the network's node in the same way while a longer
  chain comes in over its one line.
- **The wallet does not wait for the chain either.** A node that was away has
  to fetch what it missed before it is with the network again: a computer that
  slept an hour, an app that was closed for a day, a first start (hours by now
  for the whole chain through Tor). A wallet that reads only its own node shows
  old figures all that while, and nothing can be sent. So while the app's own
  node fetches, the wallet reads through the network's always-on node, over
  the same connection the mining uses and the same calls a wallet in a browser
  makes (`App::asked`): a restored wallet holds its payments within seconds
  and counts its mined coins behind the screen, the screens say it is up to
  date, and a payment goes out through that node, which is with the network
  and passes it on. It begins only when the newest block of the app's own
  node is more than a minute old, and only if the network's node is itself
  with the network (its newest block is fresh); a node that merely lost its
  peers for a moment is not left. The wallet goes back to its own node once
  that has the chain and is as far as the wallet has read. While it reads
  through the network's node and that node cannot be reached, it asks nobody:
  to its own node the wallet's newest blocks would be unknown, the way blocks
  that left the chain are, and the wallet would step back for nothing. What
  the server learns is what it learns of a wallet in a browser, without the
  address of the computer: from which block a wallet reads, the wallet's
  public addresses (their funds are asked for by address), and the payments
  it sends. Which private payments are the wallet's it cannot tell: the
  wallet tries its keys on every one itself. A copy that is given one node
  to stay with (`peer.txt`) does the same; its connection to the network's
  node is a direct one, as its one line is.
  Test: `a_wallet_reads_through_the_network_while_its_node_fetches`.
- **A miner that hears of the others' blocks too late does not go on alone.** Every
  app is connected to the others through the same few nodes that can be
  reached, on the first evening through one. When that node could not pass
  blocks on fast enough (December 5, 2026: a miner six times as fast as the
  first joined, blocks came at 70 a second, the node was held back by its
  hosting plan), two miners went on for an hour each on a chain of its own,
  and a chain is not left for one with less work in it. So while it mines the
  app asks the network's node every five seconds how far the chain goes, and
  whether the block that was the app's newest five seconds before is in its
  chain (`App::ask_server_of_our_block`, `apart_by`). That the node has seen
  the block is not enough: nodes keep the blocks of a miner that went on
  alone, beside their chain, and pass them on, so such a miner would be told
  that all is well while every block it makes is lost. If that node is with
  the network and its chain does not hold the block, or holds it as one that
  stood too far aside to count, the app mines through it, as it does while it
  fetches the chain, until its blocks are in the chain again. An app that has
  just started does not build on its own node before the network's node has
  said how far the chain goes: a node that missed blocks while the app was
  closed takes what it holds for recent. And a node that is more than a
  hundred blocks behind what the network's node last said is not built on
  (`OWN_NODE_MAY_BE_BEHIND`), which catches within seconds a node that has
  stopped taking in the others' blocks. If the node cannot be reached or is
  behind itself, there is nothing to go by and the app's own node is trusted,
  so a network without that node still mines.
  A copy that is given one node to stay with (`peer.txt`) asks too, and is
  held to the hundred blocks; whether its blocks are in the chain does not
  decide where it mines.
- **An app whose node stays out of step goes on mining through the network's
  node, and does not start itself again.** While the network's node serves the
  mining and the app's own node has neither had the chain nor fetched it for
  three minutes (`OUT_OF_STEP_AT_MOST`), the log says so. A node that starts
  anew often finds back where one that lost the others does not, but an app
  that ends itself for that is not sure to open again: a run that ends while
  its node is in that state can end before the next run is started (the
  node's last steps fail, and such a failure ends the process on the spot).
  A closed app mines nothing; an app that mines through the network's node
  loses nothing. Starting again by itself waits for a way of opening the next
  run that does not hang on how this one ends.
- **A side branch with less work is left aside.** A relayed block that cannot
  be joined to what a node has, parent by parent, makes the node fetch the
  chain under it from that peer only if the block stands for more work than
  the node's own newest block (`fetches_the_chain_under` in the block relay).
  The end of a lone miner's branch stands for less. Fetching it gains nothing,
  and a peer does not hand a long branch over in the one answer the node
  would ask for: it refuses and closes the connection, so a node that was not
  there when the branch began was cut off from its peers each time the lone
  miner found a block. A node that is itself behind, or on the lesser branch,
  is soon sent a block of the greater chain and fetches that. The lone
  miner's own node fetches whatever it is sent: its branch may stand for more
  work than the network's chain, and it is not on the chain of the fixed
  point, which is how it is told apart.
- **A connection to the network's node that is down is let go of and made
  anew** (`Server::standing` in the app). The client tries once by itself when
  a connection drops. A node that is starting again refuses that try, and the
  client then never connects again, while the app went on holding the
  connection: from then on it could neither ask that node whether its own
  blocks are in the chain (`apart_by`) nor mine or read through it, until the
  app itself was started again. That is the moment both are needed, since a
  node starting again is also what cuts an app's node off for a while. The
  test is `a_connection_to_the_networks_node_is_made_anew_after_that_node_started_again`.
- **A gap of more than a few blocks is fetched in bulk.** A block whose
  parents a node lacks, but which stands near what the node has, has its
  missing parents fetched one at a time from the peer that sent it. Each costs
  one question and one answer, and the link looks at nothing else until the
  last one is in: what it is told of new blocks meanwhile is dropped. That
  suits the block or two a node misses now and then. A node that was stopped
  for some seconds misses hundreds, and on a slow link they come slower than
  new ones are made, so the gap never closed, the node heard of no new block
  and started no fetching of the chain either. So one link fetches at most
  `ONE_AT_A_TIME_AT_MOST` blocks that way, counting those known to be still
  missing, and then has the chain under the newest of the blocks fetched in
  bulk, as for a block that could not be joined at all
  (`fetch_the_gap_in_bulk` in the block relay). A missing block also waits
  once in a link's queue however many blocks name it a parent. The test is
  `a_node_back_after_some_seconds_fetches_the_gap_in_bulk`.
- **No miner makes more than twenty blocks a second by itself** (`OWN_BLOCKS_APART`):
  the app waits out a twentieth of a second between two blocks of its own. The
  difficulty follows the miners over most of an hour, so a miner far faster
  than the rest would until then make blocks at many times the network's
  pace, more than nodes behind Tor hand each other in time. The processor
  rests in the wait. The limit is twice the network's pace on purpose: at the
  pace itself a miner alone would always be a little under it (the wait plus
  its search), and the difficulty would fall without end. At twice the pace a
  miner alone settles at ten a second, resting half the time, with the
  difficulty at half of what its processor could hold.
- **The chain a copy holds is thrown away once** when a version of the app that
  names a later start of the chain first runs (`start_chain_over_once`,
  `CHAIN_START` in the app; the mark is `node/chain-start`). That is how the
  copies that had gone their own way on December 5 came back: fetching a long
  chain that stands beside one's own costs a node about a tenth of a second a
  header, a hundred times what it costs into an empty folder, and the app
  mines through the network's node meanwhile. The wallet file and Tor's files
  stay; the wallet reads the chain again by itself. Raise `CHAIN_START` only
  for a break like that one.
- **The machine stays awake while it mines** (`StaysAwake`): Windows is asked
  with a power request that names the reason ("Dahba is mining", which
  `powercfg /requests` shows), macOS through `caffeinate` tied to the app. The
  screen may still turn off. A machine that fell asleep dropped off the
  network and found nothing until somebody woke it.
- **The app runs at its full speed while nobody looks at its window**
  (`full_speed_unseen`, from its start to its end, mining or not). Both
  systems run a program slower once its window is out of sight, and the node
  works the whole time. On a Mac that slowing (App Nap) is most of a long
  catching up: 515 headers and 330 blocks a second with the window out of
  sight, where the same machine takes in what the network's node gives, about
  1,250 headers and 950 blocks a second, with the window in front. Hidden and fetching from
  a node on the same computer it took in about 1,200 headers a second as the
  system left it and about 5,000 once told. The Mac is told through an
  activity of `NSProcessInfo` that still lets the computer sleep when it is
  left alone; Windows is told that the program decides on its own speed
  (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED`), which a mining had asked for
  before and now the whole app does. The Windows part is not measured.
- **The note commitments of block rewards are worked out ahead**
  (`work_out_rewards_ahead`, `RewardsAhead`). A commitment takes most of a
  millisecond, and the blocks of a chain are accepted one after another on a
  single thread, which is what bounds a node that catches up: the network's
  node hands over 990 blocks in under two tenths of a second, and the node
  that fetches needs most of a second to accept them. Four tenths of that
  thread's time went into the commitments while most cores stood idle. They
  follow from the coinbase transaction alone, so they are worked out on the
  block pool as soon as the body of its block is valid, and the block that
  accepts it finds them: 1,630 blocks a second where there were 1,024, over
  85,000 blocks of the main network on a twelve-core Mac. The record holds
  8,192 transactions at most, belongs to the process and is no part of any
  state; what is not in it is worked out on the spot. Tried and left out,
  since they changed nothing there: a larger share of memory (`ram_scale`
  1.0), a read cache of 128 MB and of 512 MB for the database, and working
  out two or three commitments of one transaction side by side (most pay
  one).
- A node asks a peer for the blocks of the chain 990 at a time
  (`BODIES_BATCH_SIZE`), not 99 as Kaspa does: through Tor every question
  costs most of a second, and 99 blocks a question capped a newcomer at about
  145 blocks a second, on a chain that grows by ten a second.
- The node says when there is a newer block to build on,
  and the work on the older one is given up at once (`find_nonce` takes a stop
  flag): among other miners a block finished late would only stand beside
  theirs. Alone, the app waits the moment the node needs to put its last block
  under the next one, so its blocks stand one on another. The local test
  network keeps its two buttons for a set number of blocks, which are found at
  once there.
- **What the mining shows.** Mining has no end, so it shows no loading bar:
  a dot beats beside the word "Mining", with the app's hashrate and its last
  minute as a line. The bar is kept for what ends (the wait for the chain, a
  set number of blocks). The threads count the hashes they try
  (`find_nonce`, told in lots of 256), and once a second the app tells the
  window its hashrate, the hashrate of all miners together (the node's
  estimate over the last 1,000 blocks, asked every five seconds) and the
  difficulty (event `mining-stats`). The rows under it name the processor,
  the threads that mine, the algorithm and the app's share of the network.
  The app mines with what "Mine with" names (`app/src-tauri/src/card.rs`):
  the fastest by default, which is a graphics card when it is timed faster
  than the processor. A card that was timed slower is timed again after half
  a minute, then after twice as long each time, up to ten minutes: one timing
  is 400 ms, and a card that is busy in that moment (a computer that just
  started) must not leave the app on its processor until it is closed.
- **What a mining earns.** The Mining page says what a mining can expect a
  minute, an hour and a day, in coins and in dollars. The figure is measured
  from the chain and from nothing else (`app/src-tauri/src/earning.rs`),
  because three times it was far off when it was worked out from something
  beside the chain: from hashes a second (where a block takes a moment to
  find, every miner's hashes come to about the network's), from the wallet's
  newest reward as "what a block pays" (once rewards were added up and paid
  out every 6,000 blocks, that is a payout of thousands of blocks), and from
  blocks the chain later left aside.
  - What a block pays is read off the block the app works on: the node
    writes it into every block it gives a miner, by the rules in force for
    that block (`block_pays`). No table of rewards and no wallet row is
    asked, so a change of the rules cannot leave a stale figure behind.
  - Which of the app's blocks are paid is asked of the chain ten seconds
    after each (`Blocks`, the node's `get_current_block_color`): a block that
    stood too far aside is in the chain and pays nothing. The part that is
    paid is taken over the last five minutes and written to the log once a
    minute.
  - The blocks a second a mining finds are counted over the last minute; a
    mining that finds a block now and then goes by its part of the network's
    hashes instead (`finds`). Coins a second are those blocks, the part that
    is paid, and what a block pays (`expects`), never more than ten blocks a
    second at that pay: no mining is told to earn more than all miners
    together.
  - The app tells the screens these figures once a second (`mining-stats`:
    `reward`, `kept`, `finds`, `earns`) and the screens show them. Only for a
    program that does not tell them (0.2.57 and older) do the screens work
    an estimate out, from the blocks found and the reward of the rules in
    force, which then stands in the screens.
  - What holds it: `what_the_page_is_told_a_mining_earns_is_what_the_wallet_is_paid`
    mines on a real node and compares the figures with the coins the wallet
    holds afterwards, to the smallest unit; `node app/e2e/estimate.mjs`
    checks the screens' part on the stand-in and runs before every release
    and every screens pack.
- While blocks arrive the wallet reads thirty blocks (three seconds) behind
  the newest one (`Wallet::stay_behind`). With many miners the newest blocks
  of the chain change places all the time, and a wallet that has read a block
  which then leaves the chain reads the whole chain again. A payment therefore
  shows three seconds after its block. Once the newest block has been the
  newest for four seconds nothing is changing places any more, and the wallet
  reads up to it (`Pace` in the wallet engine), so on a chain where nobody
  mines everything shows about five seconds after the last block. A wallet
  opened on a chain whose newest block is more than a minute old by its own
  time reads all of it at once. The first new block brings the distance back;
  the wallet then waits where it is and reads nothing twice.
- The node keeps every block (`archival`), so that the wallet finds private
  funds of any age (see "Not done yet"), and the index of unspent public
  outputs (`utxoindex`).
- The node never rebuilds its chain data without asking. It stops instead.
- It reaches out through Tor.

### Notes on private payments

A private payment can carry a note of up to 280 bytes (`MEMO_LEN`), in the
format of Zcash's memos (ZIP 302). Every output of a private payment already
carries 512 bytes sealed for its two sides, with a mark for "nothing" where it
says nothing. So a note changes neither the size nor the fee, and nobody else
can tell which payments have one. No rule changed: nodes and miners update
nothing. In the code they are memos (`wallet/dahba/src/memo.rs`), since "note"
is already a private piece of funds.

- **Who reads it.** Whoever is paid, with the key that finds the payment, and
  whoever paid, with the wallet's outgoing key. What comes back as change is
  under the internal keys and says nothing.
- **Where it goes.** To a private address only (`Destination::saying`; to a
  public one it is `MemoInPublic`). Of coins: the words in UTF-8, zeroes after
  them. Of a token: its descriptor first (`DAHT\x01` and 225 bytes), the words
  right after it, so a wallet of before reads the descriptor and nothing past it.
- **Plain text.** Line ends, signs that turn the direction of writing and signs
  nobody sees are taken out of what is sent and of what is read (`plain`). The
  screens make no link of anything in a note and keep it apart from the text
  around it.
- **A wallet that was closed.** Passing over gives a payment of coins without
  its 512 bytes (`get_wallet_skip_short`), so the notes of the wallet's own
  payments are fetched after it, in the long form (`get_wallet_skip`, proofs
  left out). Asking for its one payment would tell the node which one is the
  wallet's. So it asks for every payment of a part of the chain: of all the
  stretch where fewer than 32 blocks with payments were passed over, otherwise
  of each part of 32 such blocks that holds one of its own. A payment of a
  token comes whole either way. A wallet saved by a program of before there
  were notes looks once for those of its private payments since the first
  block one could be in (`BEFORE_ANY_ON_MAINNET`, December 14, 2026).
- **Screens.** A quiet "+ Add note" under the amount, for a private address,
  and only where the program says it takes notes (`Status.memos`: an older
  one would drop the note without a word). Its box opens at the press, and the
  window takes the room then: nothing moves as the note is typed. In Send of
  USDC the box stands in the room the form keeps for a payout's two lines. The
  note shows under the payment's line in Transactions, cut at the line's end
  and whole at a press.
- **Tested.** `memo.rs` (the format, plain text, both sides read a note and a
  third wallet does not, which payments may have one, the parts fetched, a
  state of before), `wallet_payment_notes` and `wallet_tokens` on a real node,
  the app's `first_launch_to_private_payment`, the browser wallet's `web/e2e.mjs`
  (both sides and a wallet restored from its phrase read the note, on a real
  node), and on the screens `web/habits.mjs` and `e2e/pressable.mjs`.

## Updates of the desktop app

The desktop app replaces itself with a newer version by itself, or at one
press for whoever does not want to wait. It asks
`https://dahba.cash/downloads/latest-<kind>.json` when it opens and every hour
while it stays open; the switch "Update automatically" in Settings turns both
the asking and the taking off, and "Check" there asks once. Each kind of computer (`darwin-aarch64`, `darwin-x86_64`,
`windows-x86_64`) has its own file there, so a release reaches a kind as soon
as that kind is built: the Macs do not wait for the Windows build, and a
Windows app is told the truth meanwhile, that it has the newest there is for
it. `latest.json`, one file that names every kind, is asked when the kind's
own file is not there, and is all that apps up to 0.2.3 ask: while it names
the Macs alone, those apps on Windows cannot check. When the answer names a newer version, the sidebar and Settings
show "Update now". A press fetches the file for this kind of computer, checks
it, puts it in the app's place and opens it again. The wallet in a browser has
no such part: a page is always the newest.

**Without a press** (from 0.2.31; `takes_by_itself` in `app/src-tauri/src/main.rs`).
Four times a minute the app looks whether a newer version, or newer screens,
were found and whether this is a moment at which nothing is cut off:
- nobody pressed a key or a button in the window for three minutes, or not at
  all since the app opened ten or more seconds ago (the window tells the app,
  at most once in ten seconds);
- no payment is on its way out;
- a window without a wallet was not touched: whoever is there is making one.

Mining is not cut off: it goes on in the app that opens next (`mining_goes_on`,
started by the program and not by the window, which may not draw on a locked
screen). A wallet without a password opens by itself there. A wallet with a
password stays shut until the password is typed, and a new reward address
takes a key that is behind it. So before it starts again the app has the
wallet make 100,000 reward addresses and leaves them in the note
`mining-goes-on` in the data folder (from 0.2.32; `Carried`). The app that
opens next reads the note, deletes it, and mines for the shut wallet: each
block it finds names the next of those addresses, and after the last the first
again, which only then tells that two blocks are one miner's. When the
password is typed the mining has the wallet's own new addresses again. The
key that makes addresses is never written down: whoever reads it sees what the
wallet receives, and an address shows nobody anything. The note is trusted
like every other file of the app's folder: whoever can write there can also
replace the program. An app of 0.2.31 leaves no addresses, and does not take
an update by itself while it mines for a wallet with a password.
Then it does what the press does. On a Mac it first asks whether this user may
write the app's folder: where the app was put in Applications by another user
the update needs an administrator's password, and that box only comes up at a
press. A version the app put in its place twice by itself and still does not
run (`update-tried` in the data folder) is left to the press as well, so an
update that does not hold cannot start the app over and over. After a try that
failed the next is a minute later, twice as long each time.

**What an app takes.** Only a file with a signature of the update key, whose
public half is in `app/src-tauri/tauri.conf.json`. The signature also names
the version it was made for (`requireSignedVersion`), and an app refuses a
file offered under another version number: whoever can change what the site
serves cannot pass an old release off as a new one. The answer itself is not
signed, so the site can hide an update or offer one twice; it cannot make an
app take anything the key did not sign for that version. The check is made by
`tauri-plugin-updater` (minisign, an Ed25519 signature).

**The update key.** Kept by the people who make the releases, locked with a
password. It is not in this repository and on no build server: an installer is
signed after it is built. Whoever holds the key and can
change what `dahba.cash` serves can give every installed app a program of
their choosing without a press, which makes it the most sensitive
secret of the project after a seed phrase. If it is lost, installed apps can
no longer be updated by themselves or by the button: a release under a new key has to be
downloaded by hand once.

**What it does not do.**
- It is not quantum-safe: an Ed25519 signature, like the HTTPS it is fetched
  over. The addresses and the mining are; this is the weaker link until the
  updater can check a hash-based signature too.
- The question goes straight to `dahba.cash`, not through Tor: the site sees
  the address of a computer that runs the app. The switch is there for whoever
  minds.
- It does not force anything. A change of the rules still needs every node on
  the new version before the block it starts at.
- On a Mac the app has to stand where its owner can write, which is the
  Applications folder for most. Opened straight from the disk image it cannot
  replace itself and says so.

**Tested.** `app/e2e/update.sh` (Mac) and `app/e2e/update.ps1` (Windows, in
the Windows run) start a copy with an older version number that asks a test
address, press "Update now" in it through the test hook, and look at what
stands in its place: the newer version, without the hook, open again by
itself, the wallet file kept. On a Mac the same script offers a file with one
bit changed and a file signed for 0.1.1 but offered as 0.9.9: both are
refused and the app stays as it was. For 0.1.1 a copy numbered 0.1.0 also
took the update from dahba.cash itself. Not shown yet on Windows: the wallet
on screen after the update (the installed copy came up in another data folder
than the test's; in a person's hands both copies use the same one).

### Newer screens without a new program

A new program has to be built for each kind of computer, and the Windows one
alone takes the better part of an hour. Most changes are to the screens: the
page the window shows, its script and its styles (`app/src`). Those reach an
installed app as one small file, a *screens pack*, about a minute after the
change is written (`app/src-tauri/src/screens.rs`).

- **What it is.** The built screens folder in one file, which names the
  version of the program it was made for and a number that counts up:
  `screens-0.2.3-4.json`. Beside it `screens.json`, in the form of
  `latest.json`, offers it under `0.2.3+4`.
- **Offered.** When the app asks for a newer version and there is none, it
  asks `screens.json` in the same folder. A pack for its own version with a
  higher number than the screens it shows is a "small update": the sidebar and
  Settings show "Update now" as for a whole version. Opening Settings asks at
  once, unless asking is switched off. Nothing is taken without a press.
- **Taken.** A press fetches the pack, checks it, keeps it in the app's data
  folder (`screens/`) and loads the page anew. The program runs on: the node,
  the wallet and the miner are not touched, and mining goes on.
- **Checked.** With the update key, like a whole version: the signature is
  over the whole file, and the file itself names the version and the number,
  so a pack cannot be given to another version or passed off as a newer one.
  The kept pack is checked again every time the app opens; one that fails, or
  that was made for another version, is deleted. Nothing new is trusted: who
  can sign a pack can sign a program.
- **Cannot leave the app without screens.** A page shown from a pack has to
  report to the program within a minute (`screens_ready`, sent once the first
  screen is up). If it does not, the program goes back to the screens it was
  built with and never takes that pack again.
- **One page, one set of files.** Which screens a run starts with is settled
  before the window gets its first file, and a pack on screen answers for
  every file: a page is never put together from two sets.
- **What needs a new version all the same.** Anything the program takes part
  in: a new command, a changed answer, the node, the miner, the wallet's
  files. The release tooling makes no pack when a Rust file or the
  app's packages changed since the commit the released program was built
  from.

**Tested.** `app/e2e/screens.mjs` (Mac, and Windows in the Windows run) opens
a test copy that asks a test address, where its own screens are on offer with
a mark on the page. The small update is offered and one press shows the
marked screens with the app running on; opened again, the app shows them from
the start; a pack whose page is empty is taken, then dropped by the app after
a minute for the built-in screens; opened again, the app is not offered the
dropped pack. The unit tests beside the code refuse a changed pack, a pack
for another version and a pack signed with another key.

## What the apps report

Random people run the apps on machines nobody here has seen, and a problem one
of them meets can only be fixed if it can be looked up. So every app (Mac,
Windows, the wallet in a browser, the extension) has a switch in Settings,
"Share diagnostics", on until it is switched off. While it is on the app posts
short reports to one server of Dahba's own (`app/src/diagnostics.ts`; the
address is in `app/src/desks.ts`, and each build's policy names it as the one
more place its pages may talk to).

- **What is told.** That the app was opened (once a day), its version, the
  system, the language, the time zone and the network. Each thing done for the
  person as one row: a payment, a move, a swap, a combining, a wallet made or
  restored, an update, a switch of network, how long reading the chain took;
  whether it went through, how long it took, and what the app said when it
  failed. Every command that fails, the same failure at most once in ten
  minutes with a count. Errors of the page itself. Mining as a start, a stop
  and one line a day while it runs, never a row per block. On a computer, the
  end of the node's log of warnings goes with a failure.
- **What is never told.** The seed phrase, a password, a key, a balance. The
  amount, the receiver and the transaction of a payment that touches the
  private balance: such a payment is told as made or failed, and no more, so
  that no report ties an install to a private transaction on the chain. The
  figures and any transaction named in what the wallet said about it are taken
  out, and the server drops a transaction an older app still sends with one. A payment between
  public addresses is on the chain for anyone, and is told as it is there.
  Addresses and internet addresses inside error words and log lines are
  replaced before anything is sent.
- **Who it is.** There are no accounts. Each install makes a random code of
  ten letters the first time it reports, the support code Settings show, and
  reports under it. Somebody who asks for help reads the code out.
- **The server** keeps the country and the provider's name of the connection a
  report came on, and not its address: only the address scrambled with a key
  that is written down nowhere, to tell several installs on one connection.
  Reports are deleted after 90 days, and so is an install that sent none for
  90 days; the counts of a day are kept.
- **Nothing depends on it.** A report waits a few seconds for others, is sent
  once, and is dropped if it cannot be. Switched off, nothing is sent and
  nothing is kept to be sent later. The screens run for development or driven
  by a test report nowhere.
- **Tested** by `app/web/diagnostics.mjs`, which runs the screens in a browser
  against a server of its own and reads every word that was sent.

## Wallet in a browser

The same wallet as a web page, for a phone or a computer (`app/web`,
`wallet/web`; `app/web/README.md` has how to build and try it). It has no node
of its own and no mining: it talks to a Dahba node over a WebSocket.

- **Same engine, same screens.** `wallet/dahba` and the node's wRPC client are
  built as WebAssembly (`wallet/web`) and answer the commands of the desktop
  app's backend, so the page runs the desktop app's screens (`app/src`). The
  differences are marked `__WEB__`: no Network place, and a password is
  required. Below 700 pixels the places move to a bar at the bottom and windows
  stand on the bottom edge.
- **Where the keys are.** The engine runs in a worker of the page. The seed
  phrase and the keys never leave it; the page gets what the screens show.
  Nothing is sent anywhere but transactions to the node, and what "Share
  diagnostics" reports while it is on (see "What the apps report").
- **Randomness.** A new seed phrase is made from the browser's
  `crypto.getRandomValues` and nothing else (the same `new_phrase` as the
  desktop app, through `getrandom`). There is no fallback: where the browser
  cannot give random bytes, no phrase is made, and the engine does not even
  build without the browser as its source.
- **What is kept.** The wallet file (the seed phrase) and what the wallet read
  from the chain go into the browser's own database (IndexedDB), encrypted
  with the password as on the desktop (Argon2id, XChaCha20-Poly1305). The
  password is required here, at least 8 characters: what a page stores can be
  read by anyone who gets at the browser's files. Reloading the page locks the
  wallet.
- **The page's policy.** It is served with a content security policy under
  which only its own files run, and it connects to nothing but its node, the
  desk dollars come in and go out at, and the place it reports to while "Share
  diagnostics" is on; no third-party script, font or counter. The node and the network are fixed when
  the page is built, so a link cannot point a wallet at another node.
- **Proofs.** With cross-origin isolation (two headers the host sends) the
  browser lets the page share memory between workers, and proofs are made on
  several cores while the wallet goes on following the chain; pieces are then
  combined in the background as on the desktop. Without it, or where a browser
  refuses, a second build of the engine proves on one core: the wallet waits
  for the proof, and combining is done by hand in Settings.
- **Catching up.** A wallet with much to read (one restored from its seed
  phrase) reads in steps (`Wallet::sync_step`), shows its balances so far in
  between, and saves what it read every ten seconds (less often once there
  is much to save, see "Saving"), so a closed page goes on where it stopped.

Measured on an Apple M2 Max, in Chromium 151 and in WebKit 26.5 (Safari's
engine), with `app/web/e2e.mjs` on a dev network: a wallet made on a phone-sized
page is mined to, moves coins to public, pays publicly, moves coins back to
private, pays privately, and is restored from its seed phrase in another
browser profile with the same balance.

| | Several cores | One core |
|---|---|---|
| The first private payment, with building the proving key | 3 s | 24 s |
| A private payment after that (to public, to private, or private to private) | 3 s | 14 s |
| A public payment | at once | at once |
| Reading the chain after a restore | 1.6 ms a block: 23 minutes for a day of chain | 2.8 ms a block: 39 minutes for a day |

- The two browsers were within a second of each other on every proof. Several
  cores were eight workers here; a phone has fewer and slower ones, and no
  phone was measured.
- A proof cannot be put aside for another, so a payment asked for while a
  background combining is being proven waits for it: 18 to 21 seconds instead
  of 3 in these runs. Combining holds off for a minute after a payment was
  priced or sent.
- What a private payment waits for is its proof, and most of that is made
  before the press. The key proofs are made with is built when a form that can
  pay privately opens, on the other workers (about five seconds on eight,
  once for as long as the page is open). The payment is proven once its form
  has stood unchanged for 0.7 seconds (`prove_ahead`, `token_prove_ahead`).
  And of the two proofs a token's private payment carries, one for the token
  and one for the coins that pay its fee, the second is made when the form
  opens (`token_coins_ahead`): it is the same whomever the payment is to and
  whatever it is of, so it is proven on the smallest payment there is, and the
  payment has one proof left once it is typed. Measured on the released page
  with the computer busy: one proof took 4.4 s on eight workers, 7.3 s on
  three and 13.2 s on one; a payment pressed fifteen seconds after it was
  typed left 0.1 s after the press. A private payment of dollars that is one
  transaction, in the whole-way test with a miner on the same computer: 10.1 s
  pressed the moment a page was loaded, 6.6 s pressed the moment it was priced
  with the key built, 0.5 s pressed ten seconds after it was priced.
- No proof is started on the workers while the key is being built there
  (`key`): a worker that builds the key takes other work while it waits for
  its parts, and a proof it took would wait for the key that same worker is
  in the middle of building, for good. Every proof waits for the building to
  end first; a public payment has no proof and does not wait.
- A browser may tell a page fewer cores than the processor has (Brave tells a
  number between two and the true one). The engine starts four workers at
  least, and eight at most. An iPhone tells every page of four cores and has
  six, two fast ones and four slower: there the engine starts six
  (`threadsFor` in `app/web/worker.ts`). Measured on an iPhone, one proof of
  one action: 2.0 s on four workers, 1.8 s on six.
- The library that makes the proofs is a copy kept in `vendor/halo2_proofs`,
  with two steps of making a proof done with less work
  (`vendor/halo2_proofs/DAHBA.md`): the circuit's gates are worked out over
  the rows once for each different part of them, where each part was worked
  out wherever it stood (3,285 multiplications a row, of which 1,085 are
  different ones), and the generators of the opening proof are folded with one
  multiplication of many points by one scalar. The proof that comes out is the
  same bytes, which a test holds it to, and checking one is as published.
  Measured in Safari's engine told of four cores, on six workers as on an
  iPhone: one proof of one action 0.89 s before and 0.57 s with the two
  changes; a swap of private dollars pressed on a page just loaded 2.5 s and
  2.0 s. As a program of the computer itself, on six threads: 343 ms and
  234 ms.
- A day of chain is 864,000 blocks. The reading times are from a chain of
  60,000 blocks (20,000 for one core) with one reward each and nothing else,
  made on a local test network without proof of work; blocks with payments in
  them take longer. A wallet that is opened every day reads a day; only a
  restore reads everything, and "Not done yet" has how that gets short.
- The engine is 4.9 MB (1.9 MB as sent, compressed), in each of its two builds.

What it needs from a node is in `app/web/README.md`. Not done: a page that
installs like an app and works offline, a way to remove a wallet from a browser
without clearing the site's data, and running it on real phones (it was run at
a phone's screen size on a Mac).

## Wallet as a browser extension

`app/ext` packs the browser wallet as a Chrome extension (Manifest V3); `app/ext/README.md` has
its parts, what it asks the browser for, and how it is built and tested. The engine is the browser
wallet's, unchanged, and runs in one hidden page of the extension, which the popup, the side
panel and a tab all talk to: one wallet, one connection to the node, and a proof goes on when the
popup closes. The wallet locks itself after a time without a press (15 minutes at first; 1 minute to 7 days, or never, in Settings). The
extension reads and changes no website and connects to nothing but its node. The one thing it
puts into a page is a script that lets the sites its manifest names ask the wallet
(`app/ext/README.md`, "Websites").

## Launch

The main network's first block is in `consensus/core/src/config/genesis.rs`. It
was made on December 5, 2026 and carries the hash of Bitcoin block 978,896. Its
difficulty (about 131,000 hashes a block) holds for the first 6,000 blocks; the
difficulty window needs that many before it adjusts.

An earlier chain, started on November 14, 2026 under another reward schedule,
was given up on December 5, 2026 for the schedule in "Supply", with a new first
block.

### Data of the chain before

A program made for this chain can open on the data of the first one: an app
that was updated, or installed over an older copy. The folder has the same
name and holds other blocks. A main network node does not use such data. The
data folder says which first block it belongs to (`first-block`, written by
the node); a folder that says another one, or that has no such file and does
not hold this chain's first block, is moved to
`datadir-of-another-first-block-<number>` beside it, and the node starts at
its first block. Nothing is deleted and nobody is asked
(`create_core_with_runtime` in `kaspad/src/daemon.rs`, test
`daemon_sets_aside_data_of_another_first_block`). Tried on a copy of the first
chain's 808 blocks: moved aside whole, and the node stood at this chain's
first block. A wallet's own records need no such step: a wallet whose last
block the node does not know goes back to what it put aside, and failing
that reads the chain again from the first block.

### The first blocks are fixed

A young chain has little work in it. Without more, anyone with
more hashing power than went into it could mine another chain from the first
block, and a node takes the heavier one. Worse, a block mined beside one of the
first 600 would be paid the launch reward too: 6,650,000 coins for every such
block, on top of the supply.

So the node names the 602 blocks (`consensus/core/src/config/launch_chain.rs`,
`Params::launch_chain`), and a block with the blue score of one of them is
valid only if it is that block. Every other block then has all 602 in its
past. That fixes the number of blocks paid the launch reward at 600 for good,
and with it the supply under 21 billion: the room the schedule leaves for a
block beside the end of the launch phase is not used.

A pruning proof lets a node skip the very headers this is checked against. So
a proof is taken only if it leads through a later block of the chain that the
node names; see "Joining after the first blocks are gone".

`cargo test --release -p dahba-app -- launch_rehearsal --ignored --nocapture`
rehearses the launch in a folder of its own, on a test network of the same
rules with real work: a new wallet, 610 blocks, the balance, and the count of
blocks that were paid the launch reward. `main_network_keeps_its_first_blocks`
(run the same way) starts a new main network node and has it turn down a first
block of its own.

### Joining after the first blocks are gone

Nodes drop old blocks. From then on a new node cannot read the headers from
the first block: it takes a pruning proof (a short chain of headers that
carries the work of the whole chain) and the state at the pruning point. With
that it never sees the 602 fixed blocks, so the list above cannot be checked.

The node therefore names later blocks of the chain as well
(`Params::checkpoints`, `consensus/core/src/config/checkpoints.rs`). Whoever
puts a block there has run a node that read every header from the first block
up to it. A proof is taken only if every named block is among the past pruning
points that come with it (`MissingCheckpoint` otherwise). That list is tied
together from its newest entry down: the headers above a pruning point carry
it, which the node checks, and each pruning point's header carries the ones
before it. With the first blocks fixed and no block named, no proof is taken
at all (`NoProofsOnThisNetwork`). On the main network the first
pruning point (the chain block at blue score 432,000, `9d5dc7f7...845b`) is
named since December 7, 2026.

What this gives, and what it does not:

- A chain that was mined from the first block beside the real one, however
  much work it has, is not taken by a new node: its past pruning points do not
  hold the named block.
- A node that reads headers from the first block (any node that joins before
  the first pruning) checks all 602 itself and needs no named block.
- A new node that takes a proof trusts the named block and the work shown on
  top of it, the way a new Kaspa node trusts the work. A peer that forges a
  whole chain claiming the named block can mislead a node that hears from
  nobody else. A node that is in step with the network is not moved by a proof:
  it refuses one that goes against its own finality point.
- A node that took a proof has no block of before the pruning point it joined
  at, also where it keeps every block from there on (the app's node does). It
  mines like any other. A wallet restored from its phrase cannot read the
  chain on it, so the app asks its node whether it holds the chain from the
  first block (`holds_the_chain_from` in the wallet crate, `own_node_is_whole`
  in the app), and where it does not, the wallet reads and pays through the
  network's always-on node for good, as it does while the app's node fetches.

### The proof and the count of block levels

A pruning proof is small because blocks stand at levels. A block's level is a
figure (`Params::max_block_level`) less the bits of its proof of work hash, so
half the blocks of one level reach the next, and the proof takes some two
thousand headers of each level in place of the chain. That holds only where
the figure stands above the bits of the target: every block then starts at a
level well above 0, and the levels above it fill.

The main network began with 225, the figure of Kaspa's main network, whose
target has some 190 bits. Its own has 230 to 240. One block in thousands was
above level 0, the levels above stayed all but empty, and the rule that ties
each level to the one above it (a level's headers reach back to the block a
thousand deep in the level above) took level 0 back to the first block: the
proof was every header of the chain. No node could build it in the time a
joining node waits, so no node could join through a proof at all.

From DAA score 3,000,000 a block's level is counted from 250
(`Params::more_levels_activation`, `MORE_LEVELS_FROM`), as on the test
networks from their first block. Blocks under that score keep the level they
had. What follows from it:

- A level is not written in a header. A block names its parents at every level
  it knows of, and those follow from the levels of the blocks before it
  (`ParentsManager::calc_block_parents`). So the first blocks from the switch
  on, whose parents are all under it, are the same under both counts, and
  every block built on them differs: a node of an older build turns it down.
  The change splits the network like any change of the rules, and a node that
  was left behind starts over by itself once it runs the present build
  (`consensus/src/consensus/other_rules.rs`).
- The proof of a pruning point becomes small once the level above level 0 has
  a thousand blocks from the switch on under that pruning point, which is as
  soon as the pruning point has moved past the switch. Until then a proof is
  refused as before (`MOST_HEADERS_OF_A_PROOF_LEVEL`).
- In a proof every header's level is counted from the figure of its own
  height (`PruningProofManager::level_of`), and the work a level stands for is
  counted from 250 for all of them, which is never more than the work a block
  of before the switch did to stand at that level.
- A node that does not keep every block starts to prune at the same time: it
  prunes with the proof in hand, and had none before.
  The always-on nodes read the chain from the first block and keep all of it.

**What has to be done, and when.** Blocks are counted by blue score, which on
a chain mined one block on another is the block count.

| Chain reaches | What happens |
|---|---|
| 432,000 (12 hours of blocks) | The first block that can be named exists: the first chain block at or past 432,000. It will be the first pruning point after the genesis block. |
| 864,000 (24 hours) | That block can no longer leave the chain. Name it: see below. |
| 1,512,000 (42 hours) | It becomes the pruning point and nodes drop what is before it. From here a node that names no block cannot join. Nodes that were already running are not affected. |

To name it: copy the chain folder (`cp -c -R`, without `tor`), run
`DAHBA_CHAIN_COPY=<copy> cargo test --release -p dahba-app -- print_checkpoint --ignored --nocapture`,
put the printed line into `CHECKPOINTS`, build and hand out that build. One
named block is enough for good: every later proof carries it. A newer one may
be added with any release, none may be taken out.

Tests: `launch_chain_test` (a proof is refused without a named block and
looked at with one; past pruning points without the named block are refused)
and `a_new_node_joins_through_a_named_block`, where real nodes run a network
that prunes after a few hundred blocks: of three new nodes with the same fixed
first blocks, the one that names the right block joins through a proof and
mines on, the one that names none and the one that names a block that is not
on the chain stay at the genesis block.

## Supply

21 billion coins, all of them mined. The reward schedule has three parts:

1. **Launch phase.** The first minute of blocks (600 of them) each pay
   6,650,000 coins: 3.99 billion in all, which is 19% of the supply.
2. **The first table, up to block 2,060,000.** After the launch phase the
   reward was 53.88 coins a second (5.39 a block), on a table that cuts it by
   10% once a year. The main network was paid by it for its first two days or so.
3. **The lower reward: a thirtieth less every year.** From DAA score 2,060,000
   on (December 8, 2026) the reward is 17.95 coins a second (1.79 a block). It
   stays the same for a year and is then cut by a thirtieth, once a year, the
   years counted from the end of the launch phase, until it reaches zero 546
   years later. This pays what is left of the other 81%.

Why the change: the first table paid a third of all mined coins in four years,
which is a great many new coins for a young network's buyers to take up, and
the dollars a miner gets for them were set by that, not by what mining costs.
The lower reward gives out the same coins over a far longer time: half of the
mined coins are out after 20 years, where it was under 7.

| Time since the first block | Share of the supply paid out | Reward a block |
|---|---|---|
| 1 minute | 19% | 6,650,000 |
| 1 month | 19.3% | 1.79 |
| 2 months | 19.5% | 1.79 |
| 3 months | 19.7% | 1.79 |
| 6 months | 20.4% | 1.79 |
| 1 year | 21.7% | 1.74 from here |
| 2 years | 24.3% | 1.68 from here |
| 3 years | 26.9% | 1.62 from here |
| 4 years | 29.3% | 1.57 from here |
| 5 years | 31.7% | 1.52 from here |
| 10 years | 42.3% | 1.28 from here |
| 15 years | 51.3% | 1.08 from here |
| 20 years | 58.9% | 0.91 from here |
| 30 years | 70.7% | 0.65 from here |
| 50 years | 85.1% | 0.33 from here |
| 100 years | 97.2% | 0.06 from here |

- The schedule counts blocks, not days: if nobody mines, it waits.
- It pays 20,989,962,419 coins, which is 10,037,580 short of 21 billion: 6,660,010
  on purpose, and 3,377,570 because the switch came sooner than the block the
  reward was worked out for (3,000,000). A block's reward goes by its position in the DAG, and blocks found
  at the same moment just before the reward steps down all get the higher
  reward.
- **The 21 billion cap is not guaranteed by the rules at the end of the launch
  phase.** Each block found beside the last launch block adds 6,650,000
  coins. The room covers one of them. Covering the worst case (248 blocks)
  would take 1.65 billion coins, 7.9% of the supply, out of the schedule, so
  it is not covered. The yearly steps after that are covered in full (they can
  add about 1,336 coins). No block was found beside one of the
  main network's launch blocks, and the node names them (see "The first blocks
  are fixed"): the count is 600 for good. (Worked out in
  `consensus/src/processes/coinbase.rs`.)
- No premine, no founder or development share in the rules. Genesis pays nobody
  and every coin comes from a block reward, which anyone can verify. Who mined
  a block is not on the chain: its reward goes to a private address that is
  named once (see "Private mining").
- The launch phase is two numbers in `consensus/core/src/config/constants.rs`
  (length and amount); each yearly table is one starting number in
  `consensus/src/processes/coinbase.rs`, the largest that keeps the whole
  schedule under the cap. The switch between the tables is a DAA score in the
  network's parameters (`lower_reward_activation`): a node or miner of a build
  from before it pays and expects the old reward, and is on a chain of its own
  from that block. The test network switches at a score of its own; the
  networks made new for a test never do.

## Fixed points

A mined chain is as hard to undo as the mining power behind it, and a young
network has little: whoever out-mines everybody else for a while can mine a
second chain in private from a block of some minutes or hours ago, show it,
and have every node go over to it, which undoes the payments of the chain that
was. Not for more than the finality depth (12 hours), and never against the
rules: such a chain cannot pay its miners more or spend what is not its to
spend. But a payment of an hour ago is not safe from it.

Until the network's own mining power is defense enough, one key says which
chain is the chain (`consensus/core/src/fixed_point.rs`).

- A node of the team's that holds the key signs, every two seconds, the block
  of its own chain that has ten seconds of blocks on top: "this block is
  final". Nodes pass the message on to each other (protocol version 12,
  message `FixedPoint`) and tell it to every peer as a connection opens. Ten
  seconds is more than twice the deepest change the newest blocks were seen
  to make on the main network once new blocks crossed a link whole (43
  blocks in half an hour; it was a minute while they changed 40 seconds
  deep).
- A node that holds a fixed point follows no chain that the block is not on,
  whatever work is in that chain (the search for the sink in
  `consensus/src/pipeline/virtual_processor/processor.rs`). So nothing older
  than about twelve seconds can be undone by anybody but the key.
- A node says which block it holds final (RPC call `GetFixedPoint`, API
  revision 5): whoever pays on another chain for a payment here waits until
  that block is at or over the payment's, and not for a count of blocks.
- It is a rule about which chain a node follows, not about which blocks are
  valid: a block of a chain that is turned down is stored like any other.
- **The key can end it and start it again.** A message that names no block
  takes the place of the one before, and from then on nodes follow the most
  work as on a network without a key, until a later message names a block
  again. On the signing node that is `DAHBAD_FIXED_POINTS_OFF=1` and a start;
  no release is needed either way.
- **Letting go for good is a release.** As long as the key is in the network's
  parameters (`fixed_point_key`), its holder has this say. A release that takes
  it out makes nodes deaf to such messages; bringing it back would take another
  release that miners and nodes choose to run.
- The newest message wins, by its serial (the signing node uses the time). The
  key holder could name a block that is not on the chain named before, and
  nodes would go over to it, within finality. That is the power this is, and
  why the secret key is kept like the release key: in the signing node's
  environment (`DAHBAD_FIXED_POINT_SECRET`), never in the repository or on a
  command line.
- Several nodes may hold the key. Each takes the others' messages like any
  node, so each signs only blocks on the chain of the newest one.
- A node that hears nothing keeps the last block it was told. That block only
  gets older, so it stops nothing: with the signing node down the chain goes
  on as it would without fixed points.
- A node whose own finality is against a fixed point (it followed another chain
  for more than 12 hours) is not brought back by it; its data folder is emptied
  and it fetches the chain anew.
- The signature is Schnorr over secp256k1. It does not stand against a quantum
  computer; a key holder who fears one ends the fixed points or changes the key
  by a release.
- A miner with most of the power who builds a chain against the fixed point
  that takes in the honest blocks as it goes could make every search for the
  sink walk that whole chain. The search stops looking under chains it turned
  down after 256 blocks and stays with the sink it had
  (`FIXED_POINT_SEARCH_DEPTH`): slower to see the newest honest block in that
  case, never on the other chain.

The main network and the test network each have a key. The networks made new
for a test share one whose secret is in the code (`LOCAL_FIXED_POINT_SECRET`),
so that a test can start a signing node.

Tests: `fixed_point::tests` (the message and the cell),
`a_chain_without_the_fixed_point_is_not_followed` (a node with a chain twice as
long shown to it: stays, is let go, follows the most work, is brought back),
and with real nodes `a_longer_chain_mined_in_private_is_not_followed`.

## Mining

Proof of work with Dahba's own algorithm: Kaspa's kHeavyHash with its last step
swapped.

1. The header is hashed with cSHAKE256, with the nonce (as in Kaspa).
2. The result is multiplied by a 64 by 64 matrix made from the header (as in
   Kaspa).
3. The product is hashed with BLAKE3, keyed with `DahbaHeavyHash`. Kaspa uses a
   second cSHAKE256 here.

What that gives:

- Machines built for Kaspa (ASICs) have no BLAKE3 in them and cannot mine
  Dahba. A test shows that nonces which solve Kaspa's puzzle do not solve
  Dahba's.
- Graphics cards can mine it, and every graphics-card miner already has both
  hash functions, since Kaspa-style coins use one or the other.
- No hash power can be rented for it, because no other coin uses this
  combination.
- A node checks a block's proof of work in microseconds, which ten blocks a
  second needs.
- It is not ASIC-proof. If the coin is worth enough, machines can be built for
  it, as they were for Kaspa. Changing the algorithm again would then be a
  network upgrade.

The algorithm is `consensus/pow` (`Matrix::heavy_hash`) and
`DahbaHeavyHash` in `crypto/hashes`; a test there carries a fixed answer for
anyone building a miner.

There are two miners. The processor miner is built into the pool bridge
(`bridge/`, Kaspa's stratum bridge, which also serves outside miners):

```
cargo build --release --bin dahbad --bin stratum-bridge --features kaspa-stratum-bridge/rkstratum_cpu_miner
dahbad --devnet --enable-unsynced-mining
stratum-bridge --mine-when-not-synced --internal-cpu-miner --internal-cpu-miner-address dahbaminedev1... --internal-cpu-miner-threads 4
```

The address is the wallet's mining key. A test network also takes one of its
private addresses (`dahbadev1z...`); the main network does not (see "Private
mining"), and a public address is refused everywhere.

`--enable-unsynced-mining` and `--mine-when-not-synced` are for the first node
of a network, which has nobody to sync with. Checked on a fresh development
network: four processor threads found about three blocks a second and the node
accepted them.

The graphics-card miner is `miner/` (`dahba-miner`): Kaspa's open-source miner
(tmrlvi/kaspa-miner, MIT / Apache-2.0) with its last hash swapped for BLAKE3, in
the processor code and in the OpenCL kernel. It is a workspace of its own and
takes its work from the bridge, like any outside miner:

```
cd miner && cargo build --release
dahbad --devnet --enable-unsynced-mining
stratum-bridge --mine-when-not-synced
miner/target/release/dahba-miner --opencl-enable -a dahbaminedev1... -s 127.0.0.1:5555
```

Every nonce a card finds is checked on the processor before it is sent, and
the miner's test holds the same fixed answer as the node's. `miner/README.md`
has what was changed and what was taken out (the direct-to-node mode, the dev
fee, the CUDA plugin).

Checked on a fresh development network with the miner on a Mac's graphics chip
(Apple M2 Max, about 140 million hashes a second, some fifty times one
processor thread): in 60 seconds it found 891 blocks, the node accepted all of
them and 889 were confirmed in the chain, with no stale or refused shares.

Two things had to change for a miner behind the bridge to work on a young
network, where a block is easier than any share difficulty Kaspa's bridge was
built for:

- The bridge never asks a miner for a share harder than a block
  (`share_diff_cap` in `bridge/src/hasher.rs`). A miner reports only what meets
  its share target, so with the old floor of difficulty 1 it found blocks and
  threw them away: one block every 15 to 30 seconds where the same card now
  finds 15 a second.
- The miner looks for new work after every find. Kaspa's miner skipped that
  look after a find, which never showed while finds were rare; here it kept the
  card on one block for good.

## Smart contracts

No virtual machine is added to layer 1. The base already verifies zero-knowledge
proofs in script and commits to per-application transaction lanes, which is
Kaspa's own route: programs run off-chain, layer 1 orders their inputs and checks
a proof of the result. An EVM (via the `revm` crate, MIT) can be run this way as
a rollup with existing Ethereum tooling. This keeps layer 1 fast, and keeps the
door open without a second execution engine inside consensus.

**One kind of proof: Groth16.** Kaspa's script engine verifies two kinds, named
by a tag byte in the script. The second, RISC Zero's succinct proofs (tag
`0x21`), is refused here. RISC Zero's advisory GHSA-g6qg-9j8p-7j87 (critical,
November 11, 2026) lists the circuit that verifier checks among the faulty
parts: one of its operations is under-constrained, so "a prover could alter
the claim digest they compute". A proof of that circuit no longer shows that
the program it names was run, and a coin locked behind one cannot be counted
on to stay locked. Kaspa keeps the tag for the scripts already on its chain,
marks it vulnerable and calls its copy of the circuit unsound
(`kaspa-r0-recursion-legacy`). Dahba has no such script, so the engine refuses
the tag outright, with no switch:

- The refusal is in `ZkTag::try_from`
  (`crypto/txscript/src/zk_precompiles/tags.rs`), the one place the tag byte of
  a script is read. No byte reads as the refused kind.
- A spend that names it fails, as a script, behind a script hash, in the
  mempool and in a block, though the proof it carries is one the verifier
  accepts (`engine_refuses_a_valid_r0_succinct_proof`,
  `refuses_a_valid_stark_proof`). Taking the refusal out makes those tests
  fail.
- What such a script is charged up front is unchanged (the price of the
  dearest proof), so no other spend is priced differently.
- The verifier is still in the tree, to follow Kaspa's code, and no script
  reaches it. Its own tests call it past the engine. A repaired verifier would
  come back under a new tag, as a rule change.
- No block of the main network's chain so far names the tag.

A Groth16 proof is checked against a key the script itself names, so such a
script is as sound as the circuit behind its key. RISC Zero's own Groth16
wrapper had the same fault: a script that uses it must name the key of the
repaired circuit (`risc0-groth16` 3.0.6 or newer, which the script builder in
`crypto/txscript/zk-sdk` is built with).

This is a rule change against the builds of December 4, 2026 and earlier: they
accept the refused kind. Every node has to run a build with this change.

## Tokens with a private side

**On since DAA score 1,270,000 on Mainnet (December 7, 2026)**, and from the
first block on Testnet. See "The switch" below.

A token on this chain is a covenant id (KIP-20): the chain tracks which outputs
descend from a launch transaction, and the script on those outputs says what a
holder may do with them. A public token needs no rule of the chain's own;
`testing/integration/src/toy_token.rs` is one, with its tests. What a script
cannot do is hide who holds a token and how much. That takes the shielded pool,
and it is the rule change described here:

**Every token has a shielded pool of its own, named by the token's id.** It runs
on the same proofs, the same circuit and the same addresses and keys as the
coin's pool. Nothing cryptographic is new.

What a private payment of a token shows: which token it is (the pool's name is
in the clear), and nothing else. No sender, no receiver, no amount. Moving a
token into its pool or out of it shows the amount moved, as shielding coins
does.

### Layout

A transaction on the subnetwork `SUBNETWORK_ID_SHIELDED_POOLS` carries a list of
bundles, each for one pool (`consensus/core/src/shielded.rs`):

```text
bundle count (1) | bundles: pool (32) | bundle (the layout of a shielded transaction's)
```

The coin's pool is named by 32 zero bytes. The names rise strictly, so no pool
comes twice, a list can be written in one way only, and the coin's bundle, if
there is one, comes first. Only the coin's bundle moves coins; the value balance
of a token's bundle counts that token. So one transaction can pay a token
privately and take its fee out of private coins: such a transaction has no
public side at all. The old layout (one bundle, the coin's) stays valid as it
is.

### What keeps the pools apart

- **Its own tree and its own roots.** A note is held to its pool by the tree it
  is in. A spend is proven against a tree root, and a root is looked up among
  the roots of the bundle's own pool only (`pool_anchor_outpoint`). A note of
  the coin's pool, or of another token's, has no root there. This is what stops
  private coins, or a token anyone can launch, from being spent as some other
  token.
- **One set of spent notes for all pools.** A note's nullifier is recorded once,
  whichever pool it was in, and may not come twice in a transaction's bundles.
- **The empty tree's root counts in every pool.** No note is in an empty tree,
  so nothing can be spent against it. It is what a bundle that only pays into a
  pool names.
- **One signed hash.** Every bundle of a transaction signs the same hash, which
  covers all of them and the pool each is for (`shielded_sighash`). None can be
  changed, left out, or moved to another pool under the others' signatures.
- **Its own balance.** A pool never pays out more than was paid into it,
  whatever the proofs say, token by token (`Pools::apply`).

### The token rules on what goes in and out

The chain knows a token's pool. It does not know what a public holding of the
token is; that is in the token's script. So the two are tied together like
this:

1. A bundle that moves a token into or out of its pool (a value balance other
   than zero) is valid only in a transaction that spends an output of that
   token (`check_token_pool_moves`). The token's script therefore runs, and
   rules on the move.
2. The script reads how much the transaction moves with a new opcode,
   `OpCovPoolBalance` (0xf8): given a pool's name, it pushes what this
   transaction takes out of that pool (negative when it pays in, zero when it
   does not touch it, and always zero for the coin's pool).
3. A pool is opened by the first bundle that pays into it. Before that it takes
   no bundle at all, so nobody can make the chain keep records under names that
   are no token's.

**What a private holding is worth is the token's business.** A token whose
script never asks about the pool lets any holder write private notes of it that
can never come out again: a side ledger, harmless to everyone else and worth
nothing. A wallet must show private holdings only for tokens whose rules it
knows.

### A token that can go private

`pool_token_rules` in `testing/integration/src/toy_token.rs` is the toy token
with one more idea, in 382 bytes of script (the plain one is 269):

- **A reserve** is a holding whose owner is the token itself. It stands for the
  tokens that are private right now. Anyone may spend a reserve, no signature
  asked, because the next two rules leave nothing to take.
- **The reserves move with the pool.** What the reserves of a transaction hold
  going in, less what they hold going out, is exactly what the transaction takes
  out of the pool. Making tokens private moves them from a holding into a
  reserve. Taking them public moves them back out, and only the owner of
  private tokens can make the pool pay.
- **The coins a reserve sits on stay under the reserves.**

So the reserves always hold what the pool holds, and the public holdings and the
reserves together are the supply. Limits of the toy: one or two token inputs
and one or two token outputs a transaction; a move out needs a reserve (or two)
holding enough, and two moves out that pick the same reserve in the same block
are a double spend, of which one waits. It is a script anyone could publish, not
a rule of the chain, and it has had no outside review.

### The tokens in use

The toy shows the idea alone. Every token a wallet launches or shows follows the
rules in `wallet/dahba/src/token.rs`, 903 bytes of script that are the same for
all of them. The head of that file has them in words. They are the reserves
above, and besides:

- **The owner is an address**, any kind of it, the quantum-safe ones included. A
  holding moves in a transaction that spends coins of that address, so the keys
  that hold a wallet's coins hold its tokens.
- **A market** is a holding that nobody owns, which trades the token against
  coins at a price its script checks. The script works the price out with a
  second new opcode, `OpMulDivMod` (0xf7): given a, b and c it pushes a * b / c,
  the whole part and the remainder, with the product kept in 128 bits.
  `wallet/dahba/src/market.rs` has the same sums in plain code. There are two
  kinds of market, and `token.rs` says what whoever launched one may do with it.

These are scripts too, not rules of the chain, and have had no outside review.
The first such token on Mainnet is USDC. It stands for USDC that its keeper holds
on Solana and Base (`keeper/`).

### In the UTXO set

Like the coin's pool, a token's pool is records no transaction can spend:

| Record | Key | Meaning |
|---|---|---|
| Tip | the pool's name and its own contents | tree frontier and how much of the token the pool holds |
| Pointer (four) | the pool's name | where the tip record is: its id, 64 bits in each record |
| Anchor | the pool's name and a tree root | spends in this pool may be proven against this root |

They hold no coins (the amount of every one is zero), so the sum of all UTXO
amounts is still every coin in existence. Reorgs, the header commitment, pruning
and sync come with the UTXO set, as for the coin's pool; there is no new store.
A pointer says its 64 bits in the DAA score field of its entry and in nothing
else, because that field is how the code that carries UTXO sets through reorgs
tells two entries at one outpoint apart.

### The switch

`token_pools_activation` in the network's parameters: a DAA score from which
lists of bundles, `OpCovPoolBalance` and `OpMulDivMod` are valid. Before it all
three are turned down exactly as before the change, by the same error, and a
list before any proof is looked at (a block: first thing in the body checks; a
transaction at a node: before anything is looked up). The score is 1,270,000 on
Mainnet (`TOKEN_POOLS_FROM`) and the first block on every other network.

It was a rule change: a miner, node or wallet of a build that does not name the
score is left behind on the first block that holds such a transaction. This
section's code has had no outside review.

### In the wallets

The wallet engine (`wallet/dahba/src/tokens.rs`) follows every token under the
rules in use: the wallet's own holdings, every reserve and market, and for each
pool its tree and the wallet's notes in it. It believes no sender. It works a
token's id and the script of each holding out again, and keeps only what comes
to what the chain has. A token under other rules it does not show. A wallet made
new takes the reserves, the markets and the trees as they stand from its node
(`chain_place.rs`; `placer/` writes them there) and reads on from that block.

The apps show one token, USDC, with a public and a private balance: send,
receive, move between the two, and swap for coins. Through the extension the
launchpad's website can list every token that trades, launch one and trade; the
wallet asks the person each time before it sends (`app/ext/README.md`,
"Websites").

### What it costs

Measured with the toys by `toy_token_in_the_script_engine` and
`private_token_in_the_script_engine` (weight; a fee is paid by weight, and a
plain payment weighs 2,049):

| Transaction | Weight |
|---|---|
| A public token payment | 4,095 |
| Tokens into the pool, fee from public coins | 93,379 |
| Tokens out of the pool, fee from public coins | 93,310 |
| A private token payment, fee from private coins (two bundles) | 178,435 |
| Tokens out of the pool, fee and the new holding's coins from private coins | 180,951 |

The toys' private token payment is two bundles of two actions each, so it
weighs twice a private coin payment, and a block has room for two of them (ten
blocks a second). A wallet's weighs less where one note pays its fee: one
action for the fee and two for the payment ("The size of a proof").

The toys' coins are at addresses that are a key alone. A wallet's address asks
for a hash-based signature as well, and that is most of what its public payments
weigh (see "Speed"): a swap on Mainnet weighs about 18,600.

### Tested

- `token_pool_through_blocks` (`testing/integration/src/shielded_tests.rs`):
  the switch on the main network's rules, the records, the rule that ties a
  move to an output of the token, a pool before it is opened, a double spend in
  parallel blocks, two moves in one block, and a reorg that undoes it all.
- `private_token_tests.rs`: the token that can go private. Its story in the
  script engine alone (8 honest steps, 6 cheats the script refuses, 7 it cannot
  see); every check of the script taken out in turn, which lets through exactly
  the cheats it is there to stop; the story through a node with real proofs,
  each honest step at the node's door or mined straight into a block, each of
  the 13 cheats refused at the door for the reason named and changing nothing
  when a miner puts it in a block; and two nodes, of which the second joins
  from the pruning point's UTXO set and takes a move out of a pool it never saw
  anything go into.
- The seven cheats a script cannot see, and what refuses them: private tokens
  spent as coins (twice: in the old layout and in a list), private coins spent
  as tokens, and one token's private notes spent as another's (the roots of
  another pool); tokens paid into a pool by a transaction that spends none of
  the token; a pool nobody opened; private tokens spent twice.
- Each rule that guards value was taken out in turn, to see what gets through.
  With the roots of every pool in one place the chain accepts private tokens
  spent as coins and private coins spent as tokens. With the roots of all
  tokens' pools in one place (the token's name left out) it accepts one token's
  private notes spent as another's. Without the rule that ties a move to an
  output of the token it accepts tokens paid into a pool by a transaction that
  spends none. Each time `private_token_through_a_node` fails at that cheat.
- The tokens in use: every check of their script taken out in turn
  (`the_rules_take_what_they_allow_and_every_check_stops_its_cheat` in
  `wallet/dahba/src/token.rs`), and a wallet, a market, the market of a token
  like USDC and its keeper, each through a node (`wallet_tokens`,
  `market_through_a_node`, `pool_through_a_node`, `keeper_through_a_node`).
- Unit tests beside the code: `a_token_pool_is_a_pool_of_its_own`
  (`shielded/src/tests.rs`), `pool_balance_introspection`
  (`crypto/txscript/src/opcodes/mod.rs`), `token_pool_records`,
  `a_token_pool_is_opened_by_paying_into_it`,
  `a_list_of_bundles_waits_for_token_pools`.

## The test network

A second public chain, for trying things out: the main network's code and
rules, coins that are worth nothing. Its parameters are `TESTNET_PARAMS`
(network `testnet-10`); addresses begin with `dahbatest`. Three things differ
from the main network: tokens with a private side are on from its first block
(`token_pools_activation`), it has its own first block and ports (peers
26211, wRPC 27210), and every block still pays its rewards by itself (a quiet
test chain finds a block a minute, and a payout every 6,000 blocks would be
days away).

### Its server

One hosted machine runs the network's always-on node
and its miner. Apps find the node by the name in the parameters' seed list,
`testnet-seed.dahba.cash`; the browser wallet and the extension connect to
`wss://testnet-node.dahba.cash`.

Other proof-of-work chains keep a test network going by somebody mining it
around the clock. At ten blocks a second that is 2.5 GB of chain a day, used
or not (868 MB after the main network's first eight hours). So the built-in
miner of the pool bridge has a second way to work,
`--internal-cpu-miner-block-when-needed-secs N` (`Demand` in
`bridge/src/rkstratum_cpu_miner.rs`):

- A payment waits at the node: it mines until that block and two more are on
  the chain, so the payment counts for a wallet that stays a little behind the
  newest block.
- Nothing waits: one block every N seconds. The server runs with 60. A node
  calls itself in step while its newest block is younger than about ten
  minutes, and a wallet's node that is not in step does not mine.
- A block from anybody else counts like its own: while people mine the test
  network, this miner adds nothing.

Between blocks it hashes nothing. The machine has two nodes, the miner's own
beside the public one, because a node of a public network also wants a peer
before it calls itself in step, and a test network is often alone with its
server.

Test coins come from mining in the desktop app, as on the main network. At a
quiet chain's difficulty a block is found at once.

A test network is started over when its chain has grown too large or its
rules change: a new first block in the code, a release of the apps, a fresh
volume on the server. Balances and tokens on it are gone then.

### The switch in the apps

Settings has "Testnet" in every app, and the network's name in the frame
("Mainnet", "Testnet") is a press that shows one button, "Switch to" and the
other one's name (`NetworkLine` in `app/src/App.tsx`). Both do the same. The
screens say "Mainnet" and "Testnet", never "Main network" or "Test network".
The wallet is the same on both
networks (one seed phrase, one password); what it has read of each chain is
kept in a file of its own, so the balances never mix.

- **Desktop app.** The pick is saved in `settings.json`, for the next start
  too, and the app goes over in its open window (`Running::switch` in
  `app/src-tauri/src/main.rs`): mining ends, the wallet's reading is saved,
  the node of the network that is left is stopped, and once it is gone from
  memory the other network's node is started in the same process, with the
  wallet open on it if it was open (its key never leaves memory; no password
  is asked). The two nodes never run side by side: they share what the system
  lets one program open, and a switch back starts a node on the first one's
  files. A switch takes about 0.6 s. Should the node
  that is left still be held after 20 s, the app starts again on the picked
  network instead. The node keeps each
  network's chain in its own folder under `node/`, the wallet's reading is
  `wallet-cache-3-testnet.dahba`, and one node to stay with is named in
  `peer-testnet.txt`. Everything else is as on the main network: the node
  hides its address behind Tor, keeps every block, and mines once it has the
  chain. It also has the test network's own always-on node to ask
  (`server::TEST_NETWORK`), as on the main network: it mines through that node
  while it fetches the chain, and whenever its own blocks did not get there.
  `DAHBA_NETWORK=test` still starts the test network that lives on the
  machine alone, and such a copy shows no switch.
- **Browser wallet and extension.** Built with two nodes, the main network's
  and the test network's (`VITE_DAHBA_TEST_NODE`); the pick chooses between
  them and is kept in the browser (`app/web/network.ts`). The page, or the
  extension's engine page, starts again on the pick. The extension then asks
  for the password; the web wallet is open at once where it is kept open for
  a time (`app/web/keep.ts`).
  The content security policy names both nodes and nothing else. The engine
  already kept one reading for each network (`cache-3-<network>`).

Payments that were on their way are forgotten when the wallet goes to the
other network: they belong to the network that was left, and show in the
activity there once a block has them.

Tested in the app's own window (`app/e2e/wallet.js`, phase "network"), in a
real browser for the page and for the extension (`app/web/e2e-network.mjs`,
`app/ext/e2e-network.mjs`), and with the real server programs beside the app
(`the_public_test_network_beside_its_server`).

The server went up on December 5, 2026. The last two
checks also run against it (`DAHBA_TEST_NETWORK=hosted`,
`E2E_TEST_NODE=wss://testnet-node.dahba.cash`). That evening an app found it
by the seed name through Tor in 42 seconds; the quiet chain made 2 blocks in 3
minutes; the app mined 1,150 blocks in 3 minutes 40 seconds; and each of three
payments had its three blocks 3 to 5 seconds after it was sent and was in the
activity within 10 seconds.

Why the app asks the server there too: at the floor difficulty of a quiet
chain a miner runs at the app's own limit (twenty blocks a second asked, nine
made on one Mac), and its blocks reach the server through Tor one at a time, a
round trip each: about six and a half a second that night. Without the
asking, the server was a minute behind after two minutes of mining, and a
payment sent then waited for longer than that; the server's processor stood at
a tenth of one core, so a larger machine would not have helped. With it, the
app mined the same 1,150 blocks in 5 minutes 38 seconds, partly through the
server, and three payments sent right after had their blocks in 3 to 9
seconds.

## Not done yet

- **Paying a counted coin.** A wallet pays with the notes it keeps. A coin it
  only counts (see "A wallet that mined a great deal keeps so many notes") has
  to become a note again first, which takes its path: today that means reading
  the chain again in a wallet that keeps every note (`Wallet::count_past` with
  `None`, then `Wallet::read_again`), and no screen offers it. Rewards that
  are added up end the flood of new ones (a hundred and some coins a day for a
  miner, not hundreds of thousands), but the coins a wallet counted before
  that stay counted.
- **More than 32 addresses between two payouts.** The list of rewards owed is
  one record, written anew by every block that adds to it, which is why it
  holds 32 scripts. With more miners than that at once the smaller ones are
  paid more often than once an interval. A record for each script, changed
  only by the blocks that pay into it, would lift the bound; it is a change
  of the rules.
- **A wallet that starts on a node without the first blocks.** A node that
  joined through a named block ("Joining after the first blocks are gone") has
  nothing of before it, and the app's wallet then reads through the network's
  always-on node. For a wallet to read such a node of its own it would need
  what the pool held at the node's oldest block for its keys, which nobody but
  the wallet can work out. Not built.
- **A floor under the work of a proof.** A new node that takes a proof checks
  that the named block is claimed, not how much work the chain on top of it
  has. A release could also name the least difficulty a proof's headers may
  have, which would make misleading a new node cost real mining. Not built: a
  floor set too high locks new nodes out when miners leave.
- **Test networks' first blocks.** The test network has its own (November 19,
  2026, pays nobody, the main network's starting difficulty). Simnet and devnet
  still start from Kaspa's on purpose: they never leave one machine, and the
  inherited tests and recorded DAGs stand on those blocks.
- **More seed names.** The main network has one, `seed.dahba.cash`: a plain
  name whose addresses are the team's always-on nodes on the network's port
  (see "Finding the network"). It is one name under one team's hands. Names run
  by others, and seed servers that hand out the addresses of nodes they have
  seen, come when there are nodes that take connections.
- **Graphics-card speeds.** The miner and the bridge are built for Windows x64
  and Linux x64 (the miner kit, `docs/mining.md`), and the miner runs on a
  Mac's graphics chip. Hash rates of NVIDIA and AMD cards are not measured
  yet. No CUDA version (OpenCL runs on NVIDIA cards too).
- **More of Tor.** A measurement of a whole network of nodes over Tor, and
  onion names in the code for a node to start from when no open node answers.
- **Combining for large miners.** The app's background combining keeps up
  with a miner that finds one block in ten. A larger miner, or a pool, needs
  its own machine for it; pool software has to combine too.
- **Catching up at ten rewards a second.** Following the tree costs a wallet
  about 0.3 ms a leaf (the reward's note, then one hash to add the leaf), so a
  day of chain takes about four minutes to read and a month two hours. The
  node should hand over the roots of whole subtrees, as Zcash's light wallet
  servers do, so that a wallet skips the stretches it has nothing in.
- **The pool after quantum computers.** The notes are recoverable; the
  recovery itself is not built, here or on Zcash (see "Quantum computers").
  It needs Zcash's recovery protocol and a rule that switches the pool's
  elliptic-curve spending off.
- **Other tokens on the wallet's own screens.** They show USDC and no other. The
  engine follows every token (see "In the wallets"); the screens for the rest
  are what is missing.
- **Tokens in a wallet that starts late.** A wallet that began at its node's
  oldest block (`Wallet::start_late`) shows no tokens: it has not seen their
  pools from the first payment on. It would need the head of each token's pool
  at that block, and `get_shielded_frontier` answers for the coin's pool alone;
  and its own older holdings, and the node has no index of holdings by token.
- **Wallet extras.** Send everything ("max"), an address book, several
  accounts, hardware wallets, and a fee picker. The command-line wallet
  (`dahba-cli`) is still Kaspa's and knows nothing private.
- **Private funds older than a node's oldest block. Needed before wallets run
  on nodes that drop blocks.** A wallet finds its private funds by reading
  every block. On a node that joined through a proof, or was off for longer
  than the pruning depth (30 hours) and caught up through one, a wallet that
  starts, or was closed for that long, does not see private funds paid before
  the node's oldest block. Nothing is lost: the seed phrase and a node with the
  whole chain bring them back. Until this is built, wallets with older private
  funds need such a node. The app's node keeps every block for that reason,
  and the public nodes the team runs have to as well. To build, the way
  Zcash's light wallet servers and Monero's pruned nodes do it:
  - Every node keeps, past the pruning point, a compact record for each leaf
    of the tree and every nullifier. For a reward: the coinbase transaction's
    id, the output's index, the address it names and the amount (about 90
    bytes; ten a second is 27 GB a year). For a shielded output: its
    commitment, ephemeral key and the first 52 bytes of its ciphertext.
  - An RPC that pages through the record by leaf position
    (`get_shielded_history`), and one that gives the roots of whole subtrees
    of 65,536 leaves (`get_shielded_subtree_roots`), so that a wallet skips
    the stretches it has nothing in. This is also what ends "Catching up at
    ten rewards a second" and what a browser wallet reads through.
  - Nodes hand the record to nodes that join, which check it against the
    tree's edge in the pruning point's UTXO set.
- **Tree size.** The note commitment tree holds 2^32 notes, fixed by the
  circuit. Rewards take ten leaves a second; with today's limit of 40 notes a
  second from transactions that is 2.7 years of full blocks, and batch
  verification would shorten it. A reward that finds the tree full is never
  paid. When the tree is full the pool
  refuses every shielded transaction, unshielding included. A second pool, and a
  way to move funds into it, has to exist well before then.
- **Wallet scale.** The wallet reads every accepted transaction through the
  node's RPC, and after a reorg it reads again from the start. Fine for a young
  chain, to be replaced by compact blocks.
- **A chain that changes deeper than the wallet stays behind.** The app's
  wallet stays thirty blocks behind on the main network. If the chain changes
  deeper than that, the wallet reads the whole chain again, which is correct
  and slow. Undoing the last blocks instead would make it quick.
- **Funds in flight.** Funds used by a sent payment are set aside for two
  minutes, in memory. A payment still waiting after that, or a wallet locked in
  between, lets the next payment pick the same funds; the node then refuses it
  as a double spend. Nothing is lost.
- **A payment the node has and no block yet.** The screens say "On its way"
  (the window after sending, the balance a move goes to, a row at the top of the
  transactions) until the transaction shows among the wallet's newest payments,
  which is when a block has it; only then "Sent" or "Moved". Found on December 5, 2026: with nobody
  mining, the wallet said "Moved" and the balance stayed 0. The screens keep
  this themselves, in the browser or the app's own storage (`app/src/onway.ts`),
  so it is the same in every app; the wallet engine is not asked. One that no
  block took in a day is dropped from the list.
- **A payment that is being made.** Send and Move do not hold their window while
  the payment is made (a private one is seconds of proving in a browser). At the
  press the window turns into its end screen, says "Sending" or "Moving" with
  the ring turning, and can be closed; then "On its way", then "Sent", and from
  one to the next only the ring, the word and the id change. The transactions
  carry a row for it from the press ("Sending"), kept in memory alone
  (`makingNow` in `app/src/onway.ts`). Turned down with the window open, the
  form is back as it was filled in, with the reason, which stays until the form
  is changed. Turned down with the window closed, the row says "Not sent" and
  why. The web wallet makes a payment in the page that was pressed, so that
  page asks before it is left while one is being made; the extension makes it in
  its hidden page and the desktop app in its program, where the desktop app does
  not take newer screens meanwhile. What pays out of the wallet is made one
  after the other (`inTurn` in `app/src/api.ts`): two made at once could pick
  the same funds. Added December 13, 2026; before it a private payment of
  dollars held the Send button for 0.5 to 10 seconds.
- **A window keeps the shape it opened with.** What the wallet holds of dollars
  can come a moment after the app opened. Send, Move and Receive opened before
  that stay without the coin pick until they are opened again: taken on in the
  open window, its row made Move 66px taller under the hand (found by the
  Windows window test on December 13, 2026).
  The window is also as tall as its own end from the start. At the press the
  form gives way to a ring, the amount, what it cost and the transaction, which
  is more lines than a short form has, so Send and Move grew under the hand
  when the payment went out. The form holds that end unseen in its place
  (`end` of `Stack` in `app/src/App.tsx`), as it holds the form of the
  window's other coin.
- **Relay right after sync.** In the pruning-sync test, a transaction submitted
  to the node that had just finished syncing reached its own mempool but was not
  passed on to its peer within five seconds. Both nodes accept the transaction
  when given it directly. Inherited networking behaviour, not looked into yet.
- **Batches on arrival.** Proofs are verified together in blocks, and one at a
  time when payments arrive. Doing arrivals in batches too is what would lift
  private payments from 50 to about 100 a second.
- **App details.** Mining progress is lost on the screen if the wallet is
  locked and unlocked while mining (the mining itself goes on). A second copy of
  the app started by hand, without its own data folder, quits at once.
- **Anchor records never expire.** At most one is added per chain block: one
  for every chain block that accepts a shielded transaction, and one every 100
  of blue score otherwise (3 million a year).
- **Pool version.** `shielded/src/lib.rs` pins Ironwood v3 (`orchard` 0.16).
  Checked on November 19, 2026: Zcash turned Ironwood on at its block 3,428,143
  on July 28, 2026 (NU6.3), so the pool and its circuit have been live on
  Zcash's main network for sixteen weeks, with the funds of the old pool
  moving into it. The circuit fix it carries went live with NU6.2 in early
  June 2026. The other choice, Orchard v2, is that June circuit without
  Ironwood's own changes; it has been live seven weeks longer and is the pool
  Zcash is moving out of. The version is in every note, so changing it now
  means starting the chain over (its blocks hold version 3 notes), or
  later a second pool and a move into it.
- Five tests that replay a DAG recorded from Kaspa's reference node are ignored:
  they expect Kaspa's block rewards. They passed with the shielded rules in
  place, before the supply change.

## Building and testing

The workspace needs Rust 1.92 or newer (the Tor library does). Where an older `cargo`
(Homebrew's, say) comes first on the PATH, put rustup's toolchain ahead of it:

```
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
cargo run --release --bin dahbad -- --help
cargo test --release -p dahba-shielded
cargo test --release -p kaspa-testing-integration shielded
cargo test --release -p kaspa-testing-integration wallet_
cargo test --release -p dahba-app
```

- `shielded` runs three end-to-end tests: the pool through real blocks with a
  double spend across parallel blocks and a reorg, two nodes relaying and mining
  shielded transactions, and a late-joining node that syncs from a pruning point.
- `wallet_` runs the wallet engine against a real node: the four payments,
  small change, restoring from the seed phrase, and a lost starting block; and
  mining on a network that pays private addresses only: rewards in the private
  balance, what the chain shows of them, the supply count, spending, combining
  pieces, and a second node arriving at the same state; and wallets on a node
  that joined late (`wallet_on_a_pruned_chain`).
- `cargo test --release -p kaspa-testing-integration a_new_node_joins` runs
  the nodes that join a pruned network through a named block, or do not.
- `dahba-app` runs the app's backend from first launch to a private payment on
  its built-in node. Its tests that start a node are run one per process, by
  name; the ones marked ignored need `--ignored` (`mining_starts_and_stops`,
  `a_still_chain_is_read_to_its_end`, `launch_rehearsal`,
  `main_network_keeps_its_first_blocks`).
- `node app/web/e2e.mjs [chromium|webkit] [--single]` runs the wallet for
  browsers end to end in a real browser on a dev network it starts and stops
  itself (see "Wallet in a browser"). It needs the engine built first
  (`app/web/build-engine.sh --threads`) and `dahbad` and `stratum-bridge`
  built with the feature `rkstratum_cpu_miner`.

Always test with optimizations (`--release`, or the tests' own settings below):
creating a proof takes minutes without them.

Every package's tests except the app's, 85 test programs:

```
testing/tests.sh                       # all of them
testing/tests.sh -p dahba-shielded     # one package; what follows is cargo test's own
```

`testing/tests.sh` is `cargo test --release --workspace --exclude dahba-app --lib --bins --tests`
with link-time optimization off (`CARGO_PROFILE_RELEASE_LTO=off`), as GitHub runs it. That pass
optimizes each program as a whole, and every one of the 85 test programs took it after any change:
the code, the overflow checks and the tests are the same without it, and the build is a fraction
of what it was. It builds into `target/tests`, so the tests and the programs that ship
(`target/release`) do not rebuild each other's libraries. `cargo test --release ...` by itself
still works and proves the same; it is the slow build.

Where several work copies build on one computer:

- `testing/worktree.sh <name>` makes a work copy whose build folders start as copies of the newest
  ones another work copy has, so that its first build is of this repository's own code alone and
  not of the libraries from outside.
- `testing/turn.sh <command>` runs a heavy command when it is its turn: two run at a time, one
  more waits and says for which. `testing/tests.sh` takes a turn by itself; `app/release.sh`
  takes one and never waits.
- The tests on a real node (`app/web/e2e.mjs`, `app/ext/e2e.mjs`) wait for blocks at every step:
  for a reward that can be spent, and for the thirty blocks a wallet stays behind before it shows
  a payment. Their miner runs on four threads (`E2E_MINERS`), which is what sets how long they take.

### Libraries with known faults

`cargo audit` (from the `cargo-audit` crate) reads `Cargo.lock` against the
RustSec list of known faults. `python3 .github/library-check.py` runs it and
fails on a fault that is not accepted in that file, on a release its authors
withdrew (RISC Zero's faulty verifier showed up that way, in no list of
faults), and on an accepted fault that is no longer found. It is run at
every change of `main`, since a fault can be reported
for a library long after it was taken in. A fault is accepted for one version
of one library: the same fault in another copy has to be looked at again.

On December 4, 2026, after the faulty ones with a repaired release were moved
to it, five remain, none in code a Dahba program runs:

| Library | Fault | Why it does not reach a Dahba program |
|---|---|---|
| `rsa` 0.9.10, `crypto-bigint` 0.5.5 | timing of private-key operations | they come with the key-file format of Tor's key store; no RSA private key exists here |
| `curve25519-dalek` 4.1.3 | wrong results in its AVX-512 code | used by Kaspa's own wallet library, which no Dahba program contains; that code needs a nightly compiler besides. The copy Tor uses is at 5.1.0, repaired |
| `libsqlite3-sys` 0.35.0 | SQLite returns stale memory when a database is opened beside a forged `-wal` file | the one database is Tor's directory cache in the node's own data folder; whoever can write there already controls the node's files. The repaired release needs a newer Tor library |
| `tracing-subscriber` 0.2.25 | terminal escape codes in log lines | comes with the script builder for browsers (Kaspa's SDK), not in the node, the app or the wallet |

`faster-hex` 0.9.0 is listed as unsound for a function (`hex_decode_unchecked`)
that nothing here calls.

`zip` 4.6.1 (six faults in the unpacking of archives, reported December 2026)
came with the desktop app's updater on Windows. It is gone since app 0.2.1: the
updater is taken without its `zip` feature, which only serves updates packed
as a zip or as a compressed AppImage. A Dahba update is the installer itself
on Windows and a `.app.tar.gz` on a Mac.
