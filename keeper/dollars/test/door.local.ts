// The door with made-up trades behind it, for trying the chart page with no chain at all:
// `node test/door.local.ts [port]`. Three days of trades, and a new one every few seconds.
//
// And a payment in, for trying the Receive window: `POST /try/deposit` with
// `{"address": "<a Dahba address that asked for its deposit addresses>", "amount": "<millionths>"}`.
// It is seen on Solana, taken in and handed out a moment apart, and pays for the keeper's coins as
// a real one does (flow.ts `termsOf`, at this world's price).

import type { IncomingMessage, ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { door, Live, type Desk } from "../src/api.ts";
import type { Move } from "../src/db.ts";
import { termsOf } from "../src/flow.ts";
import { FakeSide, world } from "./fakes.ts";

const { world: w, book, keeper } = world([new FakeSide("solana"), new FakeSide("base", true)]);
const live = new Live(w.settings);
// The wallet's screens on a stand-in name addresses as the real networks do, with no colon
keeper.address = async (text) => (text.startsWith("dahba") ? text : null);
let price = 0.000125;
let n = 0;
const trade = (at: number): Move => {
  const buy = Math.random() < 0.55;
  const dollars = Math.round((5 + Math.random() ** 3 * 900) * 1e6);
  const before = price;
  price = Math.max(0.000125, price * (1 + ((buy ? 1 : -1) * dollars) / 1e6 / 60_000));
  return {
    id: (++n).toString(16).padStart(64, "0"), daa_score: BigInt(n), time: BigInt(at), kind: buy ? "buy" : "sell", price, before,
    coins: BigInt(Math.round((dollars / 1e6 / price) * 1e8)), tokens: BigInt(dollars),
  };
};
const now = Date.now();
for (let at = now - 3 * 86_400_000; at < now; at += Math.round(20_000 + Math.random() * 400_000)) book.sawMove(trade(at));

const desk: Desk = {
  world: w,
  status: () => ({
    network: "Testnet", read: true, daa_score: 1, address: "dahbatest:keeper", token: "0".repeat(64), terms: keeper.terms, coins: "0", held: "0", out: "0",
    market: { coins: String(498_700_000n * 100_000_000n), tokens: "0", fees_owed: "0", price }, on_its_way: null, handed_out: 0, requests: 0, hands_to_private: true,
  }),
  heard: () => true,
  waiting: () => [],
  cover: () => undefined,
  addressesOf: (slot) => ({ solana_owner: `So${slot}`, solana_account: `SoAta${slot}`, evm_address: `0x${slot}` }),
  added: () => {},
  asked: () => {},
  chains: [
    { chain: "solana", name: "Solana", treasury: "SoTreasury", usdc: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v" },
    { chain: "base", name: "Base", treasury: "0xtreasury", usdc: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913" },
  ],
  mostNew: { each: 10, all: 100 },
};
const server = door(desk, live);

let tried = 0;
const tryDeposit = async (request: IncomingMessage, response: ServerResponse) => {
  const answer = (status: number, body: unknown) => {
    response.writeHead(status, { "content-type": "application/json", "access-control-allow-origin": "*" });
    response.end(JSON.stringify(body, (_, part) => (typeof part === "bigint" ? part.toString() : part)));
  };
  let asked: { address?: string; amount?: string };
  try {
    let read = "";
    for await (const piece of request) read += piece;
    asked = JSON.parse(read);
  } catch {
    return answer(400, { error: "Send an address and an amount." });
  }
  const account = book.account(asked.address ?? "");
  if (!account) return answer(404, { error: "No deposit address was asked for that address yet." });
  const amount = BigInt(asked.amount ?? "0");
  const terms = termsOf(w, account, amount, !book.giftGiven(account.slot));
  if (!terms) return answer(400, { error: "That would not pay for its own hand-out." });
  const sweep = `try-${++tried}`;
  book.addSweep({ chain: "solana", slot: account.slot, amount, ...terms, sweep_tx: sweep, raw: "raw", expires: 1n, seen_at: w.now() });
  const id = book.depositsOf(account.slot, 1)[0].id;
  live.tell(book, []);
  setTimeout(() => {
    book.sweepIsFinal(id, w.now());
    live.tell(book, []);
    setTimeout(() => {
      book.depositIsHanded(id, `token-${sweep}`, terms.coins > 0n ? `coins-${sweep}` : null, w.now());
      live.tell(book, []);
    }, 700);
  }, 700);
  answer(200, { ...terms, lands: amount - terms.fee });
};
// The door's own answers, and the one above beside them
const [answers] = server.listeners("request") as ((request: IncomingMessage, response: ServerResponse) => void)[];
server.removeAllListeners("request");
server.on("request", (request: IncomingMessage, response: ServerResponse) =>
  request.method === "POST" && request.url === "/try/deposit" ? void tryDeposit(request, response) : answers.call(server, request, response),
);
server.listen(Number(process.argv[2] ?? 18093), "127.0.0.1", () => console.log(`the door with made-up trades: http://127.0.0.1:${(server.address() as AddressInfo).port}`));
setInterval(() => {
  const made = trade(Date.now());
  book.sawMove(made);
  live.trade(made);
}, 4_000);
