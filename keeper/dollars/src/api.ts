// The door the wallets and the chart use. Anybody may ask: it gives a Dahba address its deposit
// addresses, says how a deposit or a request is coming along, prices a payout, and serves the
// market's chart. Nothing here moves money: that is the flow's, on what the chains say.

import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { config, history, symbol } from "./candles.ts";
import type { Account, Book, Chain, Move, Withdrawal } from "./db.ts";
import { stopped, waitOf, type Settings, type World } from "./flow.ts";
import type { KeeperStatus, Request } from "./keeper.ts";

/** What the door needs from the program around it */
export interface Desk {
  world: World;
  /** What the keeper said last */
  status(): KeeperStatus | undefined;
  /** Whether the keeper answered a little while ago */
  heard(): boolean;
  waiting(): Request[];
  cover(): { held: bigint; out: bigint } | undefined;
  /** The deposit addresses a slot's keys have */
  addressesOf(slot: bigint): Pick<Account, "solana_owner" | "solana_account" | "evm_address">;
  /** An account was written down */
  added(account: Account): void;
  /** A wallet asked for its deposit address */
  asked(slot: bigint): void;
  /** What each chain is called and which dollar it takes */
  chains: { chain: Chain; name: string; usdc: string; treasury: string }[];
  /** The header the real asker's address is in, behind a proxy */
  askerHeader?: string;
  /** How many new deposit addresses one asker gets an hour, and all askers together */
  mostNew: { each: number; all: number };
}

const text = (value: unknown): string => JSON.stringify(value, (_, part) => (typeof part === "bigint" ? part.toString() : part));

/** Counts what each asker did in the last while */
export class Limit {
  private readonly seen = new Map<string, number[]>();
  private readonly most: number;
  private readonly within: number;

  constructor(most: number, withinSeconds: number) {
    this.most = most;
    this.within = withinSeconds * 1000;
  }

  /** Whether `who` may once more, and counts it if so */
  takes(who: string, now = Date.now()): boolean {
    const times = (this.seen.get(who) ?? []).filter((time) => time > now - this.within);
    if (times.length >= this.most) {
      this.seen.set(who, times);
      return false;
    }
    times.push(now);
    this.seen.set(who, times);
    if (this.seen.size > 50_000) {
      for (const [other, theirs] of this.seen) if (theirs.every((time) => time <= now - this.within)) this.seen.delete(other);
    }
    return true;
  }
}

export const tradeView = (move: Move) => ({
  id: move.id, time: Number(move.time), side: move.kind, price: move.price, coins: move.coins.toString(), dollars: move.tokens.toString(),
});

/** An address's deposit addresses and its last deposits, as its wallet shows them */
export function accountView(book: Book, account: Account) {
  return {
    address: account.dahba_address,
    solana: account.solana_owner,
    base: account.evm_address,
    deposits: book.depositsOf(account.slot, 20).map((deposit) => ({
      chain: deposit.chain,
      // What was paid in, in millionths. The wallet gets it less `fee`, which is kept for the
      // keeper's coins; `coins` (sompi) go with it, on an address's first deposit.
      amount: deposit.amount,
      fee: deposit.fee,
      coins: deposit.coins,
      // The wallet says two things: on its way, and there
      status: deposit.status === "handed" ? "done" : "arriving",
      // And how far one on its way is: 1 seen on its chain and being taken in, 2 taken in and
      // being paid out on Dahba, 3 there
      step: deposit.status === "sweeping" ? 1 : deposit.status === "swept" ? 2 : 3,
      id: deposit.sweep_tx,
      dahba_tx: deposit.token_tx,
      at: deposit.seen_at,
      done_at: deposit.handed_at,
    })),
  };
}

export function withdrawalView(book: Book, waiting: Request[], settings: Settings, id: string) {
  const known: Withdrawal | undefined = book.withdrawal(id);
  if (known) {
    return {
      id, status: known.status === "listed" ? "sending" : known.status, amount: known.amount, fee: known.fee, chain: known.chain,
      to: known.to_address, why: known.why, out_tx: known.status === "paid" ? known.out_tx : null, at: known.seen_at, paid_at: known.paid_at,
    };
  }
  const request = waiting.find((request) => request.id === id);
  // It can still drop out of Dahba's chain: how far along it is
  if (request) return { id, status: "confirming", amount: request.amount, blocks: request.blocks_since, of: waitOf(request, settings) };
  return { id, status: "unknown" };
}

interface Listener {
  response: ServerResponse;
  slot?: bigint;
  withdrawal?: string;
  said: Map<string, string>;
}

/** The open lines of the wallets and charts that are told when something changes */
export class Live {
  private readonly listeners = new Set<Listener>();
  private readonly beat: ReturnType<typeof setInterval>;
  private readonly settings: Settings;

