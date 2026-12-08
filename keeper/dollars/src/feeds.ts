// What the chains push: a line that says "something reached this deposit address". A push is a
// hint and nothing more: what is taken in is what the flow then reads at the address itself. So
// a push that is missed costs time, never money, and the slow look over every address finds it.

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

/** A socket that asks again for all it listens to whenever it comes back */
class Line {
  private socket: WebSocket | undefined;
  private tries = 0;
  private next = 1;
  private beat: ReturnType<typeof setInterval> | undefined;
  private closed = false;
  private readonly url: string;
  private readonly name: string;
  private readonly onOpen: (line: Line) => void;
  private readonly onHeard: (message: { [key: string]: Json }) => void;
  private readonly log: (line: string) => void;

  constructor(name: string, url: string, onOpen: (line: Line) => void, onHeard: (message: { [key: string]: Json }) => void, log: (line: string) => void) {
    this.name = name;
    this.url = url;
    this.onOpen = onOpen;
    this.onHeard = onHeard;
    this.log = log;
    this.open();
  }

  private open(): void {
    if (this.closed) return;
    const socket = new WebSocket(this.url);
    this.socket = socket;
    socket.addEventListener("open", () => {
      this.tries = 0;
      this.log(`${this.name}: listening`);
      this.onOpen(this);
      // A line nobody speaks on is closed by the far end
      this.beat = setInterval(() => this.ask("ping", []), 30_000);
    });
    socket.addEventListener("message", (event) => {
      try {
        this.onHeard(JSON.parse(String(event.data)));
      } catch {
        // Not a line of ours
      }
    });
    const again = () => {
      if (this.socket !== socket) return;
      this.socket = undefined;
      clearInterval(this.beat);
      const wait = [1, 2, 5, 10, 30][Math.min(this.tries++, 4)];
      if (!this.closed) setTimeout(() => this.open(), wait * 1000);
    };
    socket.addEventListener("close", again);
    socket.addEventListener("error", again);
  }

  /** Asks, if the line is up. What is asked while it is down is asked again by `onOpen` when it is back. */
  ask(method: string, params: Json[]): number {
    const id = this.next++;
    if (this.socket?.readyState === WebSocket.OPEN) {
      this.socket.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    }
    return id;
  }

  /** Drops the line and takes it up again: everything is asked for anew */
  again(): void {
    this.socket?.close();
  }

  close(): void {
    this.closed = true;
    clearInterval(this.beat);
    this.socket?.close();
  }
}

/** Every text in what was heard */
function texts(heard: Json, into: Set<string>): void {
  if (typeof heard === "string") into.add(heard);
  else if (Array.isArray(heard)) heard.forEach((part) => texts(part, into));
  else if (heard && typeof heard === "object") Object.values(heard).forEach((part) => texts(part, into));
}

export interface Feed {
  /** The addresses changed: listen to these from now on */
  listenTo(addresses: string[]): void;
  close(): void;
}

/**
 * Solana, through Helius's `transactionSubscribe`: one subscription for every deposit token
 * account, told of transactions once they are final. `onHint` gets each of ours a transaction names.
 */
export function solanaFeed(url: string, onHint: (tokenAccount: string) => void, onBack: () => void, log: (line: string) => void, settled: "confirmed" | "finalized" = "confirmed"): Feed {
  let ours = new Set<string>();
  let more = 0;
  const subscribe = (line: Line, addresses: string[]) => {
    if (addresses.length === 0) return;
    line.ask("transactionSubscribe", [
      { accountInclude: addresses, vote: false, failed: false },
      { commitment: settled, encoding: "jsonParsed", transactionDetails: "accounts", maxSupportedTransactionVersion: 0, showRewards: false },
    ]);
  };
  const line = new Line("solana feed", url, (line) => ((more = 0), subscribe(line, [...ours]), onBack()), (message) => {
    if (message.method !== "transactionNotification") return;
    const named = new Set<string>();
    texts(message.params ?? null, named);
    for (const text of named) if (ours.has(text)) onHint(text);
  }, log);
  return {
    listenTo(addresses) {
      const fresh = addresses.filter((address) => !ours.has(address));
      ours = new Set(addresses);
      if (fresh.length === 0) return;
      // The new ones get a subscription of their own, so the line is never down for them. Now
      // and then the line is taken up again, and everything is one subscription once more.
      if (++more > MORE_SUBSCRIPTIONS) line.again();
      else subscribe(line, fresh);
    },
    close: () => line.close(),
  };
}

