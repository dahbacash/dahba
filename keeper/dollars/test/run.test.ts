// The turn the program takes over and over, against stand-ins.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Move } from "../src/db.ts";
import { stopped } from "../src/flow.ts";
import { Hot, Runner, SHORT, type RunSettings } from "../src/run.ts";
import { FEE, FakeSide, USD, world } from "./fakes.ts";

const settings: RunSettings = {
  lookAtAllEvery: 600_000,
  countEvery: 60_000,
  afterHint: { solana: [0], base: [5_000] },
  afterAsked: { solana: [0], base: [0, 20_000] },
  gasLow: { solana: 100n, base: 100n },
};

test("an address is looked at when its times come, once for all that passed", () => {
  const hot = new Hot();
  hot.add(7n, 1_000, [0, 10_000, 30_000]);
  hot.add(8n, 1_000, [5_000]);
  assert.deepEqual(hot.take(1_000), [7n]);
  assert.deepEqual(hot.take(2_000), []);
  // Two of its times passed: one look
  assert.deepEqual(hot.take(40_000), [7n, 8n]);
  assert.deepEqual(hot.take(100_000), []);
});

test("with no price to go by, deposits wait where they are, and the addresses due a look stay due", async () => {
  const solana = new FakeSide("solana");
  const { world: w, book, account, market } = world([solana]);
  const alice = account("alice");
  let now = 1_000_000;
  const runner = new Runner(w, { trade: () => {}, tell: () => {} }, settings, () => now);
  market.price = undefined;
  solana.at.set(alice.slot, 40n * USD);
  runner.hint("solana", alice.slot);
  await runner.tick();
  assert.deepEqual([solana.looked, book.deposits("sweeping").length], [[], 0]);
  // The keeper said the price: the look at every address that was due is taken now
  market.price = 0.000125;
  now += 1_000;
  await runner.tick();
  assert.deepEqual([solana.looked, book.deposits("sweeping").length], [[[alice.slot]], 1]);
});

test("a turn looks at every address now and then, and between only at the ones hinted at", async () => {
  const [solana, base] = [new FakeSide("solana"), new FakeSide("base", true)];
  const { world: w, book, keeper, account } = world([solana, base]);
  const [alice, bob] = [account("alice"), account("bob")];
  let now = 1_000_000;
  const trades: Move[] = [];
  const runner = new Runner(w, { trade: (move) => trades.push(move), tell: () => {} }, settings, () => now);

  await runner.tick();
  assert.deepEqual([solana.looked, base.looked], [[[alice.slot, bob.slot]], [[alice.slot, bob.slot]]]);

  // Nothing hinted: nothing is asked of the chains
  now += 1_000;
  await runner.tick();
  assert.equal(solana.looked.length + base.looked.length, 2);

  // A hint for Bob on Solana: his address alone, and his dollars are swept and handed out
  solana.at.set(bob.slot, 40n * USD);
  runner.hint("solana", bob.slot);
  await runner.tick();
  assert.deepEqual(solana.looked.at(-1), [bob.slot]);
  assert.equal(base.looked.length, 1);
  const [sweep] = book.deposits("sweeping");
  solana.land(sweep.sweep_tx);
  for (let turn = 0; turn < 3; turn += 1) {
    now += 1_000;
    await runner.tick();
  }
  assert.equal(book.deposits("handed").length, 1);
  assert.equal(keeper.out(), 40n * USD - FEE.publicFirst);

  // A wallet asks for its address: looked at on both chains, and on Base again later
  const before = [solana.looked.length, base.looked.length];
  runner.asked(alice.slot);
  await runner.tick();
  assert.deepEqual([solana.looked.length, base.looked.length], [before[0] + 1, before[1] + 1]);
  now += 21_000;
  await runner.tick();
  assert.deepEqual([solana.looked.length, base.looked.length], [before[0] + 1, before[1] + 2]);

  // Hints were away: everything is looked at
  runner.lookAtAll();
  await runner.tick();
  assert.deepEqual(solana.looked.at(-1), [alice.slot, bob.slot]);

  // A trade on the market reaches the listeners once
  keeper.pendingMoves = [{ id: "m1", daa_score: 5, time: 5_000, tokens_before: "0", fees_before: "0", coins_before: "50000000000000000", tokens_after: "5000000", fees_after: "0", coins_after: "49996000000000000" }];
  await runner.tick();
  await runner.tick();
  assert.deepEqual(trades.map((trade) => [trade.id, trade.kind]), [["m1", "buy"]]);
});

test("dollars held are counted against the token out, and less held stops every chain until it is covered", async () => {
  const [solana, base] = [new FakeSide("solana"), new FakeSide("base", true)];
  const { world: w, keeper, lines } = world([solana, base]);
  let now = 1_000_000;
  const runner = new Runner(w, { trade: () => {}, tell: () => {} }, settings, () => now);
  solana.treasuryDollars = 60n * USD;
  base.treasuryDollars = 40n * USD;
  keeper.saysOut = 100n * USD;
  await runner.tick();
  assert.deepEqual([runner.cover?.held, runner.cover?.out, stopped.size], [100n * USD, 100n * USD, 0]);

  // A dollar short
  now += 61_000;
  base.treasuryDollars -= USD;
  await runner.tick();
  assert.deepEqual([stopped.get("solana"), stopped.get("base")], [SHORT, SHORT]);

  // A chain that cannot be asked says nothing about what is held: nothing changes
  now += 61_000;
  base.treasuryDollars += USD;
  base.refuses = true;
  await runner.tick();
  assert.equal(stopped.size, 2);
  base.refuses = false;
  now += 61_000;
  await runner.tick();
  assert.equal(stopped.size, 0);

  // A stop for another reason is not lifted by the count
  stopped.set("base", "a payout lost its place");
  now += 61_000;
  await runner.tick();
  assert.equal(stopped.get("base"), "a payout lost its place");
  stopped.clear();

  // Short of network fees: said once, when it gets so
  solana.gas = 1n;
  now += 61_000;
  await runner.tick();
  now += 61_000;
  await runner.tick();
  assert.equal(lines.filter((line) => line.startsWith("LOW")).length, 1);

  // The keeper away: the count waits
  keeper.away = true;
  now += 61_000;
  solana.treasuryDollars = 0n;
  await runner.tick();
  assert.equal(stopped.size, 0);
  // What it said last stays, for the wallets' screens: an app that asks while the keeper is
  // away, or is being asked, is still told which token the dollar is
  assert.equal(runner.status?.token, "token-id");
  assert.equal(runner.heard(), false);
  keeper.away = false;
  await runner.tick();
  assert.equal(runner.heard(), true);
});
