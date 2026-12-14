// The flow of the money, the same on every chain.
//
// In: dollars reach a deposit address. They are moved to the treasury (a sweep), and once that
// is final the keeper on Dahba hands out the same amount of the token, under the sweep's name.
// So what is credited is what the treasury got, and it is credited once: a sweep gets onto its
// chain once or never, and the keeper hands out once for a name.
//
// Out: the token comes back to the keeper on Dahba with a note that says where the dollars go.
// Once nothing takes that out of Dahba's chain again (a fixed point of the network's key covers
// it) it is written down here, and paid from the treasury, less the fee of the chain it goes out on.
//
// Every transaction is written down whole before it is sent, and the same one is sent again
// until its chain has it for good or can no longer take it. Every step can be run again.
//
// A deposit pays for the coins it takes from the keeper (see `termsOf`): somebody who sends in
// dollars over and over, or from address after address, pays for every coin that leaves the
// keeper, and the keeper's coins cannot be drained for nothing.

import type { Account, Book, Chain, Deposit, Move, Withdrawal } from "./db.ts";
import { referenceOf } from "./db.ts";
import { Refused, type Keeper, type MarketMove, type Request } from "./keeper.ts";
import type { Sent, Side } from "./side.ts";

export interface Settings {
  /** The least dollars at a deposit address that are taken in, in millionths. Less waits there for more. */
  leastDeposit: bigint;
  /** Coins that go with an address's first deposit, in sompi: what its first network fees are paid with */
  gift: bigint;
  /**
   * What one payment the keeper makes for a deposit is taken to cost in network fees, in sompi.
   * On Mainnet one costs 0.017 to 0.108 coins, the most a payment to a private address, which
   * carries a proof.
   */
  networkFee: bigint;
  /** How many times their worth at the market's price a deposit pays, in dollars, for the coins it takes from the keeper */
  markup: number;
  /**
   * How many blocks of Dahba a request is under before it is paid, where the network's key holds
   * no block final. Where it does, a request is paid once a fixed point covers it.
   */
  requestDepth: number;
  /** How many blocks a request is under when a fixed point covers it, as a rule: what a wallet is shown its wait against */
  fixedDepth: number;
}

export interface World {
  book: Book;
  keeper: Keeper;
  sides: Map<Chain, Side>;
  settings: Settings;
  /** Dollars for one coin, as the market had it when the keeper last said; none until it has */
  price(): number | undefined;
  /** Seconds since 1970 */
  now(): bigint;
  log(line: string): void;
}

/**
 * The coin a holding of a token at a public address sits on, in sompi (`CARRY` in
 * wallet/dahba/src/token_send.rs). A hand-out to a public address makes such a holding, and the
 * keeper's coins pay for the coin under it. A private address holds the token with no coin under it.
 */
export const CARRY = 100_000_000n;

/**
 * Whether a Dahba address is a private one. The kind of an address is the first letter after its
 * `1`: `z` for a private address, `q` for every public kind (crypto/addresses/src/lib.rs).
 */
export const isPrivate = (address: string): boolean => address.charAt(address.lastIndexOf("1") + 1) === "z";

/**
 * The coins a deposit takes from the keeper, in sompi: the network fee of the payment that hands
 * its dollars out; at a public address, the coin under the holding that payment makes; and with
 * the gift, the gift and the network fee of the payment that sends it.
 */
export function coinsTaken(settings: Settings, address: string, gift: boolean): bigint {
  const under = isPrivate(address) ? 0n : CARRY;
  return settings.networkFee + under + (gift ? settings.gift + settings.networkFee : 0n);
}

/**
 * What a deposit pays for coins of the keeper's, in millionths of a dollar: `markup` times their
 * worth at `price` (dollars for one coin), rounded up to a hundredth of a cent. None with no price.
 */
export function dollarsFor(coins: bigint, price: number | undefined, markup: number): bigint | undefined {
  if (price === undefined || !Number.isFinite(price) || price <= 0) return undefined;
  // A coin is 100,000,000 sompi, and a dollar 1,000,000 millionths. Rounded up from a hair under,
  // so that the last digit of a sum of fractions does not cost a hundredth of a cent more.
  const millionths = (Number(coins) * price * markup) / 100;
  return BigInt(Math.max(0, Math.ceil(millionths / 100 - 1e-9))) * 100n;
}

/**
 * What a deposit of `amount` to `account` pays and gets: the coins that go with it, and the
 * dollars kept for every coin it takes from the keeper. What is handed out is the amount less
 * those. None where there is no price to go by, or where the deposit is less than the least or
 * does not pay for its own hand-out: it waits at its address for more.
 *
 * The coins go with an address's first deposit (`giftDue`) where that deposit pays for them too;
 * a smaller one goes without them, and they go with the next one.
 */
