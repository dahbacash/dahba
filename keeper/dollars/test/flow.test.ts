// The flow of the money against a chain and a keeper that are stand-ins: what is credited is
// what the treasury got, once, whatever is run twice and wherever it stops in between.

import assert from "node:assert/strict";
import { test } from "node:test";
import { handOut, lookForDeposits, pass, payRequests, readMove, readMoves, readNote, readRequests, stays, stopped, waitOf } from "../src/flow.ts";
import type { Chain } from "../src/db.ts";
import type { MarketMove, Request } from "../src/keeper.ts";
import type { Side } from "../src/side.ts";
import { FEE, FakeSide, PRIVATE, USD, world } from "./fakes.ts";

test("a deposit is swept, and credited once its dollars are in the treasury, once", async () => {
  const solana = new FakeSide("solana");
  const { world: w, book, keeper, account } = world([solana]);
  const alice = account("alice");
  assert.equal(alice.slot, 1n);

  // Less than the least: it waits at the address
  solana.at.set(alice.slot, USD / 2n);
  await lookForDeposits(w, solana);
  assert.equal(book.deposits("sweeping").length, 0);

  // More comes: all that is there is swept in one transaction, written down before it is sent
  solana.at.set(alice.slot, 25n * USD);
  await lookForDeposits(w, solana);
  const [sweep] = book.deposits("sweeping");
  assert.deepEqual([sweep.amount, sweep.raw, solana.sentRaw], [25n * USD, `raw:${sweep.sweep_tx}`, [`raw:${sweep.sweep_tx}`]]);
  // Looked at again while that is on its way: no second sweep
  await lookForDeposits(w, solana);
  assert.equal(solana.made.size, 1);

  // Nothing is handed out for dollars the treasury does not have yet
  await pass(w);
  assert.equal(keeper.handed.size, 0);
  assert.equal(solana.sentRaw.length, 2, "the same transaction is sent again while it is not on");

  solana.land(sweep.sweep_tx);
  await pass(w);
  // The keeper needed asking twice
  assert.equal(book.deposits("swept").length, 1);
  await pass(w);
  const [handed] = book.deposits("handed");
  assert.deepEqual([handed.token_tx, handed.coins_tx, handed.coins], [`dahba:solana:${sweep.sweep_tx}`, `gift:solana:${sweep.sweep_tx}`, 200_000_000n]);
  // The token for the dollars less what the coins and the keeper's fees cost; the treasury keeps all of them
  assert.equal(keeper.out(), 25n * USD - FEE.publicFirst);
  assert.equal(solana.treasuryDollars, 25n * USD);
  assert.equal(book.owed(), 25n * USD);
  assert.ok(book.accountAt(alice.slot)!.gifted_at);

  // Everything again, twice: nothing more happens
  await pass(w);
  await lookForDeposits(w, solana);
  await pass(w);
  assert.deepEqual([keeper.handed.size, solana.made.size, keeper.out()], [1, 1, 25n * USD - FEE.publicFirst]);

  // A second deposit: credited by its own sweep, and with no coins this time
  solana.at.set(alice.slot, 3n * USD);
  await lookForDeposits(w, solana, [alice.slot]);
  const [second] = book.deposits("sweeping");
  solana.land(second.sweep_tx);
  await pass(w);
  await pass(w);
  assert.equal(keeper.out(), 28n * USD - FEE.publicFirst - FEE.public);
  assert.equal(book.deposits("handed").find((deposit) => deposit.id === second.id)!.coins_tx, null);
});

