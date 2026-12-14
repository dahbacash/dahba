// The door, as a wallet and a chart ask it.

import assert from "node:assert/strict";
import type { AddressInfo } from "node:net";
import { after, test } from "node:test";
import { door, Limit, Live, type Desk } from "../src/api.ts";
import type { Request } from "../src/keeper.ts";
import { FEE, FakeSide, USD, world } from "./fakes.ts";

const solana = new FakeSide("solana");
const { world: w, book, keeper } = world([solana]);
let waiting: Request[] = [];
const asked: bigint[] = [];
const added: bigint[] = [];
const live = new Live(w.settings);
// What the keeper says of handing the token to private addresses; one of before says nothing
let handsToPrivate: boolean | undefined;
const desk: Desk = {
  world: w,
  status: () => ({ network: "testnet", read: true, daa_score: 1, address: "dahba:keeper", token: "token-id", terms: keeper.terms, coins: "0", held: "0", out: "0", market: { coins: "5", tokens: "7", fees_owed: "0", price: 0.000125 }, on_its_way: null, handed_out: 0, requests: 0, hands_to_private: handsToPrivate }),
  heard: () => true,
  waiting: () => waiting,
  cover: () => ({ held: 9n * USD, out: 8n * USD }),
  addressesOf: (slot) => ({ solana_owner: `So${slot}`, solana_account: `SoAta${slot}`, evm_address: `0x${slot}` }),
  added: (account) => added.push(account.slot),
  asked: (slot) => asked.push(slot),
  chains: [{ chain: "solana", name: "Solana", usdc: "mint", treasury: "solana-treasury" }],
  mostNew: { each: 2, all: 100 },
};
const server = door(desk, live);
await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
const at = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
after(() => {
  live.close();
  server.close();
  server.closeAllConnections();
});