export function termsOf(world: World, account: Account, amount: bigint, giftDue: boolean): { coins: bigint; fee: bigint } | undefined {
  const { settings } = world;
  const price = world.price();
  const plain = dollarsFor(coinsTaken(settings, account.dahba_address, false), price, settings.markup);
  if (plain === undefined || amount < settings.leastDeposit || amount <= plain) return undefined;
  if (giftDue && settings.gift > 0n) {
    const gifted = dollarsFor(coinsTaken(settings, account.dahba_address, true), price, settings.markup)!;
    if (amount > gifted) return { coins: settings.gift, fee: gifted };
  }
  return { coins: 0n, fee: plain };
}

/** Chains that stopped because something happened that the program cannot explain: a person looks */
export const stopped = new Map<Chain, string>();

function stop(world: World, chain: Chain, why: string): void {
  if (!stopped.has(chain)) {
    world.log(`STOPPED ${chain}: ${why}`);
  }
  stopped.set(chain, why);
}

const sentOf = (row: { raw: string | null; expires: bigint | null }, id: string): Sent => ({ id, raw: row.raw ?? "", expires: row.expires ?? 0n });

/** Whether a transaction of the treasury's is on its way on this chain */
function treasuryIsBusy(book: Book, chain: Chain): boolean {
  return book.deposits("sweeping", chain).length > 0 || book.withdrawals("sending", chain).length > 0;
}

/** Hands a written-down transaction to its chain, and says nothing if the chain will not have it now */
async function hand(world: World, side: Side, sent: Sent): Promise<void> {
  try {
    await side.send(sent.raw);
  } catch (why) {
    world.log(`${side.chain} did not take ${sent.id} just now: ${(why as Error).message}`);
  }
}

/** Settles the sweeps that are on their way: final, gone, or handed to the chain again */
export async function settleSweeps(world: World, side: Side): Promise<void> {
  for (const deposit of world.book.deposits("sweeping", side.chain)) {
    const sent = sentOf(deposit, deposit.sweep_tx);
    const standing = await side.standing(sent);
    if (standing === "final") {
      world.book.sweepIsFinal(deposit.id, world.now());
      world.log(`${side.chain}: ${deposit.amount} swept from slot ${deposit.slot} in ${deposit.sweep_tx}`);
    } else if (standing === "gone" && side.inOrder) {
      stop(world, side.chain, `the sweep ${deposit.sweep_tx} lost its place in the treasury's order`);
    } else if (standing === "gone") {
      // The dollars are where they were, and the next look finds them
      world.book.sweepIsGone(deposit.id);
      world.log(`${side.chain}: the sweep ${deposit.sweep_tx} did not get on, and is made again`);
    } else {
      await hand(world, side, sent);
    }
  }
}

/** Looks at deposit addresses (all of them, or the ones named) and sweeps what is there */
export async function lookForDeposits(world: World, side: Side, slots?: bigint[]): Promise<void> {
  if (stopped.has(side.chain)) return;
  const all = slots ? slots.map((slot) => world.book.accountAt(slot)).filter((account): account is Account => !!account) : world.book.accounts();
  const idle = all.filter((account) => !world.book.sweeping(side.chain, account.slot));
  if (idle.length === 0) return;
  const balances = await side.balances(idle);
  for (const account of idle) {
    const amount = balances.get(account.slot) ?? 0n;
    // What it pays and gets is settled now, at the price of now, and written down with the sweep:
    // the keeper is asked for the same hand-out however often it is asked. One turn sweeps one
    // address after the other, so no two deposits of an address are both given the coins.
    const terms = termsOf(world, account, amount, !world.book.giftGiven(account.slot));
    if (!terms) continue;
    if (side.inOrder && treasuryIsBusy(world.book, side.chain)) return;
    const sent = await side.sweep(account, amount);
    world.book.addSweep({ chain: side.chain, slot: account.slot, amount, ...terms, sweep_tx: sent.id, raw: sent.raw, expires: sent.expires, seen_at: world.now() });
    world.log(`${side.chain}: ${amount} at slot ${account.slot}, ${terms.fee} of it for ${terms.coins} coins and the keeper's fees, sweeping in ${sent.id}`);
    await hand(world, side, sent);
  }
}