test("a deposit pays for the coins it takes from the keeper, ten times their worth at the market's price, and the treasury keeps it", async () => {
  const solana = new FakeSide("solana");
  const { world: w, book, keeper, account } = world([solana]);
  const [hidden, open] = [account("hidden", PRIVATE), account("open")];
  const credit = async (slot: bigint, amount: bigint) => {
    solana.at.set(slot, amount);
    await lookForDeposits(w, solana, [slot]);
    const [sweep] = book.deposits("sweeping");
    solana.land(sweep.sweep_tx);
    await pass(w);
    await pass(w);
    const handed = book.deposits("handed").find((deposit) => deposit.id === sweep.id)!;
    return { ...handed, out: keeper.handed.get(`solana:${sweep.sweep_tx}`)!.amount };
  };
  // 40 dollars to a private address, the first: 39.9972 of the token, and the coins with it
  const first = await credit(hidden.slot, 40n * USD);
  assert.deepEqual([first.fee, first.coins, first.out], [FEE.privateFirst, 200_000_000n, 39_997_200n]);
  // The next pays for its own hand-out alone
  const next = await credit(hidden.slot, 5n * USD);
  assert.deepEqual([next.fee, next.coins, next.out], [FEE.private, 0n, 5n * USD - FEE.private]);
  // A public address pays for the coin under each holding a hand-out makes there, every time
  const [openFirst, openNext] = [await credit(open.slot, 10n * USD), await credit(open.slot, 10n * USD)];
  assert.deepEqual([openFirst.fee, openFirst.coins, openNext.fee, openNext.coins], [FEE.publicFirst, 200_000_000n, FEE.public, 0n]);
  // Every dollar is in the treasury, and the token out is that less the fees
  const fees = FEE.privateFirst + FEE.private + FEE.publicFirst + FEE.public;
  assert.deepEqual([solana.treasuryDollars, keeper.out()], [65n * USD, 65n * USD - fees]);
});

test("a deposit that does not pay for its own hand-out waits at its address, and the coins go with the first that pays for them", async () => {
  const solana = new FakeSide("solana");
  const { world: w, book, keeper, account, market } = world([solana]);
  const alice = account("alice");
  // A coin at ten cents: a hand-out to a public address takes 1.11 coins, which costs 1.11 dollars
  // ten times over, and with the coins that go with a first deposit 3.22 coins, 3.22 dollars
  market.price = 0.1;
  solana.at.set(alice.slot, 1_100_000n);
  await lookForDeposits(w, solana);
  assert.equal(book.deposits("sweeping").length, 0, "more than the least, and no more than its hand-out costs: it waits there");
  // More comes: enough for the hand-out, not for the coins as well. It goes in without them.
  solana.at.set(alice.slot, 2n * USD);
  await lookForDeposits(w, solana);
  const [small] = book.deposits("sweeping");
  assert.deepEqual([small.amount, small.fee, small.coins], [2n * USD, 1_110_000n, 0n]);
  solana.land(small.sweep_tx);
  await pass(w);
  await pass(w);
  assert.equal(keeper.out(), 2n * USD - 1_110_000n);
  // The next one pays for them, and they go with it
  solana.at.set(alice.slot, 5n * USD);
  await lookForDeposits(w, solana);
  const [big] = book.deposits("sweeping");
  assert.deepEqual([big.fee, big.coins], [3_220_000n, 200_000_000n]);
  solana.land(big.sweep_tx);
  await pass(w);
  await pass(w);
  assert.equal(keeper.out(), 2n * USD - 1_110_000n + 5n * USD - 3_220_000n);
  // With no price to go by, nothing is taken in
  market.price = undefined;
  solana.at.set(alice.slot, 9n * USD);
  await lookForDeposits(w, solana);
  assert.equal(book.deposits("sweeping").length, 0);
});

test("a sweep that never gets on is made again, and the dollars are credited once", async () => {
  const solana = new FakeSide("solana");
  const { world: w, book, keeper, account } = world([solana]);
  const bob = account("bob");
  solana.at.set(bob.slot, 10n * USD);
  solana.refuses = true;
  await lookForDeposits(w, solana);
  const [first] = book.deposits("sweeping");
  assert.equal(solana.sentRaw.length, 0, "the chain was away: written down, not sent");
  // The program stops here and starts again: the book still has it, and it is sent
  solana.refuses = false;
  await pass(w);
  assert.deepEqual(solana.sentRaw, [`raw:${first.sweep_tx}`]);
  // It ran out of time before it got on
  solana.dead.add(first.sweep_tx);
  await pass(w);
  assert.equal(book.deposits("sweeping").length, 0);
  assert.equal(keeper.handed.size, 0);
  await lookForDeposits(w, solana);
  const [again] = book.deposits("sweeping");
  assert.notEqual(again.sweep_tx, first.sweep_tx);
  solana.land(again.sweep_tx);
  await pass(w);
  await pass(w);
  assert.deepEqual([keeper.out(), solana.treasuryDollars, keeper.handed.size], [10n * USD - FEE.publicFirst, 10n * USD, 1]);
});