const get = async (path: string) => {
  const response = await fetch(at + path);
  return [response.status, await response.json()] as const;
};
const post = async (path: string, body: unknown) => {
  const response = await fetch(at + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  return [response.status, await response.json()] as const;
};

test("an asker is counted", () => {
  const limit = new Limit(2, 60);
  assert.deepEqual([limit.takes("a", 0), limit.takes("a", 1), limit.takes("a", 2), limit.takes("b", 2), limit.takes("a", 61_000)], [true, true, false, true, true]);
});

test("a Dahba address gets its deposit addresses once, and only so many new ones an asker", async () => {
  const [status, account] = await post("/deposit-address", { address: "dahba:alice" });
  assert.equal(status, 200);
  assert.deepEqual(account, { address: "dahba:alice", solana: "So1", base: "0x1", deposits: [] });
  // Asked again: the same, and nothing new is written
  assert.deepEqual((await post("/deposit-address", { address: "dahba:alice" }))[1], account);
  assert.deepEqual([book.accounts().length, added, asked], [1, [1n], [1n, 1n]]);
  assert.equal((await post("/deposit-address", { address: "not an address at all" }))[0], 400);
  assert.equal((await post("/deposit-address", {}))[0], 400);
  assert.equal((await post("/deposit-address", { address: "dahba:robert" }))[0], 200);
  assert.deepEqual(await post("/deposit-address", { address: "dahba:caroline" }), [429, { error: "Too many new addresses. Try again later." }]);
  assert.equal(book.accounts().length, 2);
  // The keeper away: nothing is made, and the asker is told to come back
  keeper.address = async () => {
    throw new Error("away");
  };
  assert.equal((await post("/deposit-address", { address: "dahba:david" }))[0], 503);
  assert.equal((await get("/account?address=dahba:alice"))[0], 200);
  assert.equal((await get("/account?address=dahba:nobody"))[0], 404);
});

test("what the door says about the dollars, a payout's price and a request", async () => {
  const [, info] = await get("/info");
  assert.deepEqual(
    [info.ticker, info.send_to, info.price, info.least_deposit, info.held, info.out, info.chains],
    ["USDC", "dahba:keeper", 0.000125, "1000000", "9000000", "8000000", [{ chain: "solana", name: "Solana", usdc: "mint", treasury: "solana-treasury", note: "solana:", paused: false }]],
  );
  // Dollars for a private address: said only where the keeper says it hands the token to one
  assert.equal(info.private_in, false);
  handsToPrivate = true;
  assert.equal((await get("/info"))[1].private_in, true);
  handsToPrivate = undefined;
  assert.deepEqual((await get("/payout-fee?to=SoBob"))[1], { chain: "solana", to: "SoBob", fee: "100000", note: "solana:SoBob", paused: false });
  assert.equal((await get("/payout-fee?to=nowhere"))[0], 400);
  // The chain named: the answer is for that chain, and an address written another way is refused
  assert.deepEqual((await get("/payout-fee?chain=solana&to=SoBob"))[1], { chain: "solana", to: "SoBob", fee: "100000", note: "solana:SoBob", paused: false });
  assert.deepEqual(await get("/payout-fee?chain=solana&to=nowhere"), [400, { error: "That is not a Solana address." }]);
  assert.deepEqual(await get("/payout-fee?chain=base&to=SoBob"), [400, { error: "Dollars cannot be paid out on that chain." }]);

  const id = "ab".repeat(32);
  assert.deepEqual((await get(`/withdrawal?id=${id}`))[1], { id, status: "unknown" });
  waiting = [{ id, amount: "5000000", note: "solana:SoBob", daa_score: 10, blocks_since: 40 }];
  assert.deepEqual((await get(`/withdrawal?id=${id}`))[1], { id, status: "confirming", amount: "5000000", blocks: 40, of: 100 });
  // Where fixed points are signed the wait is the one for a fixed point
  waiting = [{ id, amount: "5000000", note: "solana:SoBob", daa_score: 10, blocks_since: 4, standing: "young" }];
  assert.deepEqual((await get(`/withdrawal?id=${id}`))[1], { id, status: "confirming", amount: "5000000", blocks: 4, of: 12 });
  book.sawWithdrawal({ dahba_tx: id, amount: 5n * USD, note: "solana:SoBob", chain: "solana", to_address: "SoBob", fee: 0n, status: "listed", why: null, daa_score: 10n, seen_at: 5n });
  assert.equal((await get(`/withdrawal?id=${id}`))[1].status, "sending");
  assert.equal((await get("/withdrawal?id=nothing"))[0], 400);
  assert.equal((await get("/nothing"))[0], 404);
});

test("the chart's door, and a line that is told of trades and of an address's deposits", async () => {
  const move = (id: string, time: number, price: number) => ({ id, daa_score: BigInt(time), time: BigInt(time) * 1000n, kind: "buy" as const, price, before: 0.0001, coins: 100_000_000n, tokens: 2n * USD });
  book.sawMove(move("t1", 120, 0.000125));
  book.sawMove(move("t2", 130, 0.00013));
  assert.deepEqual((await get("/chart/history?symbol=DAH&resolution=1&from=0&to=1000"))[1], { s: "ok", t: [120], o: [0.0001], h: [0.00013], l: [0.0001], c: [0.00013], v: [4] });
  assert.equal((await get("/chart/symbols?symbol=DAH"))[1].name, "DAH/USDC");
  assert.deepEqual((await get("/chart/config"))[1].supported_resolutions, ["1", "5", "15", "60", "240", "1D"]);
  assert.deepEqual((await get("/trades?most=1"))[1].trades.map((trade: { id: string }) => trade.id), ["t2"]);

  const response = await fetch(`${at}/live?address=dahba:alice`);
  assert.equal(response.headers.get("content-type"), "text/event-stream");
  const reader = response.body!.pipeThrough(new TextDecoderStream()).getReader();
  let heard = "";
  const until = async (what: string) => {
    while (!heard.includes(what)) {
      const { value, done } = await reader.read();
      if (done) throw new Error(`the line closed before it said ${what}`);
      heard += value;
    }
  };
  // What stands, at once
  await until('"deposits":[]');
  book.addSweep({ chain: "solana", slot: 1n, amount: 25n * USD, coins: 200_000_000n, fee: FEE.publicFirst, sweep_tx: "sweep-1", raw: "raw", expires: 1n, seen_at: 9n });
  live.tell(book, waiting);
  // What it pays for the keeper's coins and the coins that go with it, beside what was paid in
  await until('"amount":"25000000","fee":"4100","coins":"200000000","status":"arriving"');
  // Nothing changed: nothing is said twice
  live.tell(book, waiting);
  live.trade(move("t3", 140, 0.00014));
  await until("event: trade");
  assert.equal(heard.split("event: account").length - 1, 2);
  await reader.cancel();
});
