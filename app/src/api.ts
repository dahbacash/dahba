import { invoke as call } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { watched } from "./diagnostics";

/** Every command goes through here, so that what was done and what failed can be told (see `diagnostics.ts`) */
const invoke = watched(call);

/** `has_password`: whether opening the wallet takes a password. One without a password opens by itself. */
/** `replaces`: whether a wallet can be put in the place of the one that is here. A program before 0.2.25 does not say. */
/** `memos`: whether a private payment can carry a note (`Payment.memo`). A program before 0.2.70 does not say, and would send the payment without it. */
export type Status = { has_wallet: boolean; unlocked: boolean; has_password: boolean; replaces?: boolean; memos?: boolean };

/** Whether the wallet's engine takes a note with a private payment, as it said last (`Status.memos`) */
let memosTaken = false;
export const takesMemos = () => memosTaken;

/** The most a note holds, in bytes of UTF-8 (`dahba_wallet::MEMO_LEN`) */
export const MEMO_BYTES = 280;

/** How many words a seed phrase has: the one length a wallet is made with and restored from */
export const SEED_WORDS = 12;

/** The kinds of line the wallet's history has, by the names the list is asked for by */
export const KINDS = ["sent", "sent_privately", "received", "received_privately", "moved_to_private", "moved_to_public", "mined", "combined", "swapped"] as const;
export type Kind = (typeof KINDS)[number];

/**
 * `kind` is what happened in the words shown, `type` the name of that kind (one of `KINDS`, or one
 * of a later version). `asset`: the ticker of the token the amount is of; the coin where there is
 * none. A swap (`direction` "swap") has what came as its amount and what was paid for it in `paid`.
 */
export type ActivityRow = {
  id: string;
  kind: string;
  type: string;
  direction: "in" | "out" | "move" | "swap";
  amount: string;
  private: boolean;
  time: number;
  asset?: string;
  paid?: { amount: string; asset?: string };
  /** The note that went with a private payment, for its two sides alone. Somebody else's words: shown as plain text. */
  memo?: string;
};

export type Overview = {
  total: string;
  public: string;
  public_spendable: string;
  private: string;
  private_spendable: string;
  /** How many separate pieces the private balance that can be spent is in. Every mined block is one. */
  private_pieces: number;
  /** How many pieces one transaction can use */
  pieces_per_payment: number;
  /** Whether the wallet combines pieces by itself */
  auto_combine: boolean;
  /** Whether it is making the proof for a combining right now */
  combining: boolean;
  public_address: string;
  private_address: string;
  /** The newest payments, without mining rewards and the wallet's own combinings: where the screens see that a payment has landed. The list itself is `Transactions`. */
  activity: ActivityRow[];
  network: string;
  /** Whether that is the test network that lives on this computer only */
  test: boolean;
  /** Whether that is the public test network. Left out where the wallet cannot go from the main network to it and back. */
  test_network?: boolean;
  blocks: number;
  peers: number;
  up_to_date: boolean;
  /** How much of the chain the wallet has read, from 0 to 1. Not there where that is not known, or from an older wallet. */
  read_part?: number | null;
  /** While the coins the wallet may have mined are still being looked for behind its payments: how much of the chain that has covered, from 0 to 1 */
  checking_part?: number | null;
  /** The payments this app sent that the chain has taken in, a moment before the activity shows them */
  landed?: string[];
  /** How many mined coins a browser wallet only counts: they are in the private balance and are not paid from this browser. Left out by the app on a computer, which holds every one. */
  counted_only?: number;
};

/** What mines in this app and what the network is doing: asked when the mining figures are opened */
export type Miner = {
  /** What was picked to mine with: "fastest", "processor" or the name of a graphics card */
  with: string;
  /** The graphics cards of this computer, by their names */
  cards: string[];
  /** The graphics card that mines, by its name; null while the processor does */
  card: string | null;
  /** The processor's name; empty when the system does not say */
  processor: string;
  /** How many of the processor's threads mine, and how many it has */
  threads: number;
  of_threads: number;
  algorithm: string;
  network_hashrate: number | null;
  difficulty: number | null;
  /** What one block pays, in coins, by the block this app last worked on: null before it has mined. An app up to 0.2.57 does not say. */
  reward?: number | null;
  /** Whether the app is mining right now. An app before 0.2.12 does not say. */
  mining?: boolean;
  /** Whether mining with no end was going on when the app started again for a newer version of itself: it is then started again, once */
  resumes?: boolean;
};