test("the keeper being away holds the hand-outs back, and loses none", async () => {
  const solana = new FakeSide("solana");
  const { world: w, book, keeper, account } = world([solana]);
  const [carol, dave] = [account("carol"), account("dave")];
  solana.at.set(carol.slot, 5n * USD);
  solana.at.set(dave.slot, 7n * USD);
  await lookForDeposits(w, solana);
  for (const sweep of book.deposits("sweeping")) solana.land(sweep.sweep_tx);
  keeper.away = true;
  await pass(w);
  await pass(w);
  assert.equal(book.deposits("swept").length, 2);
  keeper.away = false;
  for (let i = 0; i < 3; i++) await handOut(w);
  assert.deepEqual([book.deposits("handed").length, keeper.out()], [2, 12n * USD - 2n * FEE.publicFirst]);
});

test("a request is paid once it is deep enough, less the fee, one at a time", async () => {
  const [solana, base] = [new FakeSide("solana"), new FakeSide("base", true)];
  const { world: w, book, keeper } = world([solana, base]);
  solana.treasuryDollars = 100n * USD;
  base.treasuryDollars = 4n * USD;
  const request = (id: string, amount: bigint, note: string, blocks_since: number): Request => ({ id, amount: amount.toString(), note, daa_score: 500, blocks_since });
  keeper.listed = [
    request("r1", 30n * USD, "solana:SoErin", 100),
    request("r2", 20n * USD, "solana:SoFrank", 250),
    request("r3", 10n * USD, "base:0xgina", 99),
    request("r4", 9n * USD, "tron:TXyz", 300),
    request("r5", 50_000n, "base:0xhal", 300),
    request("r6", 5n * USD, "solana:nowhere", 300),
  ];
  await readRequests(w);
  // The one that is not deep enough stays with the keeper; the rest are written down
  assert.deepEqual(keeper.listed.map((left) => left.id), ["r3"]);
  assert.deepEqual(book.withdrawals("listed").map((row) => row.dahba_tx), ["r1", "r2", "r5"]);
  assert.deepEqual(book.withdrawals("held").map((row) => [row.dahba_tx, row.why]), [
    ["r4", "The note names no chain dollars go out on."],
    ["r6", "The note names no solana address."],
  ]);
  // Listed again by a keeper that did not hear the first answer: nothing twice
  keeper.listed.push(request("r1", 30n * USD, "solana:SoErin", 400));
  await readRequests(w);
  assert.equal(book.lastWithdrawals(10).length, 5);

  await payRequests(w, solana);
  const [sending] = book.withdrawals("sending", "solana");
  assert.deepEqual([sending.dahba_tx, sending.fee, solana.made.get(sending.out_tx!)], ["r1", 100_000n, { kind: "payout", to: "SoErin", amount: 30n * USD - 100_000n }]);
  // While it is on its way the next waits, and the same transaction is sent again
  await payRequests(w, solana);
  assert.deepEqual([solana.made.size, solana.sentRaw.length], [1, 2]);
  solana.land(sending.out_tx!);
  await payRequests(w, solana);
  assert.equal(book.withdrawal("r1")!.status, "paid");
  const [next] = book.withdrawals("sending", "solana");
  assert.equal(next.dahba_tx, "r2");
  // That one runs out of time: it is listed again and paid by a new transaction, once
  solana.dead.add(next.out_tx!);
  await payRequests(w, solana);
  const [remade] = book.withdrawals("sending", "solana");
  assert.notEqual(remade.out_tx, next.out_tx);
  solana.land(remade.out_tx!);
  await payRequests(w, solana);
  assert.deepEqual(solana.paid, [
    { to: "SoErin", amount: 30n * USD - 100_000n },
    { to: "SoFrank", amount: 20n * USD - 100_000n },
  ]);
  assert.equal(solana.treasuryDollars, 100n * USD - 50n * USD + 200_000n, "the fees stay in the treasury");

  // Base: less than the fee is held for a person
  await payRequests(w, base);
  assert.deepEqual([book.withdrawal("r5")!.status, book.withdrawal("r5")!.why], ["held", "Less than the fee of the chain it goes out on."]);
  // and the one that got deep enough waits while the treasury there is short
  keeper.listed = [request("r3", 10n * USD, "base:0xgina", 180)];
  await readRequests(w);
  await payRequests(w, base);
  assert.equal(book.withdrawal("r3")!.status, "listed");
  base.treasuryDollars = 40n * USD;
  await payRequests(w, base);
  const [onBase] = book.withdrawals("sending", "base");
  base.land(onBase.out_tx!);
  await payRequests(w, base);
  assert.deepEqual(base.paid, [{ to: "0xgina", amount: 10n * USD - 100_000n }]);
});