  constructor(settings: Settings) {
    this.settings = settings;
    // A line nothing is said on is cut by what is in between
    this.beat = setInterval(() => this.listeners.forEach((listener) => listener.response.write(": still here\n\n")), 25_000);
    this.beat.unref();
  }

  get count(): number {
    return this.listeners.size;
  }

  private static say(listener: Listener, event: string, data: unknown): void {
    listener.response.write(`event: ${event}\ndata: ${text(data)}\n\n`);
  }

  /** Says to one listener what is new for it since it was last told */
  private tellOne(listener: Listener, book: Book, waiting: Request[]): void {
    const say = (event: string, data: unknown) => {
      const now = text(data);
      if (listener.said.get(event) === now) return;
      listener.said.set(event, now);
      Live.say(listener, event, data);
    };
    const account = listener.slot === undefined ? undefined : book.accountAt(listener.slot);
    if (account) say("account", accountView(book, account));
    if (listener.withdrawal) say("withdrawal", withdrawalView(book, waiting, this.settings, listener.withdrawal));
  }

  add(response: ServerResponse, book: Book, waiting: Request[], slot?: bigint, withdrawal?: string): void {
    response.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store", "x-accel-buffering": "no", "access-control-allow-origin": "*" });
    const listener: Listener = { response, slot, withdrawal, said: new Map() };
    this.listeners.add(listener);
    response.on("close", () => this.listeners.delete(listener));
    response.write("retry: 2000\n\n");
    this.tellOne(listener, book, waiting);
  }

  trade(move: Move): void {
    this.listeners.forEach((listener) => Live.say(listener, "trade", tradeView(move)));
  }

  tell(book: Book, waiting: Request[]): void {
    this.listeners.forEach((listener) => (listener.slot !== undefined || listener.withdrawal) && this.tellOne(listener, book, waiting));
  }

  close(): void {
    clearInterval(this.beat);
    this.listeners.forEach((listener) => listener.response.end());
  }
}

/** The most lines open at once, and from one asker */
const [MOST_LINES, MOST_LINES_EACH] = [5_000, 20];

class Said extends Error {
  readonly status: number;

  constructor(status: number, why: string) {
    super(why);
    this.status = status;
  }
}

async function bodyOf(request: IncomingMessage): Promise<Record<string, unknown>> {
  let read = "";
  for await (const piece of request) {
    read += piece;
    if (read.length > 2_000) throw new Said(413, "Too much.");
  }
  try {
    const body = JSON.parse(read || "{}");
    if (body && typeof body === "object" && !Array.isArray(body)) return body;
  } catch {
    // Said below
  }
  throw new Said(400, "That is not a request this door reads.");
}

