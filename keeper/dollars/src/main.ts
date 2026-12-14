// The half of the keeper that holds the dollars. See flow.ts for what it does with them.
//
//   node src/main.ts                  runs
//   node src/main.ts treasury         says where the treasuries are, to pay their network fees in
//   node src/main.ts new-phrase FILE  writes a new seed phrase to FILE, and shows it to nobody

import { existsSync, writeFileSync } from "node:fs";
import { generateMnemonic } from "@scure/bip39";
import { getAssociatedTokenAddressSync } from "@solana/spl-token";
import { PublicKey } from "@solana/web3.js";
import { wordlist } from "@scure/bip39/wordlists/english";
import { door, Live, type Desk } from "./api.ts";
import { Book, type Account, type Chain } from "./db.ts";
import { Evm } from "./evm.ts";
import { evmFeed, solanaAccountsFeed, solanaFeed, type Feed } from "./feeds.ts";
import type { World } from "./flow.ts";
import { KeeperDoor } from "./keeper.ts";
import { Keys } from "./keys.ts";
import { Runner } from "./run.ts";
import type { Side } from "./side.ts";
import { Solana } from "./solana.ts";

const env = (name: string, otherwise?: string): string => {
  const value = process.env[name]?.trim() || otherwise;
  if (value === undefined) {
    console.error(`${name} is not set.`);
    process.exit(2);
  }
  return value;
};
const whole = (name: string, otherwise: string): bigint => {
  const value = env(name, otherwise);
  if (!/^\d+$/.test(value)) {
    console.error(`${name} is not a whole number.`);
    process.exit(2);
  }
  return BigInt(value);
};

if (process.argv[2] === "new-phrase") {
  const file = process.argv[3];
  if (!file || existsSync(file)) {
    console.error(file ? `${file} is there already.` : "Name the file the phrase goes to.");
    process.exit(2);
  }
  writeFileSync(file, `${generateMnemonic(wordlist, 256)}\n`, { mode: 0o600, flag: "wx" });
  console.log(`A new phrase is in ${file}. Keep a copy of it where this machine is not.`);
  process.exit(0);
}

const keys = new Keys(env("DOLLARS_PHRASE"));
const settled = env("SOLANA_SETTLED", "confirmed") === "finalized" ? "finalized" : "confirmed";
const solana = process.env.SOLANA_RPC?.trim()
  ? new Solana(keys, {
      rpc: env("SOLANA_RPC"),
      mint: env("SOLANA_USDC", "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"),
      fee: whole("SOLANA_FEE", "100000"),
      accountFee: whole("SOLANA_ACCOUNT_FEE", "500000"),
      priority: Number(whole("SOLANA_PRIORITY", "20000")),
      settled,
    })
  : undefined;
