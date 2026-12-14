# Dahba for exchanges

How to take deposits and pay withdrawals in Dahba (DAH) from your own node, without a wallet
app. Written for the engineers who do the integration. Everything here was run against a real
node before it was written down; the test is `signer_through_a_node` in
`testing/integration/src/signer_tests.rs`.

## The coin at a glance

| | |
|---|---|
| Name, ticker | Dahba, DAH |
| Decimals | 8. One coin is 100,000,000 of the smallest unit. Every amount in the node's answers and in this guide's tools is in the smallest unit. |
| Blocks | Proof of work, about ten a second, in a block DAG (the node is a fork of Kaspa's `rusty-kaspa`) |
| Mining algorithm | Dahba's own: Kaspa's kHeavyHash with BLAKE3 as its last step. Graphics cards. See [`mining.md`](mining.md). |
| Supply | 21,000,000,000 at most, all of it mined. The schedule is in [`DESIGN.md`](../DESIGN.md#supply). |
| Supply as a figure | `https://explorer.dahba.cash/api/supply/circulating`, `/total`, `/max`: one number each, in coins |
| First block (Mainnet) | `546ff66bb750b4b39fafe216a061f5ba98f136fac595d708436a18974000d11e` |
| Public address | `dahba1q…`, 67 characters, lowercase letters and digits |
| Private address | `dahba1z…`. What is paid to one is seen by its owner alone. |
| Transaction id | 64 hex characters |
| Memo, tag | None. Give every customer an address of their own. |
| Explorer | `https://explorer.dahba.cash/tx/<transaction id>` |
| Test network | Addresses start with `dahbatest1`. Free test coins: https://dahba.cash/faucet |
| Code | https://github.com/dahbacash/dahba |
| Website, white paper | https://dahba.cash, https://dahba.cash/whitepaper |

## What is the same as Kaspa, and what is not

If you have integrated Kaspa, most of your work carries over.

The same:

- The node's API (gRPC, and wRPC in Borsh or JSON), with the same calls: `getUtxosByAddresses`,
  `getBlockDagInfo`, `getFeeEstimate`, `submitTransaction`, `notifyUtxosChanged`, and the rest.
- The transaction format, the signature hash of a public input, coins as unspent outputs, the
  fee as mass times a fee rate.
- How deep a coin is: the chain's `virtualDaaScore` less the coin's `blockDaaScore`.

Not the same:

- **How an address is written.** `dahba1q…` in one piece, no colon. Kaspa's address code does
  not read it.
- **What a public address is.** It is the hash of a script that asks for two signatures: a
  Schnorr signature and a hash-based one (SLH-DSA), so that a quantum computer that breaks the
  first still cannot spend the coins. Kaspa's wallet libraries make neither the address nor the
  second signature. `dahba-signer`, below, makes both.
- **A signature is large.** Each input carries about 8,000 bytes of signatures, so a
  transaction that spends many coins is big and pays for its size. See "Fees".
- **Ports**, and the name of the program: `dahbad`.
- **Block rewards are private coins.** A miner is paid to a private address. Nothing an
  exchange has to handle, unless you mine.
- **A deposit may have no sender.** A customer can pay your public address out of a private
  balance. The coin at your address is the same as any other; the transaction has no public
  inputs, so there is no address to send it back to. Never use "the address it came from".

## 1. Run a node

Download: https://dahba.cash/run-a-node (Linux x86-64), or build `dahbad` from the code.

```
./dahbad --utxoindex --rpclisten-borsh=127.0.0.1:27110
```

- `--utxoindex` lets the node say which coins an address holds. Without it you cannot ask.
- `--rpclisten-borsh` opens the port `dahba-signer` talks to. Leave it out if you only use gRPC.
- Add `--rpclisten-json=127.0.0.1:28110` for wRPC in JSON.
- `--testnet` for the test network.

| Port | Main network | Test network |
|---|---|---|
| Peers | 26111 | 26211 |
| gRPC (on by default, this machine only) | 26110 | 26210 |
| wRPC Borsh | 27110 | 27210 |
| wRPC JSON | 28110 | 28210 |

Keep the API ports closed to the internet. The node needs only the peers port open, and only
if it should take connections.

The node is ready when `getBlockDagInfo` shows the chain moving and `getSyncStatus` says it is
synced. The network changes its rules at set blocks now and then, and a node that was not
updated in time follows another chain. Keep the node up to date: the newest one is at
https://dahba.cash/run-a-node. Every release is posted at
https://github.com/dahbacash/dahba/releases, and one that changes the rules names the block it
changes them at. Watch the repository there (Watch, Custom, Releases) to be told by mail.

## 2. `dahba-signer`

One small program, in this repository (`signer/`):

```
cargo build --release -p dahba-signer
```

It does the two things Kaspa's tools cannot do for Dahba: it makes public addresses by
number, and it signs payments out of the coins at them. It does both without a node, so the
seed phrase can live on a machine that has no network. Everything it says is JSON on standard
output. When something is wrong it prints one line on standard error and ends with 1.

It can be called from any language. If you would rather link it, the library in
`signer/src/lib.rs` is the same thing in Rust: `Signer::open`, `address`, `pay`,
`check_address`.

Settings, from the environment:

| | |
|---|---|
| `DAHBA_NETWORK` | `mainnet` (when not set) or `testnet` |
| `DAHBA_PHRASE_FILE` | the file that holds the seed phrase |

### A seed phrase

```
dahba-signer new-phrase /secure/dahba.phrase
```

Writes 12 words to a new file that only its owner can read, and prints address 0. It never
writes over a file. **Copy the phrase to your backups before any coin is paid to it.** Whoever
has the phrase has the coins, and nothing else brings them back.

The phrase is an ordinary Dahba wallet phrase. Typed into the Dahba app it shows the same
coins, with one limit: the app looks only a few addresses past the last one that was ever
paid, so it will not find coins at address 5,000 of a phrase whose address 12 was never used.

### Addresses

```
dahba-signer addresses 0 1000
```

```json
{
  "addresses": [ { "index": 0, "address": "dahba1q2x0g…" }, { "index": 1, "address": "dahba1qf2lu…" } ],
  "change": "dahba1q8w3k…"
}
```

Address `n` is always the same address for the same phrase. Give each customer a number and
keep the list of who has which. `change` is one more address of the phrase: the rest of every
payment you make comes back to it (see "Withdrawals"). It is not a deposit address.

Each address has a hash-based key of its own, which takes about 8 milliseconds of one
processor core to make, and the program uses every core. Make them ahead of time, up to
100,000 in one call, and keep what it prints: the addresses are not secret, and the next step
reads them from that file.

```
dahba-signer addresses 0 10000 > addresses.json
```

### Is this an address?

```
dahba-signer check dahba1q2x0glxlwlvdsglwmqsgjnxqvyruuymdeqqumq035qhcduzxjkp9c3nnqfrwh
```

```json
{ "valid": true, "kind": "public" }
```

`kind` is `public` or `private`. For another network's address, or a text that is no address,
`valid` is `false` and `why` says which. Use it on the withdrawal form.

## 3. Deposits

Ask your node for the coins at your addresses. Either with the call itself,
`getUtxosByAddresses` with a list of addresses, or with the program, which reads the file
`addresses` wrote and needs no phrase:

```
dahba-signer coins ws://127.0.0.1:27110 addresses.json
```

```json
{
  "coins": [
    { "transaction_id": "9f3c…", "index": 0, "amount": "4000000000", "address_index": 3,
      "address": "dahba1q…", "depth": 2140 }
  ],
  "total": "4000000000",
  "fee_rate": 100.0
}
```

A coin is one payment that arrived. Its `transaction_id` and `index` name it for good, so
credit each coin once. A coin at the change address has `"address_index": "change"`: it is
your own change, not a deposit.

**When to credit.** `depth` is how many blocks were made since the block that took the coin
in. Wait for a depth of **300**, half a minute. The newest blocks of a block DAG change
places among themselves for a few seconds, and a payment in them can still drop out. The
network's fixed points cover a block about twelve seconds after it is made (120 blocks), and
from then on it cannot be undone. A coin that was listed and then dropped out simply stops
being listed: do not credit before the depth is reached, and you never have to take a credit
back.

To know and not count: the call `getFixedPoint` (no arguments) answers the block your node
holds final, `{ "serial", "block", "onChain", "daaScore", "blueScore" }`. While `onChain` is
true, every coin your node lists whose block has a DAA score of `daaScore` or less is final.
Ask it before you list the coins, not after. If `block` is missing, no fixed points are being
signed: go by depth alone then, and wait for 1,500.

To be told and not ask: `notifyUtxosChanged` with your addresses sends every coin as it
arrives and as it is spent. Still check the depth before you credit.

## 4. Withdrawals

Three steps: list the coins you hold, sign, hand the result to the node. Only the middle step
needs the phrase.

**List** with `coins`, as above. Its answer has the coins in the form the next step takes,
and the fee rate of the moment.

**Sign.** A request on standard input:

```json
{
  "coins": [
    { "transaction_id": "9f3c…", "index": 0, "amount": "4000000000", "address_index": 3 }
  ],
  "to": "dahba1q…",
  "amount": "2500000000",
  "fee_rate": 100.0
}
```

```
dahba-signer sign < request.json > signed.json
```

- `coins`: any coins of yours that are deep enough, as `coins` listed them. The program
  spends the largest first and only as many as the payment needs.
- `to`: the customer's address, public or private.
- `amount`: what the customer receives. The fee comes on top, out of your coins.
- `fee_rate`: from `coins`, or from the node's `getFeeEstimate` (`priorityBucket.feerate`).

What is left of the coins spent comes back to the phrase's change address as one new coin.

The answer:

```json
{
  "transactions": [
    {
      "id": "d2e3…",
      "fee": "2334300",
      "change": "1497665700",
      "spends": [ { "transaction_id": "9f3c…", "index": 0 } ],
      "transaction": { "version": 0, "inputs": [ … ], "outputs": [ … ], … }
    }
  ]
}
```

`id` is the transaction id the customer will see. `transaction` is exactly what the node's
`submitTransaction` takes. Usually there is one transaction. When the coins needed are too
many for one, there are several, and together they pay the amount.

A payment to a private address takes a proof, which is a few seconds of work.

**Hand it to the node.** `submitTransaction` with each `transaction`, in order, or:

```
dahba-signer submit ws://127.0.0.1:27110 < signed.json
```

```json
{ "submitted": [ "d2e3…" ] }
```

If the node refuses one, the answer names it and says why, and lists what was taken before
it. The program ends with 1.

**Keeping count.** The program remembers nothing between two calls. Two rules keep you safe:

1. Once a transaction was handed to a node, do not hand the coins in its `spends` to `sign`
   again. The node refuses a second spend of the same coin, so no coin can be paid out twice,
   but the second withdrawal would fail.
2. The change is a new coin. It shows up in `coins` at the change address when the
   transaction is in a block, and can be spent once it is listed.

A withdrawal is done when its transaction id is in a block that is deep enough. To see it:
the change coin of that transaction is listed with a depth, or ask the node for the
transaction's block.

## 5. Fees

The fee is the transaction's mass times the fee rate. The mass is mostly its size.

- A payment that spends one coin is about 23,000 grams. At the fee rate of 100 the main
  network's nodes asked for in December 2026 that is about 0.023 DAH.
- Every further coin spent adds about 8,000 bytes of signatures: about 9,000 grams more, or
  0.009 DAH at that rate.

So do not sweep every deposit by itself. Leave deposits at the addresses they came to, and let
`sign` pick the coins for each withdrawal: it takes the largest first. If you do gather coins,
gather the large ones.

## 6. Cold storage

`addresses` and `sign` need no network, and the phrase file is the only secret. A cold
machine can hold the phrase and run those two; a machine on the network runs the node,
`coins` and `submit`, and never sees the phrase. Carry `addresses.json` out once, then
`request.json` one way and `signed.json` back for each withdrawal.

For a hot and a cold wallet, use two phrases. Moving coins from hot to cold is a withdrawal to
an address of the cold phrase.

## 7. Try it on the test network

1. Start a node with `--testnet --utxoindex --rpclisten-borsh=127.0.0.1:27210`.
2. `export DAHBA_NETWORK=testnet`, then `new-phrase` and `addresses 0 10 > addresses.json`.
3. Get test coins for one of the addresses at https://dahba.cash/faucet, or send some from the
   Dahba app switched to Testnet (Settings).
4. `coins ws://127.0.0.1:27210 addresses.json`, then `sign` and `submit` a payment back to
   the app.

## 8. The explorer's API

For a status page, a price site or a check from outside your own node. Read only, JSON, no key.

| | |
|---|---|
| `https://explorer.dahba.cash/api/summary` | network, newest block, difficulty, hash rate, supply, the reward now and its next step |
| `https://explorer.dahba.cash/api/tx/<transaction id>` | a transaction, its block and whether the chain accepted it |
| `https://explorer.dahba.cash/api/address/<address>` | a public address: what it holds and its transactions |
| `https://explorer.dahba.cash/api/blocks`, `/api/txs` | the newest blocks and transactions |
| `https://explorer.dahba.cash/api/supply/circulating`, `/total`, `/max` | the supply, one number each, in coins |
| `https://explorer.dahba.cash/info/coinsupply` | the three supply figures in one answer |

Do not credit deposits from it. Your own node is what you trust; the explorer is somebody
else's.

## Questions

contact@dahba.cash, or the Discord linked from https://dahba.cash.