export function door(desk: Desk, live: Live): Server {
  const { world } = desk;
  const { book } = world;
  const fresh = new Limit(desk.mostNew.each, 3600);
  const freshAll = new Limit(desk.mostNew.all, 3600);
  const lines = new Map<string, number>();

  /** The account of a Dahba address, written the way the keeper writes it */
  const accountOf = async (address: unknown, asker: string, make: boolean): Promise<Account | undefined> => {
    if (typeof address !== "string" || address.length < 10 || address.length > 120) throw new Said(400, "That is not a Dahba address.");
    const known = book.account(address.trim());
    if (known || !make) return known;
    let written: string | null;
    try {
      written = await world.keeper.address(address.trim());
    } catch {
      throw new Said(503, "Not just now. Try again in a moment.");
    }
    if (!written) throw new Said(400, "That is not a Dahba address.");
    const again = book.account(written);
    if (again) return again;
    if (!fresh.takes(asker) || !freshAll.takes("all")) throw new Said(429, "Too many new addresses. Try again later.");
    // No waiting between the slot and its account: no two addresses get one slot
    const slot = book.nextSlot();
    book.addAccount({ slot, dahba_address: written, ...desk.addressesOf(slot), created_at: world.now() });
    const account = book.accountAt(slot)!;
    desk.added(account);
    world.log(`slot ${slot} is ${written}`);
    return account;
  };

  const info = () => {
    const status = desk.status();
    const cover = desk.cover();
    return {
      network: status?.network ?? null,
      ticker: status?.terms?.ticker ?? null,
      decimals: status?.terms?.decimals ?? null,
      token: status?.token ?? null,
      // Where the token is sent, with a note, to take dollars out
      send_to: status?.address ?? null,
      price: status?.market?.price ?? null,
      market: status?.market ? { coins: status.market.coins, dollars: status.market.tokens } : null,
      least_deposit: world.settings.leastDeposit,
      // Whether dollars are taken in for a private address of Dahba too: the keeper then hands
      // them into the token's private side, and the chain names no receiver
      private_in: status?.hands_to_private === true,
      gift: world.settings.gift,
      // How many blocks a payment out waits on Dahba, as a rule
      wait_blocks: world.settings.fixedDepth,
      held: cover?.held ?? null,
      out: cover?.out ?? null,
      chains: desk.chains.map((chain) => ({ ...chain, note: `${chain.chain}:`, paused: stopped.has(chain.chain) })),
    };
  };

  const answer = async (request: IncomingMessage, url: URL, asker: string): Promise<unknown> => {
    const route = `${request.method} ${url.pathname}`;
    const query = url.searchParams;
    switch (route) {
      case "GET /health":
        return { ok: desk.heard() };
      case "GET /info":
        return info();
      case "POST /deposit-address": {
        const account = (await accountOf((await bodyOf(request)).address, asker, true))!;
        desk.asked(account.slot);
        return accountView(book, account);
      }
      case "GET /account": {
        const account = await accountOf(query.get("address"), asker, false);
        if (!account) throw new Said(404, "No deposit address was asked for that address yet.");
        return accountView(book, account);
      }
      case "GET /withdrawal": {
        const id = query.get("id") ?? "";
        if (!/^[0-9a-f]{64}$/.test(id)) throw new Said(400, "That is not a transaction.");
        return withdrawalView(book, desk.waiting(), world.settings, id);
      }
      case "GET /payout-fee": {
        const to = (query.get("to") ?? "").trim();
        // The chain is the one the asker names: several chains write their addresses alike, so the
        // address alone does not say it. An app from before the chain was named sends none, and
        // is answered by how the address is written.
        const named = query.get("chain");
        const sides = [...world.sides.values()];
        const side = named === null ? sides.find((side) => side.isAddress(to)) : sides.find((side) => side.chain === named);
        if (!side) throw new Said(400, named === null ? "Dollars cannot be paid to that address." : "Dollars cannot be paid out on that chain.");
        if (!side.isAddress(to)) throw new Said(400, `That is not a ${desk.chains.find((each) => each.chain === side.chain)?.name ?? side.chain} address.`);
        try {
          return { chain: side.chain, to, fee: await side.payoutFee(to), note: `${side.chain}:${to}`, paused: stopped.has(side.chain) };
        } catch {
          throw new Said(503, "Not just now. Try again in a moment.");
        }
      }
      case "GET /trades":
        return { trades: book.lastTrades(Math.min(Math.max(Number(query.get("most")) || 50, 1), 500)).map(tradeView) };
      case "GET /chart/config":
        return config();
      case "GET /chart/time":
        return Math.floor(Date.now() / 1000);
      case "GET /chart/symbols":
        return symbol(desk.status()?.terms?.ticker ?? "USDC");
      case "GET /chart/history": {
        const countback = Number(query.get("countback"));
        return history(book, query.get("resolution") ?? "", Number(query.get("from")) || 0, Number(query.get("to")) || 0, countback > 0 ? countback : undefined);
      }
      default:
        throw new Said(404, "Nothing is here.");
    }
  };

  return createServer(async (request, response) => {
    const url = new URL(request.url ?? "/", "http://door");
    const named = desk.askerHeader ? request.headers[desk.askerHeader] : undefined;
    const asker = (Array.isArray(named) ? named[0] : named) ?? request.socket.remoteAddress ?? "";
    const open = { "access-control-allow-origin": "*" };
    if (request.method === "OPTIONS") {
      response.writeHead(204, { ...open, "access-control-allow-methods": "GET, POST", "access-control-allow-headers": "content-type", "access-control-max-age": "86400" }).end();
      return;
    }
    try {
      if (request.method === "GET" && url.pathname === "/live") {
        const address = url.searchParams.get("address");
        const withdrawal = url.searchParams.get("withdrawal") ?? undefined;
        if (withdrawal !== undefined && !/^[0-9a-f]{64}$/.test(withdrawal)) throw new Said(400, "That is not a transaction.");
        const account = address ? await accountOf(address, asker, false) : undefined;
        const theirs = lines.get(asker) ?? 0;
        if (live.count >= MOST_LINES || theirs >= MOST_LINES_EACH) throw new Said(429, "Too many open lines.");
        lines.set(asker, theirs + 1);
        response.on("close", () => {
          const left = (lines.get(asker) ?? 1) - 1;
          if (left > 0) lines.set(asker, left);
          else lines.delete(asker);
        });
        if (account) desk.asked(account.slot);
        live.add(response, book, desk.waiting(), account?.slot, withdrawal);
        return;
      }
      const said = await answer(request, url, asker);
      response.writeHead(200, { ...open, "content-type": "application/json", "cache-control": "no-store" }).end(text(said));
    } catch (why) {
      const status = why instanceof Said ? why.status : 500;
      if (status === 500) world.log(`the door: ${request.method} ${url.pathname}: ${(why as Error).message}`);
      response.writeHead(status, { ...open, "content-type": "application/json", "cache-control": "no-store" }).end(text({ error: status === 500 ? "Something went wrong." : (why as Error).message }));
    }
  });
}
