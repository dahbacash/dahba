// The Solana side against a validator of our own on this machine: `node test/solana.local.ts`.
// A token of 6 decimals stands in for USDC. Everything it starts it stops.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createMint, getAccount, getOrCreateAssociatedTokenAccount, mintTo } from "@solana/spl-token";
import { Connection, Keypair, LAMPORTS_PER_SOL, PublicKey } from "@solana/web3.js";
import type { Account } from "../src/db.ts";
import { Keys, TREASURY } from "../src/keys.ts";
import type { Sent, Standing } from "../src/side.ts";
import { Solana } from "../src/solana.ts";

const PHRASE = "legal winner thank year wave sausage worth useful legal winner thank yellow";
const [RPC_PORT, FAUCET_PORT] = [18899, 19900];
const RPC = `http://127.0.0.1:${RPC_PORT}`;
const USD = 1_000_000n;
const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const log = (...words: unknown[]) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);

const ledger = mkdtempSync(path.join(tmpdir(), "dollars-solana-"));
const validator = spawn("solana-test-validator", ["--ledger", ledger, "--rpc-port", String(RPC_PORT), "--faucet-port", String(FAUCET_PORT), "--quiet", "--reset"], { stdio: "ignore" });
const stop = () => validator.kill("SIGKILL");
process.on("exit", stop);

async function until<T>(what: string, look: () => Promise<T | undefined | false>, within = 90_000): Promise<T> {
  const started = Date.now();
  for (;;) {
    const seen = await look().catch(() => undefined);
    if (seen) return seen;
    if (Date.now() - started > within) throw new Error(`waited too long for ${what}`);
    await sleep(500);
  }
}

const connection = new Connection(RPC, "confirmed");
await until("the validator", async () => (await connection.getVersion()) && true);
log("the validator is up");

const keys = new Keys(PHRASE);
const treasury = keys.solana(TREASURY);
const sender = Keypair.generate();
for (const key of [treasury, sender]) {
  const airdrop = await connection.requestAirdrop(key.publicKey, 10 * LAMPORTS_PER_SOL);
  await connection.confirmTransaction(airdrop, "confirmed");
}
const mint = await createMint(connection, treasury, treasury.publicKey, null, 6);
log("a token stands in for USDC:", mint.toBase58());

const side = new Solana(keys, { rpc: RPC, mint: mint.toBase58(), fee: 100_000n, accountFee: 500_000n, priority: 1_000, settled: "confirmed" });
const account = (slot: bigint): Account => {
  const { owner, account } = side.addressesOf(slot);
  return { slot, dahba_address: `dahba:${slot}`, solana_owner: owner, solana_account: account, evm_address: "", gifted_at: null, created_at: 0n };
};
const final = (sent: Sent, want: Standing = "final") => until(`${sent.id} to be ${want}`, async () => (await side.standing(sent)) === want);

// The same key for a slot every time, and not the treasury's
const alice = account(1n);
assert.deepEqual(side.addressesOf(1n), side.addressesOf(1n));
assert.notEqual(alice.solana_owner, treasury.publicKey.toBase58());
assert.equal(alice.solana_owner, keys.solana(1n).publicKey.toBase58());

// Nothing there, and no token account yet: nothing held
assert.deepEqual([...(await side.balances([alice, account(2n)])).entries()], [[1n, 0n], [2n, 0n]]);

// Somebody sends 25 dollars to Alice's deposit address: their wallet opens the token account
const deposited = await getOrCreateAssociatedTokenAccount(connection, sender, mint, new PublicKey(alice.solana_owner));
assert.equal(deposited.address.toBase58(), alice.solana_account);
await mintTo(connection, treasury, mint, deposited.address, treasury, 25n * USD);
await until("the deposit to be there for good", async () => (await side.balances([alice])).get(1n) === 25n * USD);
log("25 dollars are at the deposit address for good");

// Swept: the deposit key signs, the treasury pays, and the deposit address holds no SOL
assert.equal(await connection.getBalance(new PublicKey(alice.solana_owner)), 0);
const sweep = await side.sweep(alice, 25n * USD);
assert.equal(await side.standing(sweep), "pending");
await side.send(sweep.raw);
await final(sweep);
assert.deepEqual([(await side.treasury()).dollars, (await side.balances([alice])).get(1n)], [25n * USD, 0n]);
log("swept in", sweep.id);
// Sent again, as after a restart: the chain has it, and nothing moves twice
await side.send(sweep.raw).catch(() => {});
await sleep(2_000);
assert.deepEqual([await side.standing(sweep), (await side.treasury()).dollars], ["final", 25n * USD]);

// A payout to an address with no token account costs the opening on top, and opens it
const bob = Keypair.generate().publicKey;
assert.equal(await side.payoutFee(bob.toBase58()), 600_000n);
const first = await side.payout(bob.toBase58(), 10n * USD);
await side.send(first.raw);
await final(first);
const bobs = await getAccount(connection, (await getOrCreateAssociatedTokenAccount(connection, sender, mint, bob)).address, "finalized");
assert.equal(bobs.amount, 10n * USD);
// Once it is there, the plain fee; and the token account itself can be named
assert.equal(await side.payoutFee(bob.toBase58()), 100_000n);
assert.equal(await side.payoutFee(bobs.address.toBase58()), 100_000n);
const second = await side.payout(bobs.address.toBase58(), 5n * USD);
await side.send(second.raw);
await final(second);
assert.equal((await getAccount(connection, bobs.address, "finalized")).amount, 15n * USD);
assert.equal((await side.treasury()).dollars, 10n * USD);
log("paid out twice");

// What an address is
assert.ok(side.isAddress(bob.toBase58()) && side.isAddress(bobs.address.toBase58()));
assert.ok(!side.isAddress(mint.toBase58()) && !side.isAddress("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913") && !side.isAddress("") && !side.isAddress("bob"));

// A transaction that is written down and never sent: pending while it still can get on, gone after
const never = await side.payout(bob.toBase58(), 1n * USD);
assert.equal(await side.standing(never), "pending");
log("waiting for a transaction to run out of time (about a minute and a half)");
await until("it to be gone", async () => (await side.standing(never)) === "gone", 240_000);
// and it is refused if it is sent now
await side.send(never.raw).catch(() => {});
await sleep(3_000);
assert.equal(await side.standing(never), "gone");
assert.equal((await side.treasury()).dollars, 10n * USD);
// A payout of more than the treasury has gets on and fails: nothing moved, and it is told as gone
const over = await side.payout(bob.toBase58(), 99n * USD);
await side.send(over.raw);
await final(over, "gone");
assert.equal((await side.treasury()).dollars, 10n * USD);

log("all of it holds");
stop();
process.exit(0);
