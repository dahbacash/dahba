# Security

## Reporting a fault

If you find something that could cost somebody coins, break privacy, stop the network or
split it, tell us privately first:

- On GitHub: the **Report a vulnerability** button under this repository's Security tab. It
  opens a report that only you and the maintainers see.
- Or by mail: contact@dahba.cash.

Please do not open a public issue for it, and do not try it on Mainnet. The Testnet is there
for that: its coins are worth nothing, and https://dahba.cash/faucet gives them out.

Say what you found, how to see it happen (a test, a transaction on Testnet, or the lines of
code), and which version or commit. We answer as soon as we have read it, fix it, and name
you in the fix if you want to be named.

A fault in the consensus rules is fixed by a release that every node and miner has to take.
We ask you to keep it to yourself until that release is out and the network runs it.

## What counts

- Consensus: a block or transaction that nodes disagree about, coins made out of nothing, a
  coin spent twice, a node that can be stopped or led onto a wrong chain from outside.
- Private funds: anything that shows the sender, receiver or amount of a private payment, or
  who mined a block, beyond what `DESIGN.md` says the chain shows.
- Wallets and apps: anything that gives away a seed phrase or a key, signs what the user did
  not ask for, or shows a wrong balance.
- The updates of the desktop app.

The parts taken from other projects (Kaspa's node, Zcash's `orchard`, the RustCrypto
signature crates, Tor's Arti) are best reported to those projects too. Tell us as well: a
fault there is a fault here.

## What is already known

`DESIGN.md` lists what is not done and what is known to be weak ("Not done yet", "Quantum
computers", "Fixed points"). [`docs/review.md`](docs/review.md) says which parts are Dahba's
own and have had no outside review yet.

## Which version gets fixes

The newest release. A node or app of an older version may already be on a chain of its own
(see "Rules that changed at a set block" in `docs/review.md`).