/** Told once a second while mining: hashes a second of this app and of all miners together, and the next block's difficulty */
/** `card`: the graphics card that mines, by its name; null while the processor does */
/**
 * What a mining earns, measured by the program from the chain itself (`earning.rs` there). An app up to 0.2.57 says none of it.
 * `reward`: what one block pays right now, in coins, read off the block the app works on.
 * `kept`: the part of this mining's blocks that the chain pays, 0 to 1; null until enough were asked about.
 * `finds`: blocks a second the mining can expect to find. `earns`: coins a second it can expect; null before it has worked on a block.
 */
export type MiningStats = {
  hashrate: number;
  network_hashrate: number | null;
  difficulty: number | null;
  card?: string | null;
  reward?: number | null;
  kept?: number | null;
  finds?: number | null;
  earns?: number | null;
};

/** A large count in three figures and a letter: 3.42 M, 18.7 k. The letter is "" under a thousand. */
export function scaled(value: number): [string, string] {
  const units = ["", "k", "M", "G", "T", "P", "E"];
  let unit = 0;
  let rest = Math.max(0, value);
  while (rest >= 999.5 && unit < units.length - 1) {
    rest /= 1000;
    unit += 1;
  }
  const digits = rest >= 99.95 || (unit === 0 && Number.isInteger(rest)) ? 0 : rest >= 9.995 ? 1 : 2;
  return [rest.toFixed(digits), units[unit]];
}

/** Lines of the wallet's history, newest first. `more`: it holds more of the kinds asked for. */
export type Transactions = { rows: ActivityRow[]; more: boolean };

/** `transactions` is how many the payment is sent as: more than one when private funds are in many pieces. */
/** `brings`: how much the wallet's other balance sends over first, where the one paid from is short. A program before 0.2.68 does not say. */
export type Quote = { transactions: number; fee: string; total: string; to_private: boolean; brings?: string };
/** What combining pieces of the private balance came to: the new single piece and the fee paid */
export type Combined = { id: string; amount: string; fee: string };
export type Balance = "public" | "private";
/** `available` is the newer version of the app that can be installed, if there is one */
/** `small`: newer screens for this version are on offer, taken in seconds and without a restart. */
/** `installing`: one is being fetched and put in place, pressed for or taken by the app itself (a program before 0.2.30 does not say) */
/** `needed`: this version is behind the network's rules, and the newer one is what it takes to keep going */
export type UpdateStatus = { available: string | null; small: boolean; automatic: boolean; installing?: boolean; needed?: boolean };
export type UpdateProgress = { done: number; total: number | null };

/** One token that trades in a market, and what the wallet holds of it. Amounts are whole tokens, as text. */
export type TokenRow = {
  id: string;
  name: string;
  ticker: string;
  decimals: number;
  /** Coins for one whole token */
  price: number;
  /** The coins that trade in its market, and the tokens in it */
  coins: string;
  in_market: string;
  /** What the wallet holds of it: its public and its private part together */
  held: string;
  /** The two parts of that. An engine from before tokens had a private side in the apps says neither: all it holds is public. */
  public?: string;
  private?: string;
};

export type Tokens = {
  /** Whether this network has tokens, and the wallet has read enough of the chain to show them */
  on: boolean;
  network: string;
  /** The wallet's first public address: the same in every app that holds the seed phrase */
  first_address: string;
  tokens: TokenRow[];
};

/** "buy" pays coins for the token, "sell" gives the token for coins */
export type Side = "buy" | "sell";

/** A swap as it would go through right now, with everything the wallet does before it by itself */
export type SwapQuote = {
  side: Side;
  ticker: string;
  /** Tokens got (a buy) or given (a sale) */
  tokens: string;
  /** Coins paid (a buy) or got (a sale) */
  coins: string;
  /** The fee the trade leaves in the market, and whether that is tokens and not coins */
  market_fee: string;
  fee_in_tokens: boolean;
  network_fee: string;
  /** How many transactions it takes in all */
  transactions: number;
  /** Coins that stay under the tokens held; with a minus, coins that come back from under them */
  under: string;
  /** Coins for one whole token: in the market now, in this trade, and after it */
  price_now: number;
  price: number;
  price_after: number;
  /** What the other balance sends over first. A program before 0.2.68 does not say. */
  brings?: Brings;
};