/**
 * Solana, through what every node has: `accountSubscribe`, one subscription for each deposit
 * token account. The node says when the account changes, which it does when dollars reach it
 * (also the first time, when the payment opens it). For a node that is not Helius's, and for as
 * long as the addresses are few: a public node takes some hundreds of subscriptions on a line.
 */
export function solanaAccountsFeed(url: string, onHint: (tokenAccount: string) => void, onBack: () => void, log: (line: string) => void, settled: "confirmed" | "finalized" = "confirmed"): Feed {
  let ours = new Set<string>();
  // What was asked and has no answer yet, by the question's number, and what is listened to, by the subscription's
  const asked = new Map<number, string>();
  const heard = new Map<number, string>();
  let refused = 0;
  const subscribe = (line: Line, addresses: string[]) => {
    // Of the account only its amount is sent: eight bytes, and the hint needs none of them
    for (const address of addresses) asked.set(line.ask("accountSubscribe", [address, { encoding: "base64", commitment: settled, dataSlice: { offset: 64, length: 8 } }]), address);
  };
  const line = new Line("solana feed", url, (line) => (asked.clear(), heard.clear(), subscribe(line, [...ours]), onBack()), (message) => {
    if (typeof message.id === "number" && asked.has(message.id)) {
      const address = asked.get(message.id)!;
      asked.delete(message.id);
      if (typeof message.result === "number") heard.set(message.result, address);
      // Told once in a while: the slow look still finds what such an address is paid
      else if (refused++ % 100 === 0) log(`solana feed: the node took no subscription for ${address}: ${JSON.stringify(message.error ?? null).slice(0, 200)}`);
      return;
    }
    if (message.method !== "accountNotification") return;
    const subscription = (message.params as { subscription?: Json } | undefined)?.subscription;
    const address = typeof subscription === "number" ? heard.get(subscription) : undefined;
    if (address) onHint(address);
  }, log);
  return {
    listenTo(addresses) {
      const fresh = addresses.filter((address) => !ours.has(address));
      ours = new Set(addresses);
      subscribe(line, fresh);
    },
    close: () => line.close(),
  };
}

/** How many subscriptions are added to a line before it is taken up again as one */
const MORE_SUBSCRIPTIONS = 50;
const TRANSFER = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";
/** The most addresses one subscription names */
const ADDRESSES_A_SUBSCRIPTION = 900;

/**
 * Base, through the node's `eth_subscribe`: transfers of USDC to our deposit addresses.
 * `onHint` gets the address paid, in small letters.
 */
export function evmFeed(url: string, usdc: string, onHint: (address: string) => void, onBack: () => void, log: (line: string) => void): Feed {
  let ours = new Set<string>();
  let more = 0;
  const subscribe = (line: Line, addresses: string[]) => {
    for (let at = 0; at < addresses.length; at += ADDRESSES_A_SUBSCRIPTION) {
      const to = addresses.slice(at, at + ADDRESSES_A_SUBSCRIPTION).map((address) => `0x${address.slice(2).padStart(64, "0")}`);
      line.ask("eth_subscribe", ["logs", { address: usdc, topics: [TRANSFER, null, to] }]);
    }
  };
  const line = new Line("base feed", url, (line) => ((more = 0), subscribe(line, [...ours]), onBack()), (message) => {
    const params = message.params as { result?: { topics?: string[]; removed?: boolean } } | undefined;
    const topics = message.method === "eth_subscription" ? params?.result?.topics : undefined;
    if (topics?.[0] === TRANSFER && typeof topics[2] === "string") onHint(`0x${topics[2].slice(-40).toLowerCase()}`);
  }, log);
  return {
    listenTo(addresses) {
      const all = addresses.map((address) => address.toLowerCase());
      const fresh = all.filter((address) => !ours.has(address));
      ours = new Set(all);
      if (fresh.length === 0) return;
      if (++more > MORE_SUBSCRIPTIONS) line.again();
      else subscribe(line, fresh);
    },
    close: () => line.close(),
  };
}
