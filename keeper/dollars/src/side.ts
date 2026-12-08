// One chain the dollars are held on, as the flow of money needs it. Solana and Base each are one.

import type { Account, Chain } from "./db.ts";

/** A transaction that is signed and written down, and may or may not be on its chain */
export interface Sent {
  /** Its name on its chain: a signature, or a hash */
  id: string;
  /** All of it, as the chain takes it */
  raw: string;
  /** Until when it can get onto its chain (a block height), or its place in the treasury's order (a nonce) */
  expires: bigint;
}

/** final: on its chain for good. pending: not yet, and it still can be. gone: it is not, and never will be. */
export type Standing = "final" | "pending" | "gone";

export interface Side {
  readonly chain: Chain;
  /**
   * Whether the treasury's transactions go one after another in a fixed order (a nonce): then
   * one is on its way at a time, and one that is gone is nothing the program can explain.
   */
  readonly inOrder: boolean;
  /** The dollars at each of these accounts' deposit addresses that are there for good, by slot */
  balances(accounts: Account[]): Promise<Map<bigint, bigint>>;
  /** A transaction that moves `amount` from the account's deposit address to the treasury: signed, not sent */
  sweep(account: Account, amount: bigint): Promise<Sent>;
  /** A transaction that pays `amount` from the treasury to `to`: signed, not sent */
  payout(to: string, amount: bigint): Promise<Sent>;
  /** What a payout to `to` costs whoever is paid, in millionths of a dollar */
  payoutFee(to: string): Promise<bigint>;
  /** Hands a transaction to the chain. A chain that has it already says so by refusing: that is no failure. */
  send(raw: string): Promise<void>;
  standing(sent: Sent): Promise<Standing>;
  /** Whether `text` is an address dollars can be paid to here */
  isAddress(text: string): boolean;
  /** What the treasury holds: dollars in millionths, and what it pays network fees with, in the chain's smallest unit */
  treasury(): Promise<{ address: string; dollars: bigint; gas: bigint }>;
}