export type Traded = { id: string; tokens: string; coins: string };

/** What a payment of a token takes: `under` is the coins that go with it */
/** What one of the wallet's balances sends over to the other first, where the one a trade or a payment is made from is short */
export type Brings = { amount: string; ticker: string; from: Balance };
/** `brings`: a program before 0.2.68 does not say */
export type TokenQuote = { ticker: string; network_fee: string; transactions: number; under: string; brings?: Brings };

export type Swap = { token: string; side: Side; amount: string };
/**
 * `from`: the part of the balance it is paid from. Left out, the public part, and the private one
 * made public first for what that lacks. `to` left out (with `from`) means the wallet's own other
 * part: a move. `note`: a few words that go with the payment, in the open.
 */
/** `note`: words in the open, for a payment to a public address. `memo`: a note sealed for the two sides of a payment to a private one. */
export type TokenPayment = { token: string; from?: Balance; to?: string; amount: string; note?: string; memo?: string };

/** `to` left out means the wallet's own other balance. `memo`: a note for a payment to a private address, which only its two sides read. */
export type Payment = { from: Balance; to?: string; amount: string; memo?: string };

/**
 * What pays out of the wallet is made one after the other. A payment is made behind its window,
 * which can be closed and the next one pressed while the first is still being proven: the wallet
 * picks what a payment is paid from when it makes it, and two made at once could pick the same,
 * of which the node takes one.
 */
/**
 * A payment that goes as several transactions stopped part of the way: `paid` of it is with the
 * node, under the transaction `id`, and `why` says how much went and how much did not. What is
 * sent again is the rest, and not all of it.
 */
export class SentInPart extends Error {
  constructor(
    readonly why: string,
    readonly paid: string,
    readonly id: string,
  ) {
    super(why);
  }
}

let turn: Promise<unknown> = Promise.resolve();
function inTurn<T>(make: () => Promise<T>): Promise<T> {
  const mine = turn.then(make, make);
  turn = mine.catch(() => undefined);
  return mine;
}

