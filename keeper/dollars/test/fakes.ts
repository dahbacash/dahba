// Stand-ins for a chain and for the keeper, for the tests: a transaction lands when the test says so.

import assert from "node:assert/strict";
import { Book, type Account, type Chain } from "../src/db.ts";
import { stopped, type World } from "../src/flow.ts";
import { Refused, type Handed, type Keeper, type KeeperStatus, type MarketMove, type Request } from "../src/keeper.ts";
import type { Sent, Side, Standing } from "../src/side.ts";

export const USD = 1_000_000n;

/** A chain where a transaction lands when the test says so */
export class FakeSide implements Side {
  readonly chain: Chain;
  readonly inOrder: boolean;
  at = new Map<bigint, bigint>();
  treasuryDollars = 0n;
  paid: { to: string; amount: bigint }[] = [];
  made = new Map<string, { kind: "sweep"; slot: bigint; amount: bigint } | { kind: "payout"; to: string; amount: bigint }>();
  sentRaw: string[] = [];
  landed = new Set<string>();
  dead = new Set<string>();
  refuses = false;
  fee = 100_000n;
  private n = 0;

  constructor(chain: Chain, inOrder = false) {
    this.chain = chain;
    this.inOrder = inOrder;
  }

  async balances(accounts: Account[]) {
    this.looked.push(accounts.map((account) => account.slot));
    return new Map(accounts.map((account) => [account.slot, this.at.get(account.slot) ?? 0n]));
  }

  private make(what: { kind: "sweep"; slot: bigint; amount: bigint } | { kind: "payout"; to: string; amount: bigint }): Sent {
    const id = `${this.chain}-tx-${++this.n}`;
    this.made.set(id, what);
    return { id, raw: `raw:${id}`, expires: BigInt(this.n) };
  }

  async sweep(account: Account, amount: bigint) {
    return this.make({ kind: "sweep", slot: account.slot, amount });
  }

  async payout(to: string, amount: bigint) {
    return this.make({ kind: "payout", to, amount });
  }

  async payoutFee() {
    return this.fee;
  }

  async send(raw: string) {
    if (this.refuses) throw new Error("the chain is away");
    this.sentRaw.push(raw);
  }

  /** The chain takes a transaction it was sent: once, however often it was sent */
  land(id: string) {
    assert.ok(this.sentRaw.includes(`raw:${id}`), "only what was sent can land");
    if (this.landed.has(id)) return;
    this.landed.add(id);
    const what = this.made.get(id)!;
    if (what.kind === "sweep") {
      this.at.set(what.slot, (this.at.get(what.slot) ?? 0n) - what.amount);
      this.treasuryDollars += what.amount;
    } else {
      this.treasuryDollars -= what.amount;
      this.paid.push({ to: what.to, amount: what.amount });
    }
  }

  async standing(sent: Sent): Promise<Standing> {
    return this.landed.has(sent.id) ? "final" : this.dead.has(sent.id) ? "gone" : "pending";
  }

  isAddress(text: string) {
    return text.startsWith(this.chain === "solana" ? "So" : "0x");
  }

  gas = 10n ** 18n;
  looked: bigint[][] = [];

  async treasury() {
    if (this.refuses) throw new Error("the chain is away");
    return { address: `${this.chain}-treasury`, dollars: this.treasuryDollars, gas: this.gas };
  }
}

/** A keeper that hands out once for a reference, and needs asking twice */
export class FakeKeeper implements Keeper {
  handed = new Map<string, { address: string; amount: bigint; coins: bigint; asked: number }>();
  listed: Request[] = [];
  pendingMoves: MarketMove[] = [];
  away = false;

  /** What the keeper says is out, when the test says it rather than the hand-outs */
  saysOut: bigint | undefined;
  /** Whether it says it hands the token to private addresses too; a keeper of before says nothing */
  handsToPrivate: boolean | undefined = true;
  terms: KeeperStatus["terms"] = { ticker: "USDC", decimals: 6, supply: "10000000000000000", virtual_tokens: "62500000000", virtual_coins: "0" };

