/**
 * Dollars in the wallet: USDC paid in on Solana or Base, held as a token on Dahba, and paid out
 * again. The token and its market are on the chain, and the wallet reads them there like any
 * token. What is not on the chain is asked of the desk: where to pay dollars in, what paying them
 * out costs, and how far a payment in or out is.
 *
 * The desk is one server per network. A network without one has no dollars, and the screens are
 * as they were before.
 */

import { DESKS } from "./desks";
import { toldOf } from "./diagnostics";

/**
 * A build for a network that runs on one computer alone names its desk itself: the tests build the
 * page so (`VITE_DAHBA_DESK`). A release names none.
 */
const BUILT: string = import.meta.env.VITE_DAHBA_DESK ?? "";

/** The desk of a network, or null where it has none */
export function deskOf(network: string): string | null {
  // A development build takes another desk from the address bar, for trying the screens on one
  // that runs on this computer. A released app never does.
  if (import.meta.env.DEV) {
    const asked = new URLSearchParams(location.search).get("dex");
    if (asked) return asked.replace(/\/$/, "");
  }
  return BUILT || (DESKS[network] ?? null);
}

export type Chain = "solana" | "base";

/** Where dollars are sent or come in: Dahba itself, or a chain they are paid out and in on */
export type Network = "dahba" | Chain;

/** `paused`: nothing is paid in or out on that chain right now */
export type ChainInfo = { chain: Chain; name: string; paused: boolean };

export type Info = {
  /** The token that stands for a dollar, and the address it is sent to, with a note, to pay dollars out */
  token: string | null;
  send_to: string | null;
  ticker: string | null;
  decimals: number | null;
  /** Dollars for one coin, as the market on the chain has it; not told by every desk */
  price?: number;
  /** The least that is taken in, in the token's smallest unit */
  least_deposit: string;
  /** Whether dollars are taken in for a private address of Dahba too; a desk of before says nothing */
  private_in?: boolean;
  /** How many blocks a payment out waits on Dahba before it is sent */
  wait_blocks: number;
  chains: ChainInfo[];
};

/**
 * Amounts are in the smallest unit: a millionth of a dollar. `step`, from a desk that says it: 1 seen
 * on its chain and being taken in, 2 taken in and being paid out on Dahba, 3 there. `fee`, from a
 * desk that says it: what of `amount` is kept for the coins the payment in takes from the desk (the
 * wallet gets the rest, see `lands`); `coins`, in sompi: what goes with it for the wallet's first
 * network fees.
 */
export type Deposit = { chain: Chain; amount: string; fee?: string; coins?: string; status: "arriving" | "done"; step?: number; id: string; at: number };

/** What of a payment in reaches the wallet, in the smallest unit: what was paid, less what was kept */
export const lands = (deposit: Deposit): bigint => BigInt(deposit.amount) - BigInt(deposit.fee ?? "0");

/** The addresses dollars are paid in at, one per chain, and the last payments in */
export type Account = { address: string; solana: string; base: string; deposits: Deposit[] };

/** What paying out to an address costs: `note` is what the payment on Dahba carries */
export type PayoutFee = { chain: Chain; to: string; fee: string; note: string; paused: boolean };

/**
 * How far a payment out is. "confirming": on Dahba, `blocks` of `of` deep. "sending": on its way
 * on the other chain. "paid": there, as `out_tx`. "held": not paid, and `why`.
 */
export type Withdrawal =
  | { id: string; status: "confirming"; amount: string; blocks: number; of: number }
  | { id: string; status: "sending" | "paid" | "held"; amount: string; fee: string; chain: Chain; to: string; why: string | null; out_tx: string | null }
  | { id: string; status: "unknown" };