export const api = {
  status: () =>
    invoke<Status>("status").then((status) => {
      memosTaken = status.memos === true;
      return status;
    }),
  newSeedPhrase: () => invoke<string>("new_seed_phrase", { words: SEED_WORDS }),
  /** An empty password makes a wallet which opens without one */
  /** `replace`: in the place of the wallet that is here, which is gone then (a password that was forgotten) */
  createWallet: (phrase: string, password: string, replace = false) => invoke<void>("create_wallet", replace ? { phrase, password, replace } : { phrase, password }),
  unlock: (password: string) => invoke<void>("unlock", { password }),
  lock: () => invoke<void>("lock"),
  seedPhrase: (password: string) => invoke<string>("seed_phrase", { password }),
  overview: () => invoke<Overview>("overview"),
  /** The newest `limit` lines of the history that are of one of `kinds`; with none named, of every kind */
  transactions: (kinds: readonly string[], limit: number) => invoke<Transactions>("transactions", { kinds, limit }),
  newPublicAddress: () => invoke<string>("new_public_address"),
  newPrivateAddress: () => invoke<string>("new_private_address"),
  quote: (payment: Payment) => invoke<Quote>("quote", payment),
  /** `fee` is the fee the screen showed. The payment is not sent if it would now cost more. */
  /**
   * Of these transactions, the ones the node still holds for a block to take. Asked of payments
   * that show in no block long after they were sent. An app from before this knows no such call.
   */
  waits: (ids: string[]) => invoke<string[]>("waits", { ids }),
  /**
   * Has the payment proven while its form is still being read, so that sending it is quick. The
   * proof stays in the app until the payment is sent. An app from before this knows no such call.
   */
  proveAhead: (payment: Payment) => invoke<void>("prove_ahead", payment),
  /** Refused with `SentInPart` where part of it went out: the wallet says after each transaction how much is paid so far */
  send: (payment: Payment, fee: string) =>
    inTurn(async () => {
      let part: { paid: string; id: string } | null = null;
      const stop = await listen<{ paid?: string; id?: string }>("send-progress", ({ payload }) => {
        if (payload.paid && payload.id) part = { paid: payload.paid, id: payload.id };
      }).catch(() => () => undefined);
      try {
        return await invoke<string>("send", { ...payment, fee });
      } catch (err) {
        const went = part as { paid: string; id: string } | null;
        if (went && typeof err === "string") throw new SentInPart(err, went.paid, went.id);
        throw err;
      } finally {
        stop();
      }
    }),
  /** The tokens that trade, and what the wallet holds of each */
  tokens: () => invoke<Tokens>("tokens"),
  /** A buy's amount is in coins, all it pays; a sale's is in tokens */
  swapQuote: (swap: Swap) => invoke<SwapQuote>("swap_quote", swap),
  /** `least`: the least it may bring for it to go out, tokens for a buy and coins for a sale */
  swap: (swap: Swap, least: string) => inTurn(() => invoke<Traded>("swap", { ...swap, least })),
  /**
   * Proves what a swap takes while its window is read, so that the press only has to send it.
   * With no amount yet: what a sale out of private dollars takes first, which is the same whatever
   * is sold. An app from before this knows no such call.
   */
  swapAhead: (swap: Swap) => invoke<void>("swap_ahead", swap),
  tokenQuote: (payment: TokenPayment) => invoke<TokenQuote>("token_quote", payment),
  /** Pays a token to a public address. Resolves to the payment's id. */
  /** Proves the payment while its form is read, where it takes a proof. An app from before has no such call. */
  tokenProveAhead: (payment: TokenPayment) => invoke<void>("token_prove_ahead", payment),
  /**
   * Has the coins of a token's private payment proven before the payment is typed: the proof of
   * the coins that pay its fee is the same whomever it is to, so the payment itself then waits for
   * one proof where it would wait for two. `to`: the address, once one is typed; `unaddressed`:
   * none is typed yet; neither: a move to the wallet's own other balance. An app from before this
   * knows no such call.
   */
  tokenCoinsAhead: (payment: { token: string; from?: Balance; to?: string; unaddressed?: boolean }) => invoke<void>("token_coins_ahead", payment),
  /**
   * Has the key private payments are proven with built, where it is not yet, so that the first
   * private payment does not wait for it: asked when a form that can pay privately opens. An app
   * from before this knows no such call.
   */
  warmUp: () => invoke<void>("warm_up"),
  tokenSend: (payment: TokenPayment) => inTurn(() => invoke<string>("token_send", payment)),
  /** Turns the smallest pieces of the private balance into one, as many as one payment can use */
  combine: () => invoke<Combined>("combine"),
  setAutoCombine: (on: boolean) => invoke<void>("set_auto_combine", { on }),
  /** The key a separate miner is given to pay this wallet at addresses of its own, a new one every hour */
  miningKey: () => invoke<string>("mining_key"),
  /** Mines that many blocks, or with 0 until `stopMining`. Resolves to how many it found. */
  mine: (blocks: number) => invoke<number>("mine", { blocks }),
  stopMining: () => invoke<void>("stop_mining"),
  /** The desktop app only */
  miner: () => invoke<Miner>("miner"),
  /** "fastest", "processor" or the name of one of the computer's graphics cards */
  setMineWith: (how: string) => invoke<void>("set_mine_with", { with: how }),
  /** The desktop app only: what is known about a newer version, without asking the server */
  updateStatus: () => invoke<UpdateStatus>("update_status"),
  checkForUpdate: () => invoke<UpdateStatus>("check_for_update"),
  setCheckUpdates: (on: boolean) => invoke<void>("set_check_updates", { on }),
  /** The desktop app only: whether the computer opens the app at sign-in, null where the app does not offer that */
  opensWithComputer: () => invoke<boolean | null>("opens_with_computer"),
  setOpensWithComputer: (on: boolean) => invoke<void>("set_opens_with_computer", { on }),
  /** Goes to the public test network, or back to the main one. The wallet starts again on it, so this only comes back when that failed. */
  setTestNetwork: (on: boolean) => invoke<void>("set_test_network", { on }),
  /** Fetches the newer version, installs it and reopens the app. Only comes back when that failed.
   *  Newer screens alone are fetched and shown in place: the page is loaded anew. */
  installUpdate: () => invoke<void>("install_update"),
  /** A key or a button was pressed in the window: an app that updates by itself waits for a quiet moment */
  touched: () => invoke<void>("touched"),
  /** Tells the app that its screens came up. Screens it took as an update and that stay silent are dropped. */
  screensReady: () => invoke<void>("screens_ready"),
  /** Opens a transaction's page on the explorer in the computer's browser: the app's own window opens no link */
  explorer: (id: string) => invoke<void>("explorer", { id }),
  /** Opens the chart of the coin against the dollar in the computer's browser (the desktop app) */
  chart: () => invoke<void>("chart"),
};

