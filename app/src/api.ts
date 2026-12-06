import { invoke } from "@tauri-apps/api/core";

/** `has_password`: whether opening the wallet takes a password. One without a password opens by itself. */
export type Status = { has_wallet: boolean; unlocked: boolean; has_password: boolean };

/** How many words a new seed phrase can have */
export const WORD_COUNTS = [12, 24] as const;
export type WordCount = (typeof WORD_COUNTS)[number];

/** The kinds of line the wallet's history has, by the names the list is asked for by */
export const KINDS = ["sent", "sent_privately", "received", "received_privately", "moved_to_private", "moved_to_public", "mined", "combined"] as const;
export type Kind = (typeof KINDS)[number];

/** `kind` is what happened in the words shown, `type` the name of that kind (one of `KINDS`, or one of a later version) */
export type ActivityRow = {
  id: string;
  kind: string;
  type: string;
  direction: "in" | "out" | "move";
  amount: string;
  private: boolean;
  time: number;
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
};

/** What mines in this app and what the network is doing: asked when the mining figures are opened */
export type Miner = {
  /** The processor's name; empty when the system does not say */
  processor: string;
  /** How many of the processor's threads mine, and how many it has */
  threads: number;
  of_threads: number;
  algorithm: string;
  network_hashrate: number | null;
  difficulty: number | null;
};

/** Told once a second while mining: hashes a second of this app and of all miners together, and the next block's difficulty */
export type MiningStats = { hashrate: number; network_hashrate: number | null; difficulty: number | null };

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
export type Quote = { transactions: number; fee: string; total: string; to_private: boolean };
/** What combining pieces of the private balance came to: the new single piece and the fee paid */
export type Combined = { id: string; amount: string; fee: string };
export type Balance = "public" | "private";
/** `available` is the newer version of the app that can be installed, if there is one */
/** `small`: newer screens for this version are on offer, taken in seconds and without a restart. */
export type UpdateStatus = { available: string | null; small: boolean; automatic: boolean };
export type UpdateProgress = { done: number; total: number | null };

/** `to` left out means the wallet's own other balance. */
export type Payment = { from: Balance; to?: string; amount: string };

export const api = {
  status: () => invoke<Status>("status"),
  newSeedPhrase: (words: WordCount) => invoke<string>("new_seed_phrase", { words }),
  /** An empty password makes a wallet which opens without one */
  createWallet: (phrase: string, password: string) => invoke<void>("create_wallet", { phrase, password }),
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
  send: (payment: Payment, fee: string) => invoke<string>("send", { ...payment, fee }),
  /** Turns the smallest pieces of the private balance into one, as many as one payment can use */
  combine: () => invoke<Combined>("combine"),
  setAutoCombine: (on: boolean) => invoke<void>("set_auto_combine", { on }),
  /** The key a separate miner is given to pay this wallet at a new address with every block */
  miningKey: () => invoke<string>("mining_key"),
  /** Mines that many blocks, or with 0 until `stopMining`. Resolves to how many it found. */
  mine: (blocks: number) => invoke<number>("mine", { blocks }),
  stopMining: () => invoke<void>("stop_mining"),
  /** The desktop app only */
  miner: () => invoke<Miner>("miner"),
  /** The desktop app only: what is known about a newer version, without asking the server */
  updateStatus: () => invoke<UpdateStatus>("update_status"),
  checkForUpdate: () => invoke<UpdateStatus>("check_for_update"),
  setCheckUpdates: (on: boolean) => invoke<void>("set_check_updates", { on }),
  /** Goes to the public test network, or back to the main one. The wallet starts again on it, so this only comes back when that failed. */
  setTestNetwork: (on: boolean) => invoke<void>("set_test_network", { on }),
  /** Fetches the newer version, installs it and reopens the app. Only comes back when that failed.
   *  Newer screens alone are fetched and shown in place: the page is loaded anew. */
  installUpdate: () => invoke<void>("install_update"),
  /** Tells the app that its screens came up. Screens it took as an update and that stay silent are dropped. */
  screensReady: () => invoke<void>("screens_ready"),
  /** Opens a transaction's page on the explorer in the computer's browser: the app's own window opens no link */
  explorer: (id: string) => invoke<void>("explorer", { id }),
};

export const TICKER = "DAH";

/** The page where anyone can look a transaction up */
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