/** A desk that refuses says why in its own words, and that is what is thrown: text, as the wallet's own refusals are */
async function ask<T>(desk: string, path: string, body?: unknown): Promise<T> {
  let answer: Response;
  try {
    answer = await fetch(`${desk}${path}`, body === undefined ? {} : { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  } catch (error) {
    toldOf(`desk ${path.split("?")[0]}`, error);
    throw "Could not reach the network. Try again in a moment.";
  }
  const said: unknown = await answer.json().catch(() => null);
  if (!answer.ok) {
    const why = said && typeof said === "object" && "error" in said && typeof said.error === "string" ? said.error : "Try again in a moment.";
    toldOf(`desk ${path.split("?")[0]}`, `${answer.status}: ${why}`);
    throw why;
  }
  return said as T;
}

export const desk = {
  info: (at: string) => ask<Info>(at, "/info"),
  /** The addresses to pay dollars in at, for a Dahba address. Asked again, it answers the same. */
  account: (at: string, address: string) => ask<Account>(at, "/deposit-address", { address }),
  /** What paying out to `to` on `chain` costs. The chain is said, never read off the address: chains write theirs alike. */
  payoutFee: (at: string, chain: Chain, to: string) => ask<PayoutFee>(at, `/payout-fee?chain=${chain}&to=${encodeURIComponent(to)}`),
};

/**
 * An open line to the desk, which says when something changes: the payments in of `address`, and
 * how far the payment out `withdrawal` is. Nothing is asked on a timer. Returns what closes it.
 */
export function live(at: string, watch: { address?: string; withdrawal?: string }, heard: { account?: (account: Account) => void; withdrawal?: (withdrawal: Withdrawal) => void }): () => void {
  const query = new URLSearchParams();
  if (watch.address) query.set("address", watch.address);
  if (watch.withdrawal) query.set("withdrawal", watch.withdrawal);
  let line: EventSource;
  try {
    line = new EventSource(`${at}/live?${query}`);
  } catch {
    return () => undefined;
  }
  const on = <T>(event: string, tell?: (data: T) => void) =>
    line.addEventListener(event, (message) => {
      try {
        tell?.(JSON.parse((message as MessageEvent<string>).data) as T);
      } catch {
        // A line that cannot be read says nothing
      }
    });
  on("account", heard.account);
  on("withdrawal", heard.withdrawal);
  return () => line.close();
}

/** How a chain writes its addresses. Several chains write theirs the same way, so this never says which chain an address is of. */
const WRITTEN: Record<Chain, RegExp> = { solana: /^[1-9A-HJ-NP-Za-km-z]{32,44}$/, base: /^0x[0-9a-fA-F]{40}$/ };

/** Whether `address` is written the way the addresses of `chain` are */
export function isAddressOn(chain: Chain, address: string): boolean {
  return WRITTEN[chain].test(address.trim());
}

/** An amount in the smallest unit as whole dollars with their cents and no more: 1234500000 is 1,234.50 */
export function units(amount: string, decimals = 6): string {
  const padded = amount.replace(/\D/g, "").padStart(decimals + 1, "0");
  const whole = padded.slice(0, -decimals).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  const fraction = padded.slice(-decimals).replace(/0+$/, "").padEnd(2, "0");
  return `${whole}.${fraction}`;
}

/** Whole dollars as text with their cents, and more decimals only where there are more: 39.9 is 39.90 */
export function cents(amount: string): string {
  const [whole, fraction = ""] = amount.split(".");
  return `${(whole || "0").replace(/\B(?=(\d{3})+(?!\d))/g, ",")}.${fraction.padEnd(2, "0")}`;
}

/** Dollars as they are read: $1,234.56, and under a cent with the digits that say something, $0.000125 */
export function usd(value: number): string {
  if (!Number.isFinite(value)) return "";
  const size = Math.abs(value);
  const sign = value < 0 ? "-" : "";
  if (size > 0 && size < 0.01) return `${sign}$${tiny(size)}`;
  return `${sign}$${size.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

/** A number under a cent with three digits that say something, never in powers of ten */
function tiny(value: number): string {
  const digits = Math.min(20, Math.max(2, 2 - Math.floor(Math.log10(value))));
  return value.toFixed(digits).replace(/0+$/, "");
}

/** Keeps what was typed an amount of dollars: digits, one dot, at most `decimals` decimals */
export function cleanUnits(text: string, decimals = 6): string {
  const cleaned = text.replace(/[^\d.]/g, "");
  const [whole, ...rest] = cleaned.split(".");
  return rest.length ? `${whole}.${rest.join("").slice(0, decimals)}` : whole;
}

/** Whole tokens, as text, in the smallest unit; null for what is no amount */
export function toUnits(amount: string, decimals = 6): bigint | null {
  if (!/^\d*\.?\d*$/.test(amount) || !/\d/.test(amount)) return null;
  const [whole, fraction = ""] = amount.split(".");
  if (fraction.length > decimals) return null;
  return BigInt(whole || "0") * 10n ** BigInt(decimals) + BigInt(fraction.padEnd(decimals, "0") || "0");
}

/** The smallest unit as whole tokens, as text, with no more decimals than it has */
export function fromUnits(amount: bigint, decimals = 6): string {
  const scale = 10n ** BigInt(decimals);
  const fraction = (amount % scale).toString().padStart(decimals, "0").replace(/0+$/, "");
  return `${amount / scale}${fraction ? `.${fraction}` : ""}`;
}