export const TICKER = "DAH";

/** The page where anyone can look a transaction up */
/** The chart of the coin against the dollar, on Dahba's own site */
export const CHART_LINK = "https://dahba.cash/chart";
export const explorerLink = (id: string) => `https://explorer.dahba.cash/tx/${id}`;

/** Adds amounts of coins, each with at most 8 decimals */
export function sum(amounts: string[]): string {
  let total = 0n;
  for (const amount of amounts) {
    const [whole, fraction = ""] = amount.split(".");
    total += BigInt(whole || "0") * 100_000_000n + BigInt(fraction.padEnd(8, "0").slice(0, 8) || "0");
  }
  const fraction = (total % 100_000_000n).toString().padStart(8, "0").replace(/0+$/, "");
  return `${total / 100_000_000n}${fraction ? `.${fraction}` : ""}`;
}

/** Groups the whole part of an amount in thousands: 1234567.5 becomes 1,234,567.5 */
export function pretty(amount: string): string {
  const [whole, fraction] = amount.split(".");
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return fraction ? `${grouped}.${fraction}` : grouped;
}

/**
 * An amount in short, for where it is only read: 8.4B, 14M, and under a million the whole coins
 * with two decimals. Cut off and never rounded up, so it does not say more than there is.
 * `steady` is for a figure that changes while it is looked at (a balance while mining): it always
 * has its two decimals, 8.40B, so that it keeps its width and nothing beside it moves.
 */
export function brief(amount: string, steady = false): string {
  const [whole, fraction = ""] = amount.split(".");
  const coins = BigInt(whole || "0");
  for (const [unit, letter] of [[1_000_000_000n, "B"], [1_000_000n, "M"]] as const) {
    if (coins >= unit) {
      const hundredths = (coins * 100n) / unit;
      const both = (hundredths % 100n).toString().padStart(2, "0");
      const decimals = steady ? both : both.replace(/0+$/, "");
      return `${hundredths / 100n}${decimals ? `.${decimals}` : ""}${letter}`;
    }
  }
  const two = steady ? fraction.padEnd(2, "0").slice(0, 2) : fraction.slice(0, 2).replace(/0+$/, "");
  // Less than a hundredth of a coin is said in full
  if (coins === 0n && !/[1-9]/.test(two) && /[1-9]/.test(fraction)) return inFull(amount, steady);
  return pretty(two ? `${whole || "0"}.${two}` : whole || "0");
}

/** An amount in full. `steady`: one with decimals shows all eight of them, for the same reason as in `brief`. */
export function inFull(amount: string, steady: boolean): string {
  const [whole, fraction] = amount.split(".");
  return pretty(steady && fraction ? `${whole}.${fraction.padEnd(8, "0")}` : amount);
}

/** Keeps what was typed a valid amount: digits, one dot, at most 8 decimals. */
export function cleanAmount(text: string): string {
  const cleaned = text.replace(/[^\d.]/g, "");
  const [whole, ...rest] = cleaned.split(".");
  return rest.length ? `${whole}.${rest.join("").slice(0, 8)}` : whole;
}

export function shorten(text: string, head = 14, tail = 8): string {
  return text.length <= head + tail + 1 ? text : `${text.slice(0, head)}…${text.slice(-tail)}`;
}

export function age(time: number, now: number): string {
  const seconds = Math.max(0, Math.round((now - time) / 1000));
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}
