import assert from "node:assert/strict";
import { test } from "node:test";
import { barsOf, history } from "../src/candles.ts";
import { Book, type Move } from "../src/db.ts";

const trade = (id: string, seconds: number, price: number, dollars: number): Move => ({
  id, daa_score: BigInt(seconds), time: BigInt(seconds) * 1000n, kind: "buy", price, before: price, coins: 1n, tokens: BigInt(Math.round(dollars * 1e6)),
});

test("bars open where the last one closed, and a quiet stretch has none", () => {
  const trades = [trade("a", 60, 1.0, 10), trade("b", 90, 1.5, 5), trade("c", 119, 1.2, 1), trade("d", 300, 0.9, 2)];
  const bars = barsOf(trades, 60, 0.8);
  assert.deepEqual(bars.t, [60, 300]);
  assert.deepEqual([bars.o[0], bars.h[0], bars.l[0], bars.c[0], bars.v[0]], [0.8, 1.5, 0.8, 1.2, 16]);
  assert.deepEqual([bars.o[1], bars.h[1], bars.l[1], bars.c[1], bars.v[1]], [1.2, 1.2, 0.9, 0.9, 2]);
  // With nothing before it, the first bar opens at its first trade
  assert.equal(barsOf(trades, 60, undefined).o[0], 1.0);
});

test("history answers a stretch, the last bars before a time, and where to look when there is nothing", () => {
  const book = new Book(":memory:");
  for (const one of [trade("a", 60, 1.0, 10), trade("b", 130, 1.5, 5), trade("c", 3_700, 2.0, 1)]) book.sawMove(one);
  book.sawMove({ ...trade("fees", 200, 9.9, 0), kind: "fees" });
  book.sawMove(trade("a", 60, 7.0, 99));
  const all = history(book, "1", 0, 4_000);
  assert.deepEqual([all.s, all.t, all.c], ["ok", [60, 120, 3_660], [1.0, 1.5, 2.0]]);
  // A stretch that starts between trades opens at the trade before it
  const late = history(book, "1", 120, 4_000);
  assert.deepEqual([late.t, late.o], [[120, 3_660], [1.0, 1.5]]);
  // The last two bars before a time, though the stretch asked for holds one
  const back = history(book, "1", 3_600, 4_000, 2);
  assert.deepEqual(back.t, [120, 3_660]);
  // Hours
  assert.deepEqual(history(book, "60", 0, 10_000).t, [0, 3_600]);
  // Nothing there: the time of the newest trade before
  assert.deepEqual(history(book, "1", 5_000, 6_000), { s: "no_data", t: [], o: [], h: [], l: [], c: [], v: [], nextTime: 3_700 });
  assert.equal(history(book, "1", 0, 30).s, "no_data");
  assert.equal(history(book, "7", 0, 4_000).s, "no_data");
});