/** Has the keeper hand out the token for every deposit whose dollars the treasury has */
export async function handOut(world: World): Promise<void> {
  for (const deposit of world.book.deposits("swept")) {
    const account = world.book.accountAt(deposit.slot);
    if (!account) continue;
    try {
      // The dollars less what was kept for the keeper's coins: the treasury holds all of them, and the fee stays there
      const ask = { reference: referenceOf(deposit), address: account.dahba_address, amount: deposit.amount - deposit.fee, coins: deposit.coins };
      const handed = await world.keeper.handOut(ask);
      if (handed.done && handed.token_tx) {
        world.book.depositIsHanded(deposit.id, handed.token_tx, handed.coins_tx ?? null, world.now());
        world.log(`handed ${ask.amount} to ${account.dahba_address} for ${ask.reference}: ${handed.token_tx}`);
      }
    } catch (why) {
      const refused = why instanceof Refused && why.status < 500;
      world.log(`${refused ? "REFUSED" : "not yet"}: the hand-out for ${referenceOf(deposit)}: ${(why as Error).message}`);
      // The keeper takes one at a time, in order: the rest wait behind this one
      if (!refused) return;
    }
  }
}

/** Where a note says dollars go: `solana:<address>` or `base:<address>` */
export function readNote(note: string, sides: Map<Chain, Side>): { chain: Chain; to: string } | { why: string } {
  const at = note.indexOf(":");
  const [chain, to] = at < 0 ? ["", ""] : [note.slice(0, at).trim().toLowerCase(), note.slice(at + 1).trim()];
  const side = sides.get(chain as Chain);
  if (!side) return { why: "The note names no chain dollars go out on." };
  if (!side.isAddress(to)) return { why: `The note names no ${chain} address.` };
  return { chain: side.chain, to };
}

/** Whether the network's key signs fixed points, as far as the keeper said of this request */
const signed = (request: Request): boolean => (request.standing ?? "unsigned") !== "unsigned";

/**
 * Whether a request stays on Dahba's chain whatever is mined: dollars paid on another chain are
 * not taken back, so they are paid for nothing less. A fixed point of the network's key covers
 * it; or the key signs none, and it is as deep as that takes.
 */
export function stays(request: Request, settings: Settings): boolean {
  return signed(request) ? request.standing === "final" : request.blocks_since >= settings.requestDepth;
}

/** How many blocks a request waits, as its wallet is shown */
export function waitOf(request: Request, settings: Settings): number {
  return signed(request) ? settings.fixedDepth : settings.requestDepth;
}

/** Writes down the requests that stay on the chain for good, and tells the keeper it has them. Answers the ones that still wait. */
export async function readRequests(world: World): Promise<Request[]> {
  const waiting: Request[] = [];
  for (const request of await world.keeper.requests()) {
    if (!stays(request, world.settings)) {
      // A fixed point covers a block some seconds after it is made. One that is long overdue
      // means the node that signs them is not signing: a person looks.
      if (signed(request) && request.blocks_since > 10 * world.settings.fixedDepth) {
        world.log("WAITING: a request to pay out is deep in the chain and no fixed point covers it. Is the node that signs them up?");
      }
      waiting.push(request);
      continue;
    }
    const read = readNote(request.note, world.sides);
    const where = "why" in read ? { chain: null, to_address: null, status: "held" as const, why: read.why } : { chain: read.chain, to_address: read.to, status: "listed" as const, why: null };
    const fresh = world.book.sawWithdrawal({
      dahba_tx: request.id, amount: BigInt(request.amount), note: request.note, fee: 0n, daa_score: BigInt(request.daa_score), seen_at: world.now(), ...where,
    });
    if (fresh) {
      world.log(`asked out: ${request.amount} to ${request.note} in ${request.id}${where.why ? `, HELD: ${where.why}` : ""}`);
    }
    await world.keeper.dealtWith(request.id);
  }
  return waiting;
}