test("where the network's key signs fixed points, a request is paid once one covers it, however deep it is", async () => {
  const solana = new FakeSide("solana");
  const { world: w, book, keeper, lines } = world([solana]);
  solana.treasuryDollars = 100n * USD;
  const request = (id: string, blocks_since: number, standing: Request["standing"]): Request => ({ id, amount: (5n * USD).toString(), note: "solana:SoErin", daa_score: 500, blocks_since, standing });
  // Deep, and not covered: more hashing power than the network's could still take it out
  // Shallow, and covered: nothing takes it out
  keeper.listed = [request("deep", 900, "young"), request("covered", 14, "final"), request("alone", 99, "unsigned"), request("alone deep", 100, "unsigned")];
  assert.deepEqual(keeper.listed.map((one) => stays(one, w.settings)), [false, true, false, true]);
  assert.deepEqual(keeper.listed.map((one) => waitOf(one, w.settings)), [12, 12, 100, 100]);
  const waiting = await readRequests(w);
  assert.deepEqual(waiting.map((left) => left.id), ["deep", "alone"]);
  assert.deepEqual(book.withdrawals("listed").map((row) => row.dahba_tx), ["covered", "alone deep"]);
  assert.ok(lines.some((line) => line.startsWith("WAITING: a request to pay out is deep in the chain and no fixed point covers it")), "a person is told that the fixed points are overdue");
  // The fixed point comes: paid
  keeper.listed = [request("deep", 905, "final")];
  assert.deepEqual(await readRequests(w), []);
  assert.equal(book.withdrawal("deep")!.status, "listed");
  // A keeper of before it said so is read as before: by depth
  const old = (blocks_since: number): Request => ({ id: "old", amount: "1", note: "solana:SoErin", daa_score: 1, blocks_since });
  assert.deepEqual([stays(old(99), w.settings), stays(old(100), w.settings), waitOf(old(1), w.settings)], [false, true, 100]);
});

test("on a chain that takes the treasury's transactions in order, one is on its way at a time, and a lost one stops the chain", async () => {
  const base = new FakeSide("base", true);
  const { world: w, book, keeper, account, lines } = world([base]);
  const [ivan, judy] = [account("ivan"), account("judy")];
  base.at.set(ivan.slot, 8n * USD);
  base.at.set(judy.slot, 9n * USD);
  await lookForDeposits(w, base);
  assert.equal(book.deposits("sweeping").length, 1, "the second waits for the first");
  base.treasuryDollars = 50n * USD;
  keeper.listed = [{ id: "r9", amount: (2n * USD).toString(), note: "base:0xkim", daa_score: 1, blocks_since: 500 }];
  await pass(w);
  assert.equal(book.withdrawals("sending").length, 0, "and so does a payout");
  base.land(book.deposits("sweeping")[0].sweep_tx);
  await pass(w);
  await lookForDeposits(w, base);
  // The payout took the turn; the second sweep waits again
  assert.deepEqual([book.withdrawals("sending").length, book.deposits("sweeping").length], [1, 0]);
  const [payout] = book.withdrawals("sending");
  // It lost its place: nothing the program can explain, so the chain stops and nothing is remade
  base.dead.add(payout.out_tx!);
  await pass(w);
  assert.ok(stopped.has("base") && lines.some((line) => line.startsWith("STOPPED base")));
  assert.equal(book.withdrawal("r9")!.status, "sending");
  await lookForDeposits(w, base);
  assert.equal(base.made.size, 2);
});