// Base: dollars count as there this many blocks under the newest (2 seconds a block), or at the
// chain's `safe` block, which is minutes behind
const depth = env("BASE_DEPTH", "2");
const base = process.env.BASE_RPC?.trim()
  ? new Evm(keys, {
      rpc: env("BASE_RPC"),
      chainId: Number(whole("BASE_CHAIN_ID", "8453")),
      usdc: env("BASE_USDC", "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
      fee: whole("BASE_FEE", "100000"),
      depth: depth === "safe" ? "safe" : Number(whole("BASE_DEPTH", "2")),
    })
  : undefined;
const sides = new Map<Chain, Side>();
if (solana) sides.set("solana", solana);
if (base) sides.set("base", base);
if (sides.size === 0) {
  console.error("Neither SOLANA_RPC nor BASE_RPC is set: there is no chain to hold dollars on.");
  process.exit(2);
}

const solanaMint = new PublicKey(env("SOLANA_USDC", "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"));
/** The deposit addresses a slot's keys have. A chain that is off gets its address written down all the same, for the day it is on. */
const addressesOf = (slot: bigint): Pick<Account, "solana_owner" | "solana_account" | "evm_address"> => {
  const owner = keys.solana(slot).publicKey;
  return { solana_owner: owner.toBase58(), solana_account: getAssociatedTokenAddressSync(solanaMint, owner).toBase58(), evm_address: keys.evm(slot).address };
};

const treasuries = {
  solana: keys.solana(0n).publicKey.toBase58(),
  base: keys.evm(0n).address as string,
};
if (process.argv[2] === "treasury") {
  for (const chain of sides.keys()) console.log(`${chain}: ${treasuries[chain]}`);
  process.exit(0);
}

const book = new Book(env("DOLLARS_DB", "dollars.sqlite"));
// The phrase has to be the one the book was written with: else every deposit address is another's
for (const account of [book.accountAt(1n), book.accounts().at(-1)]) {
  if (!account) continue;
  const now = addressesOf(account.slot);
  const same = now.evm_address === account.evm_address && now.solana_owner === account.solana_owner && now.solana_account === account.solana_account;
  if (!same) {
    console.error(`DOLLARS_PHRASE or SOLANA_USDC is not what this book's deposit addresses were made with (slot ${account.slot}).`);
    process.exit(2);
  }
}

/** Says a line, and not the same line again within a minute */
const said = new Map<string, number>();
const log = (line: string): void => {
  const now = Date.now();
  if ((said.get(line) ?? 0) > now - 60_000) return;
  said.set(line, now);
  if (said.size > 2_000) for (const [old, at] of said) if (at <= now - 60_000) said.delete(old);
  console.log(`${new Date(now).toISOString()} ${line}`);
};

const world: World = {
  book,
  keeper: new KeeperDoor(env("KEEPER_URL", "http://127.0.0.1:8091"), env("KEEPER_KEY")),
  sides,
  settings: {
    leastDeposit: whole("LEAST_DEPOSIT", "10000"),
    gift: whole("GIFT", "200000000"),
    // What a deposit pays for the keeper's coins: ten times their worth at the market's price, the
    // network fee of each of the keeper's payments taken to be 0.11 coins (see flow.ts `termsOf`)
    networkFee: whole("NETWORK_FEE", "11000000"),
    markup: Number(whole("MARKUP", "10")),
    // Dollars leave on the other chain, which nothing takes back, once the request cannot drop out
    // of Dahba's chain again: a fixed point of the network's key covers it (the keeper says so).
    // That is some twelve seconds after it was made, 120 blocks: the signing node signs every
    // two seconds the block that has ten seconds of blocks on top.
    fixedDepth: Number(whole("FIXED_DEPTH", "120")),
    // Where the key signs none there is only depth: 1,500 blocks, two and a half minutes. The
    // newest blocks change among themselves some seconds deep; against more hashing power than
    // the network's no depth is safe, and a deeper one costs such a miner the more.
    requestDepth: Number(whole("REQUEST_DEPTH", "1500")),
  },
  // The runner keeps what the keeper said last, and is there before the first turn asks this
  price: () => runner.status?.market?.price,
  now: () => BigInt(Math.floor(Date.now() / 1000)),
  log,
};
if (world.settings.markup < 1) {
  console.error("MARKUP is less than one: deposits would not pay for the keeper's coins.");
  process.exit(2);
}

const pushed = { solana: !!process.env.SOLANA_WS?.trim(), base: !!process.env.BASE_WS?.trim() };
// With no hints from a chain, an address its wallet asked for is looked at for a quarter of an hour
const unhinted = [0, 10, 20, 30, 45, 60, 90, 120, 180, 300, 600, 900].map((seconds) => seconds * 1000);
const hintedToo = [0, 15, 45, 120, 300].map((seconds) => seconds * 1000);
const live = new Live(world.settings);
const runner = new Runner(world, live, {
  lookAtAllEvery: Number(whole("LOOK_AT_ALL_EVERY_SECONDS", "600")) * 1000,
  countEvery: 60_000,
  // Solana hints once a transfer is there. Base hints at once, and the transfer counts some blocks
  // later, or minutes later where it waits for the `safe` block.
  afterHint: { solana: [0, 3_000, 10_000], base: [2, 5, 8, 12, 30, 60, 120, 240, 480, 900].map((seconds) => seconds * 1000) },
  // With hints, a few looks all the same in the first minutes: a hint that was missed costs seconds then, not minutes
  afterAsked: { solana: pushed.solana ? hintedToo : unhinted, base: pushed.base ? hintedToo : unhinted },
  gasLow: { solana: whole("SOLANA_GAS_LOW", "50000000"), base: whole("BASE_GAS_LOW", "2000000000000000") },
});

// The loop: a turn a second, and at once when something happened
let closing = false;
let wake = (): void => {};
const rest = (ms: number) => new Promise<void>((done) => {
  const timer = setTimeout(done, ms);
  wake = () => (clearTimeout(timer), done());
});

// What the chains push
const slotOf = { solana: new Map<string, bigint>(), base: new Map<string, bigint>() };
const index = (account: Account): void => {
  slotOf.solana.set(account.solana_account, account.slot);
  slotOf.base.set(account.evm_address.toLowerCase(), account.slot);
};
book.accounts().forEach(index);
const hinted = (chain: Chain) => (address: string): void => {
  const slot = slotOf[chain].get(address);
  if (slot === undefined) return;
  runner.hint(chain, slot);
  wake();
};
const back = (): void => (runner.lookAtAll(), wake());
const feeds: Partial<Record<Chain, Feed>> = {};
// Helius tells of transactions that name our accounts, all in one subscription. Any other node is
// asked account by account (SOLANA_FEED says which, where the address does not).
const byAccount = (process.env.SOLANA_FEED?.trim() || (/helius/i.test(process.env.SOLANA_WS ?? "") ? "transactions" : "accounts")) === "accounts";
if (solana && pushed.solana) feeds.solana = (byAccount ? solanaAccountsFeed : solanaFeed)(env("SOLANA_WS"), hinted("solana"), back, log, settled);
if (base && pushed.base) feeds.base = evmFeed(env("BASE_WS"), env("BASE_USDC", "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"), hinted("base"), back, log);
const listen = (): void => {
  feeds.solana?.listenTo([...slotOf.solana.keys()]);
  feeds.base?.listenTo([...slotOf.base.keys()]);
};
listen();

const names: Record<Chain, string> = { solana: "Solana", base: "Base" };
const desk: Desk = {
  world,
  status: () => runner.status,
  heard: () => runner.heard(),
  waiting: () => runner.waiting,
  cover: () => runner.cover,
  addressesOf,
  added: (account) => (index(account), listen()),
  asked: (slot) => (runner.asked(slot), wake()),
  chains: [...sides.keys()].map((chain) => ({
    chain, name: names[chain], treasury: treasuries[chain],
    usdc: chain === "solana" ? env("SOLANA_USDC", "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v") : env("BASE_USDC", "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
  })),
  askerHeader: process.env.DOLLARS_ASKER_HEADER?.trim().toLowerCase() || undefined,
  mostNew: { each: Number(whole("NEW_ADDRESSES_AN_HOUR_EACH", "10")), all: Number(whole("NEW_ADDRESSES_AN_HOUR", "500")) },
};

const [host, port] = (() => {
  const at = env("DOLLARS_LISTEN", "127.0.0.1:8092");
  const cut = at.lastIndexOf(":");
  return [at.slice(0, cut), Number(at.slice(cut + 1))] as const;
})();
const server = door(desk, live);
server.listen(port, host, () => log(`the door is open on ${host}:${port}; chains: ${[...sides.keys()].join(", ")}; ${book.accounts().length} deposit addresses`));

const close = (): void => {
  if (closing) return;
  closing = true;
  wake();
};
process.on("SIGINT", close);
process.on("SIGTERM", close);

while (!closing) {
  await runner.tick();
  if (!closing) await rest(1000);
}
// A turn is never cut short: what it wrote down it also sent
Object.values(feeds).forEach((feed) => feed.close());
live.close();
server.close();
server.closeAllConnections();
book.db.close();
log("closed");
process.exit(0);