  async status(): Promise<KeeperStatus> {
    if (this.away) throw new Error("the keeper is away");
    return {
      network: "testnet", read: true, daa_score: 1, address: "dahba:keeper", token: "token-id", terms: this.terms, coins: "0", held: "0",
      out: (this.saysOut ?? this.out()).toString(), market: { coins: "50000000000000000", tokens: "0", fees_owed: "0", price: 0.000125 },
      on_its_way: null, handed_out: this.handed.size, requests: this.listed.length, hands_to_private: this.handsToPrivate,
    };
  }

  async handOut(ask: { reference: string; address: string; amount: bigint; coins: bigint }): Promise<Handed> {
    if (this.away) throw new Error("the keeper is away");
    const before = this.handed.get(ask.reference);
    if (before && (before.address !== ask.address || before.amount !== ask.amount || before.coins !== ask.coins)) {
      throw new Refused(409, "That reference was asked before with another address or amount.");
    }
    const entry = before ?? { address: ask.address, amount: ask.amount, coins: ask.coins, asked: 0 };
    entry.asked += 1;
    this.handed.set(ask.reference, entry);
    return entry.asked < 2 ? { done: false } : { done: true, token_tx: `dahba:${ask.reference}`, coins_tx: ask.coins > 0n ? `gift:${ask.reference}` : null };
  }

  /** All of the token the keeper handed out */
  out(): bigint {
    return [...this.handed.values()].filter((entry) => entry.asked >= 2).reduce((sum, entry) => sum + entry.amount, 0n);
  }

  async address(text: string) {
    return text.startsWith("dahba:") ? text : null;
  }

  async requests() {
    return this.listed;
  }

  async dealtWith(id: string) {
    this.listed = this.listed.filter((request) => request.id !== id);
  }

  async moves() {
    return this.pendingMoves;
  }

  async movesTaken(through: string) {
    const at = this.pendingMoves.findIndex((move) => move.id === through);
    this.pendingMoves = this.pendingMoves.slice(at + 1);
  }
}

/**
 * What a deposit pays at the stand-ins' price, 0.000125 dollars a coin, ten times over, in
 * millionths: for the hand-out alone, to a public address 1.11 coins and to a private one 0.11; the
 * first deposit, with the gift, 3.22 and 2.22 coins
 */
export const FEE = { public: 1_400n, private: 200n, publicFirst: 4_100n, privateFirst: 2_800n };

/** A private address, made up: as the networks write one, `z` after the `1` */
export const PRIVATE = "dahba1zw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4qw508d6qejxtdg4y5r3zarvary0c5xw7kpz6h2m9";

export function world(sides: FakeSide[]) {
  const book = new Book(":memory:");
  const keeper = new FakeKeeper();
  let clock = 1_000n;
  const lines: string[] = [];
  // The market's price as the keeper last said it; a test takes it away to have none
  const market: { price: number | undefined } = { price: 0.000125 };
  const made: World = {
    book,
    keeper,
    sides: new Map(sides.map((side) => [side.chain, side])),
    settings: { leastDeposit: USD, gift: 200_000_000n, networkFee: 11_000_000n, markup: 10, requestDepth: 100, fixedDepth: 12 },
    price: () => market.price,
    now: () => clock++,
    log: (line) => lines.push(line),
  };
  // A public address unless it is given one, as the keeper writes it
  const account = (name: string, address = `dahba:${name}`) => {
    const slot = book.nextSlot();
    book.addAccount({ slot, dahba_address: address, solana_owner: `So${name}`, solana_account: `SoAta${name}`, evm_address: `0x${name}`, created_at: 1n });
    return book.accountAt(slot)!;
  };
  stopped.clear();
  return { world: made, book, keeper, lines, account, market };
}