test("the market's moves are written down before the keeper forgets them, each once", async () => {
  const { world: w, book, keeper } = world([new FakeSide("solana")]);
  const move = (id: string, time: number, tokens: [string, string], coins: [string, string]): MarketMove => ({
    id, daa_score: time, time: time * 1000, tokens_before: tokens[0], fees_before: "0", coins_before: coins[0], tokens_after: tokens[1], fees_after: "0", coins_after: coins[1],
  });
  const terms = { virtual_tokens: "62500000000", virtual_coins: "0" };
  keeper.pendingMoves = [move("m1", 100, ["0", "5000000"], ["50000000000000000", "49996000000000000"]), move("m2", 160, ["5000000", "0"], ["49996000000000000", "50000000000000000"])];
  assert.deepEqual((await readMoves(w, terms)).map((fresh) => [fresh.id, fresh.kind]), [["m1", "buy"], ["m2", "sell"]]);
  assert.equal(keeper.pendingMoves.length, 0);
  // The keeper lists one again that it was told of already: nothing twice
  keeper.pendingMoves = [move("m2", 160, ["5000000", "0"], ["49996000000000000", "50000000000000000"]), move("m3", 200, ["0", "1000000"], ["50000000000000000", "49999200000000000"])];
  assert.deepEqual((await readMoves(w, terms)).map((fresh) => fresh.id), ["m3"]);
  assert.deepEqual(book.trades(0n, 10n ** 15n).map((trade) => trade.id), ["m1", "m2", "m3"]);
  assert.deepEqual(await readMoves(w, terms), []);
});

test("notes and moves are read as they are meant", () => {
  const sides = new Map<Chain, Side>([["solana", new FakeSide("solana")], ["base", new FakeSide("base")]]);
  assert.deepEqual(readNote("solana:SoAbc", sides), { chain: "solana", to: "SoAbc" });
  assert.deepEqual(readNote(" Base : 0xAbC ", sides), { chain: "base", to: "0xAbC" });
  assert.ok("why" in readNote("SoAbc", sides));
  assert.ok("why" in readNote("base:SoAbc", sides));

  const move = (before: [string, string, string], after: [string, string, string]): MarketMove => ({
    id: "m", daa_score: 7, time: 1_700_000_000_000,
    tokens_before: before[0], fees_before: before[1], coins_before: before[2], tokens_after: after[0], fees_after: after[1], coins_after: after[2],
  });
  // 500M coins counted as worth 62,500 dollars: 0.000125 a coin
  const [W, V] = [62_500_000_000n, 0n];
  const pool = "50000000000000000";
  // 101 dollars paid in: 100 trade, 1 is the fee. Coins leave.
  const bought = readMove(move(["0", "0", pool], ["100000000", "1000000", "49920127795527157"]), W, V);
  assert.deepEqual([bought.kind, bought.tokens, bought.coins], ["buy", 101_000_000n, 79_872_204_472_843n]);
  assert.ok(Math.abs(bought.price - 0.0001254) < 0.0000001, String(bought.price));
  // Where the market stood before: what the first candle opens at
  assert.equal(bought.before, 0.000125);
  const sold = readMove(move(["100000000", "1000000", "49920127795527157"], ["50000000", "1500000", "49960031974420464"]), W, V);
  assert.deepEqual([sold.kind, sold.tokens], ["sell", 50_000_000n]);
  assert.equal(readMove(move(["50000000", "1500000", "5"], ["50000000", "0", "5"]), W, V).kind, "fees");
  assert.equal(readMove(move(["50000000", "0", "500"], ["0", "0", "250"]), W, V).kind, "keeper");
});