/** Settles the payout that is on its way on a chain, and sends the next one */
export async function payRequests(world: World, side: Side): Promise<void> {
  for (const withdrawal of world.book.withdrawals("sending", side.chain)) {
    const sent = sentOf(withdrawal, withdrawal.out_tx ?? "");
    const standing = await side.standing(sent);
    if (standing === "final") {
      world.book.withdrawalIsPaid(withdrawal.dahba_tx, world.now());
      world.log(`${side.chain}: paid ${withdrawal.amount - withdrawal.fee} to ${withdrawal.to_address} in ${sent.id}`);
    } else if (standing === "gone" && side.inOrder) {
      stop(world, side.chain, `the payout ${sent.id} lost its place in the treasury's order`);
    } else if (standing === "gone") {
      world.book.withdrawalIsListedAgain(withdrawal.dahba_tx);
      world.log(`${side.chain}: the payout ${sent.id} did not get on, and is made again`);
    } else {
      await hand(world, side, sent);
    }
  }
  if (stopped.has(side.chain)) return;
  // One payout at a time on a chain
  if (world.book.withdrawals("sending", side.chain).length > 0) return;
  if (side.inOrder && treasuryIsBusy(world.book, side.chain)) return;
  const next: Withdrawal | undefined = world.book.withdrawals("listed", side.chain)[0];
  if (!next || !next.to_address) return;
  const fee = await side.payoutFee(next.to_address);
  if (next.amount <= fee) {
    world.book.withdrawalIsHeld(next.dahba_tx, "Less than the fee of the chain it goes out on.");
    world.log(`HELD: ${next.dahba_tx} asks for ${next.amount}, and the fee is ${fee}`);
    return;
  }
  const pays = next.amount - fee;
  const treasury = await side.treasury();
  if (treasury.dollars < pays) {
    world.log(`${side.chain}: the treasury holds ${treasury.dollars}, and ${next.dahba_tx} needs ${pays}: it waits`);
    return;
  }
  const sent = await side.payout(next.to_address, pays);
  world.book.withdrawalIsSending(next.dahba_tx, sent.id, sent.raw, sent.expires, fee);
  await hand(world, side, sent);
}

/** What a move of the market was, from the market before and after */
export function readMove(move: MarketMove, virtualTokens: bigint, virtualCoins: bigint) {
  const [tokensBefore, tokensAfter] = [BigInt(move.tokens_before), BigInt(move.tokens_after)];
  const [coinsBefore, coinsAfter] = [BigInt(move.coins_before), BigInt(move.coins_after)];
  const fees = BigInt(move.fees_after) - BigInt(move.fees_before);
  const [tokens, coins] = [tokensAfter - tokensBefore, coinsAfter - coinsBefore];
  // Coins leave for tokens: somebody bought coins. Coins come for tokens: somebody sold them.
  const kind = tokens > 0n && coins < 0n ? "buy" : tokens < 0n && coins > 0n ? "sell" : tokens === 0n && coins === 0n ? "fees" : "keeper";
  const priceAt = (tokens: bigint, coins: bigint) => {
    const depth = Number(coins + virtualCoins) / 1e8;
    return depth > 0 ? Number(tokens + virtualTokens) / 1e6 / depth : 0;
  };
  const [price, before] = [priceAt(tokensAfter, coinsAfter), priceAt(tokensBefore, coinsBefore)];
  const abs = (n: bigint) => (n < 0n ? -n : n);
  // What the buyer paid, fee and all; what the seller's coins fetched, before the fee came off
  const dollars = kind === "buy" ? tokens + (fees > 0n ? fees : 0n) : abs(tokens);
  return { id: move.id, daa_score: BigInt(move.daa_score), time: BigInt(move.time), kind, price, before, coins: abs(coins), tokens: dollars } as const;
}

/** Takes the market's moves from the keeper into the book, for the chart. Answers the ones that were new. */
export async function readMoves(world: World, terms: { virtual_tokens: string; virtual_coins: string }): Promise<Move[]> {
  const moves = await world.keeper.moves();
  if (moves.length === 0) return [];
  const [virtualTokens, virtualCoins] = [BigInt(terms.virtual_tokens), BigInt(terms.virtual_coins)];
  const fresh: Move[] = [];
  for (const move of moves) {
    const read: Move = readMove(move, virtualTokens, virtualCoins);
    if (world.book.sawMove(read)) fresh.push(read);
  }
  // Written down first, and only then forgotten by the keeper
  await world.keeper.movesTaken(moves[moves.length - 1].id);
  return fresh;
}

/**
 * One pass over everything that is on its way. Answers the requests that are not deep enough
 * yet, or nothing if the keeper could not be asked.
 */
export async function pass(world: World): Promise<Request[] | undefined> {
  let waiting: Request[] | undefined;
  const step = async (what: string, work: () => Promise<unknown>) => {
    try {
      await work();
    } catch (why) {
      world.log(`${what}: ${(why as Error).message}`);
    }
  };
  for (const side of world.sides.values()) {
    await step(`${side.chain} sweeps`, () => settleSweeps(world, side));
  }
  await step("hand-outs", () => handOut(world));
  await step("requests", async () => (waiting = await readRequests(world)));
  for (const side of world.sides.values()) {
    await step(`${side.chain} payouts`, () => payRequests(world, side));
  }
  return waiting;
}

export type { Deposit };
