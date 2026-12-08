// The Base side against a copy of Base on this machine (anvil, forked from the public node):
// `node test/evm.local.ts`. The USDC there is the real contract, with made-up balances.
// Everything it starts it stops.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { generateMnemonic } from "@scure/bip39";
import { wordlist } from "@scure/bip39/wordlists/english";
import { createTestClient, createWalletClient, encodeAbiParameters, http, keccak256, parseAbi, parseEther, toHex, type Address } from "viem";
import { generatePrivateKey, privateKeyToAccount } from "viem/accounts";
import { base } from "viem/chains";
import type { Account } from "../src/db.ts";
import { Evm } from "../src/evm.ts";
import { Keys, TREASURY } from "../src/keys.ts";
import type { Sent, Standing } from "../src/side.ts";

// A phrase nobody knows: the addresses of the well-known test phrases have code set on them on the
// real chain by whoever watches them, and the USDC contract asks code, not a key, for a signature
const PHRASE = generateMnemonic(wordlist);
const PORT = 18545;
const RPC = `http://127.0.0.1:${PORT}`;
const USDC: Address = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
const USD = 1_000_000n;
const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const log = (...words: unknown[]) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);

const anvil = spawn("anvil", ["--fork-url", process.env.BASE_RPC ?? "https://mainnet.base.org", "--port", String(PORT), "--block-time", "1", "--silent"], { stdio: "ignore" });
const stop = () => anvil.kill("SIGKILL");
process.on("exit", stop);

async function until<T>(what: string, look: () => Promise<T | undefined | false>, within = 60_000): Promise<T> {
  const started = Date.now();
  for (;;) {
    const seen = await look().catch(() => undefined);
    if (seen) return seen;
    if (Date.now() - started > within) throw new Error(`waited too long for ${what}`);
    await sleep(300);
  }
}

const test = createTestClient({ mode: "anvil", chain: base, transport: http(RPC) });
const keys = new Keys(PHRASE);
const side = new Evm(keys, { rpc: RPC, chainId: base.id, usdc: USDC, fee: 100_000n, depth: 3 });
await until("the copy of Base", async () => (await side.client.getBlockNumber()) > 0n);
log("the copy of Base is up at block", await side.client.getBlockNumber());

const treasury = keys.evm(TREASURY).address;
const sender = privateKeyToAccount(generatePrivateKey());
const wallet = createWalletClient({ account: sender, chain: base, transport: http(RPC) });
await test.setBalance({ address: treasury, value: parseEther("1") });
await test.setBalance({ address: sender.address, value: parseEther("1") });
// The sender is given 1,000 dollars: where the contract keeps what an address holds
const held = keccak256(encodeAbiParameters([{ type: "address" }, { type: "uint256" }], [sender.address, 9n]));
await test.setStorageAt({ address: USDC, index: held, value: toHex(1_000n * USD, { size: 32 }) });
const erc20 = parseAbi(["function transfer(address to, uint256 value) returns (bool)", "function balanceOf(address) view returns (uint256)"]);
const holds = (address: string) => side.client.readContract({ address: USDC, abi: erc20, functionName: "balanceOf", args: [address as Address] });
assert.equal(await holds(sender.address), 1_000n * USD);

const account = (slot: bigint): Account => ({ slot, dahba_address: `dahba:${slot}`, solana_owner: "", solana_account: "", evm_address: side.addressOf(slot), gifted_at: null, created_at: 0n });
const final = (sent: Sent, want: Standing = "final") => until(`${sent.id} to be ${want}`, async () => (await side.standing(sent)) === want);
const before = (await side.treasury()).dollars;

const alice = account(1n);
assert.notEqual(alice.evm_address, treasury);
assert.equal(side.addressOf(1n), keys.evm(1n).address);
assert.deepEqual([...(await side.balances([alice, account(2n)])).values()], [0n, 0n]);

// Somebody sends 25 dollars to Alice's deposit address
await wallet.writeContract({ address: USDC, abi: erc20, functionName: "transfer", args: [alice.evm_address as Address, 25n * USD] });
// Not counted until it is a few blocks under
await until("the deposit to be there for good", async () => (await side.balances([alice])).get(1n) === 25n * USD);
log("25 dollars are at the deposit address for good");

// Swept: the deposit key signs a permission, the treasury sends it, and the deposit address holds no ETH
assert.equal(await side.client.getBalance({ address: alice.evm_address as Address }), 0n);
const sweep = await side.sweep(alice, 25n * USD);
assert.equal(await side.standing(sweep), "pending");
await side.send(sweep.raw);
// On the chain but not for good yet: pending
await until("the sweep to be in a block", async () => (await holds(treasury)) === before + 25n * USD);
await final(sweep);
assert.deepEqual([(await side.treasury()).dollars - before, (await side.balances([alice])).get(1n)], [25n * USD, 0n]);
log("swept in", sweep.id);
// Sent again, as after a restart: nothing moves twice, and the node's refusal is no failure
await side.send(sweep.raw);
await sleep(2_000);
assert.deepEqual([await side.standing(sweep), await holds(treasury)], ["final", before + 25n * USD]);

// A payout
const bob = privateKeyToAccount(generatePrivateKey()).address;
assert.equal(await side.payoutFee(), 100_000n);
const paid = await side.payout(bob, 10n * USD);
await side.send(paid.raw);
await final(paid);
assert.deepEqual([await holds(bob), (await side.treasury()).dollars - before], [10n * USD, 15n * USD]);
log("paid out in", paid.id);

// What an address is
assert.ok(side.isAddress(bob) && side.isAddress(bob.toLowerCase()));
assert.ok(!side.isAddress(USDC) && !side.isAddress("0x0000000000000000000000000000000000000000") && !side.isAddress("bob") && !side.isAddress(bob.slice(0, 40)));
assert.ok(!side.isAddress("7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU"));

// Two transactions written down for the same place in the treasury's order: the one that is
// sent gets on, and the other is gone for good once that is
const never = await side.payout(bob, 1n * USD);
const instead = await side.payout(bob, 2n * USD);
assert.equal(never.expires, instead.expires);
assert.equal(await side.standing(never), "pending");
await side.send(instead.raw);
await final(instead);
assert.equal(await side.standing(never), "gone");
await assert.rejects(side.send(never.raw).then(() => side.client.getTransactionReceipt({ hash: never.id as `0x${string}` })));
assert.deepEqual([await holds(bob), (await side.treasury()).dollars - before], [12n * USD, 13n * USD]);

// More than the treasury has cannot even be written down
await assert.rejects(side.payout(bob, 10_000_000n * USD));

log("all of it holds");
stop();
process.exit(0);
