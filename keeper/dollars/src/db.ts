// What the program wrote down: who has which deposit address, every deposit and what became of
// it, every request to pay dollars out and what became of it, and every move of the market for
// its chart. One file, plain tables. Amounts are whole numbers of the smallest unit: millionths
// of a dollar, and sompi for coins.

import { DatabaseSync } from "node:sqlite";

export type Chain = "solana" | "base";

export interface Account {
  slot: bigint;
  dahba_address: string;
  solana_owner: string;
  solana_account: string;
  evm_address: string;
  gifted_at: bigint | null;
  created_at: bigint;
}

/**
 * A deposit is dollars that reached one of the deposit addresses, moved on to the treasury, and
 * only then answered with tokens on Dahba: what is credited is what the treasury got, and the
 * transaction that moved it there names the deposit once and for all.
 * sweeping: that transaction is written down. swept: it is final on its chain. handed: the tokens are on Dahba.
 */
export type DepositStatus = "sweeping" | "swept" | "handed";

export interface Deposit {
  id: bigint;
  chain: Chain;
  slot: bigint;
  amount: bigint;
  status: DepositStatus;
  /** The transaction that moves it to the treasury */
  sweep_tx: string;
  /** That transaction whole, while it is not final */
  raw: string | null;
  /** Until when it can get onto its chain (Solana: a block height), or its place in the treasury's order (Base: a nonce) */
  expires: bigint;
  /** Coins that go with the tokens, in sompi: a new holder's first network fees */
  coins: bigint;
  /**
   * Dollars kept for the coins the deposit takes from the keeper, in millionths (flow.ts
   * `termsOf`): what is handed out is the amount less these, and the treasury keeps them. Settled
   * when the sweep is written down. A deposit of before there was such a fee keeps none.
   */
  fee: bigint;
  token_tx: string | null;
  coins_tx: string | null;
  seen_at: bigint;
  swept_at: bigint | null;
  handed_at: bigint | null;
}

/** What the keeper on Dahba knows a deposit by */
export const referenceOf = (deposit: Pick<Deposit, "chain" | "sweep_tx">): string => `${deposit.chain}:${deposit.sweep_tx}`;

/** listed: asked for on Dahba. sending: a transaction for it is written down. paid: on its chain. held: a person has to look. */
export type WithdrawalStatus = "listed" | "sending" | "paid" | "held";

export interface Withdrawal {
  dahba_tx: string;
  amount: bigint;
  note: string;
  chain: Chain | null;
  to_address: string | null;
  fee: bigint;
  status: WithdrawalStatus;
  why: string | null;
  out_tx: string | null;
  raw: string | null;
  expires: bigint | null;
  daa_score: bigint;
  seen_at: bigint;
  paid_at: bigint | null;
}

export interface Move {
  id: string;
  daa_score: bigint;
  time: bigint;
  kind: "buy" | "sell" | "fees" | "keeper";
  /** Of the token for one coin, after the move */
  price: number;
  /** And before it: what the first candle opens at */
  before: number;
  /** Sompi that changed hands, and millionths of a dollar, the fee with them */
  coins: bigint;
  tokens: bigint;
}

const SCHEMA = `
create table if not exists accounts (
  slot integer primary key autoincrement,
  dahba_address text not null unique,
  solana_owner text not null unique,
  solana_account text not null unique,
  evm_address text not null unique,
  gifted_at integer,
  created_at integer not null
) strict;

create table if not exists deposits (
  id integer primary key autoincrement,
  chain text not null,
  slot integer not null references accounts(slot),
  amount integer not null,
  status text not null,
  sweep_tx text not null unique,
  raw text,
  expires integer not null,
  coins integer not null default 0,
  fee integer not null default 0,
  token_tx text,
  coins_tx text,
  seen_at integer not null,
  swept_at integer,
  handed_at integer
) strict;
create index if not exists deposits_by_status on deposits(status, chain);
create index if not exists deposits_by_slot on deposits(slot, seen_at);
create unique index if not exists one_sweep_an_address on deposits(chain, slot) where status = 'sweeping';

create table if not exists withdrawals (
  dahba_tx text primary key,
  amount integer not null,
  note text not null,
  chain text,
  to_address text,
  fee integer not null default 0,
  status text not null,
  why text,
  out_tx text,
  raw text,
  expires integer,
  daa_score integer not null,
  seen_at integer not null,
  paid_at integer
) strict;
create index if not exists withdrawals_by_status on withdrawals(status);

create table if not exists cursors (
  name text primary key,
  value text not null
) strict;

create table if not exists moves (
  id text primary key,
  daa_score integer not null,
  time integer not null,
  kind text not null,
  price real not null,
  before real not null,
  coins integer not null,
  tokens integer not null
) strict;
create index if not exists moves_by_time on moves(time);
`;

/** Columns that came after the first books were written: the table, the column, and what it is */
const LATER: [string, string, string][] = [
  // What a deposit pays for the keeper's coins. A deposit of before it paid none.
  ["deposits", "fee", "integer not null default 0"],
];

export class Book {
  readonly db: DatabaseSync;

  constructor(path: string) {
    this.db = new DatabaseSync(path);
    this.db.exec("pragma journal_mode = wal; pragma synchronous = full; pragma foreign_keys = on;");
    this.db.exec(SCHEMA);
    // A book written before a column was there gets it, with what every row of before stands for
    for (const [table, column, kind] of LATER) {
      if (!this.all<{ name: string }>(`pragma table_info(${table})`).some((row) => row.name === column)) {
        this.db.exec(`alter table ${table} add column ${column} ${kind}`);
      }
    }
  }

  private all<T>(sql: string, ...values: (string | bigint | number | null)[]): T[] {
    const statement = this.db.prepare(sql);
    statement.setReadBigInts(true);
    return statement.all(...values) as T[];
  }

  private run(sql: string, ...values: (string | bigint | number | null)[]): number {
    return Number(this.db.prepare(sql).run(...values).changes);
  }

  /** Does all of `work` or none of it */
  together<T>(work: () => T): T {
    this.db.exec("begin immediate");
    try {
      const done = work();
      this.db.exec("commit");
      return done;
    } catch (why) {
      this.db.exec("rollback");
      throw why;
    }
  }

  // Accounts

  account(dahbaAddress: string): Account | undefined {
    return this.all<Account>("select * from accounts where dahba_address = ?", dahbaAddress)[0];
  }

  accountAt(slot: bigint): Account | undefined {
    return this.all<Account>("select * from accounts where slot = ?", slot)[0];
  }

  accounts(): Account[] {
    return this.all<Account>("select * from accounts order by slot");
  }

  /** The slot the next account gets: its keys are worked out from it before it is written down */
  nextSlot(): bigint {
    const [row] = this.all<{ next: bigint }>("select coalesce(max(slot), 0) + 1 as next from accounts");
    const [kept] = this.all<{ seq: bigint }>("select seq from sqlite_sequence where name = 'accounts'");
    return kept && kept.seq + 1n > row.next ? kept.seq + 1n : row.next;
  }

  addAccount(account: Omit<Account, "gifted_at">): void {
    this.run(
      "insert into accounts (slot, dahba_address, solana_owner, solana_account, evm_address, created_at) values (?, ?, ?, ?, ?, ?)",
      account.slot, account.dahba_address, account.solana_owner, account.solana_account, account.evm_address, account.created_at,
    );
  }

  // Deposits

  /**
   * Writes the transaction that moves a deposit to the treasury down, before it is sent, with what
   * the deposit pays and gets: the coins that go with it, and the dollars kept for the keeper's coins
   */
  addSweep(sweep: Pick<Deposit, "chain" | "slot" | "amount" | "coins" | "fee" | "sweep_tx" | "raw" | "expires" | "seen_at">): void {
    this.run(
      "insert into deposits (chain, slot, amount, coins, fee, status, sweep_tx, raw, expires, seen_at) values (?, ?, ?, ?, ?, 'sweeping', ?, ?, ?, ?)",
      sweep.chain, sweep.slot, sweep.amount, sweep.coins, sweep.fee, sweep.sweep_tx, sweep.raw, sweep.expires, sweep.seen_at,
    );
  }

  /** Whether a deposit of the address was given coins, or is to be: they go with one deposit of an address */
  giftGiven(slot: bigint): boolean {
    return this.all<{ n: bigint }>("select count(*) as n from deposits where slot = ? and coins > 0", slot)[0].n > 0n;
  }

  /** The same move in another transaction that takes the place of the first (same place in the treasury's order) */
  sweepIsReplaced(id: bigint, sweepTx: string, raw: string): void {
    this.run("update deposits set sweep_tx = ?, raw = ? where id = ? and status = 'sweeping'", sweepTx, raw, id);
  }

  /** A sweep that can no longer get onto its chain: the dollars are where they were, and are found again */
  sweepIsGone(id: bigint): void {
    this.run("delete from deposits where id = ? and status = 'sweeping'", id);
  }

  /** A sweep that is final: the treasury has the dollars, and they are handed out as the sweep says */
  sweepIsFinal(id: bigint, at: bigint): void {
    this.run("update deposits set status = 'swept', raw = null, swept_at = ? where id = ? and status = 'sweeping'", at, id);
  }

  depositIsHanded(id: bigint, tokenTx: string, coinsTx: string | null, at: bigint): void {
    this.together(() => {
      this.run(
        "update deposits set status = 'handed', token_tx = ?, coins_tx = ?, handed_at = ? where id = ? and status = 'swept'",
        tokenTx, coinsTx, at, id,
      );
      if (coinsTx) {
        this.run("update accounts set gifted_at = ? where slot = (select slot from deposits where id = ?) and gifted_at is null", at, id);
      }
    });
  }

  deposits(status: DepositStatus, chain?: Chain): Deposit[] {
    return chain
      ? this.all<Deposit>("select * from deposits where status = ? and chain = ? order by id", status, chain)
      : this.all<Deposit>("select * from deposits where status = ? order by id", status);
  }

  /** The sweep on its way from a deposit address, if there is one: one at a time */
  sweeping(chain: Chain, slot: bigint): Deposit | undefined {
    return this.all<Deposit>("select * from deposits where chain = ? and slot = ? and status = 'sweeping'", chain, slot)[0];
  }

  depositsOf(slot: bigint, most = 50): Deposit[] {
    return this.all<Deposit>("select * from deposits where slot = ? order by id desc limit ?", slot, most);
  }

  // Withdrawals

  /** Writes a request down the first time it is listed. Whether it was new. */
  sawWithdrawal(withdrawal: Pick<Withdrawal, "dahba_tx" | "amount" | "note" | "chain" | "to_address" | "fee" | "status" | "why" | "daa_score" | "seen_at">): boolean {
    return this.run(
      "insert or ignore into withdrawals (dahba_tx, amount, note, chain, to_address, fee, status, why, daa_score, seen_at) values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
      withdrawal.dahba_tx, withdrawal.amount, withdrawal.note, withdrawal.chain, withdrawal.to_address, withdrawal.fee,
      withdrawal.status, withdrawal.why, withdrawal.daa_score, withdrawal.seen_at,
    ) > 0;
  }

  withdrawal(dahbaTx: string): Withdrawal | undefined {
    return this.all<Withdrawal>("select * from withdrawals where dahba_tx = ?", dahbaTx)[0];
  }

  withdrawals(status: WithdrawalStatus, chain?: Chain): Withdrawal[] {
    return chain
      ? this.all<Withdrawal>("select * from withdrawals where status = ? and chain = ? order by seen_at, dahba_tx", status, chain)
      : this.all<Withdrawal>("select * from withdrawals where status = ? order by seen_at, dahba_tx", status);
  }

  /** The transaction that pays a request, written down whole before it is sent */
  withdrawalIsSending(dahbaTx: string, outTx: string, raw: string, expires: bigint, fee: bigint): void {
    this.run(
      "update withdrawals set status = 'sending', out_tx = ?, raw = ?, expires = ?, fee = ? where dahba_tx = ? and status in ('listed', 'sending')",
      outTx, raw, expires, fee, dahbaTx,
    );
  }

  /** The newest requests, newest first: for a person to look through */
  lastWithdrawals(most: number): Withdrawal[] {
    return this.all<Withdrawal>("select * from withdrawals order by seen_at desc, dahba_tx limit ?", most);
  }

  /** A transaction that was written down and can no longer get onto its chain: the request is as it was listed */
  withdrawalIsListedAgain(dahbaTx: string): void {
    this.run("update withdrawals set status = 'listed', out_tx = null, raw = null, expires = null where dahba_tx = ? and status = 'sending'", dahbaTx);
  }

  withdrawalIsPaid(dahbaTx: string, at: bigint): void {
    this.run("update withdrawals set status = 'paid', paid_at = ?, raw = null where dahba_tx = ? and status = 'sending'", at, dahbaTx);
  }

  withdrawalIsHeld(dahbaTx: string, why: string): void {
    this.run("update withdrawals set status = 'held', why = ? where dahba_tx = ?", why, dahbaTx);
  }

  // Cursors: how far each chain was read

  cursor(name: string): string | undefined {
    return this.all<{ value: string }>("select value from cursors where name = ?", name)[0]?.value;
  }

  setCursor(name: string, value: string): void {
    this.run("insert into cursors (name, value) values (?, ?) on conflict(name) do update set value = excluded.value", name, value);
  }

  // The market's moves

  /** Whether it was new */
  sawMove(move: Move): boolean {
    return this.run(
      "insert or ignore into moves (id, daa_score, time, kind, price, before, coins, tokens) values (?, ?, ?, ?, ?, ?, ?, ?)",
      move.id, move.daa_score, move.time, move.kind, move.price, move.before, move.coins, move.tokens,
    ) > 0;
  }

  /** The trades from `from` to before `to` (milliseconds), oldest first */
  trades(from: bigint, to: bigint, most = 100_000): Move[] {
    return this.all<Move>(
      "select * from moves where kind in ('buy', 'sell') and time >= ? and time < ? order by time, daa_score, id limit ?",
      from, to, most,
    );
  }

  /** The newest trades, newest first */
  lastTrades(most: number): Move[] {
    return this.all<Move>("select * from moves where kind in ('buy', 'sell') order by time desc, daa_score desc, id limit ?", most);
  }

  /** The last trade before `time`, for the price a quiet stretch opens at */
  tradeBefore(time: bigint): Move | undefined {
    return this.all<Move>("select * from moves where kind in ('buy', 'sell') and time < ? order by time desc, daa_score desc limit 1", time)[0];
  }

  // What is held for what is out

  /** Dollars that were taken into the treasury and not paid out, in millionths, fees kept on the way out included */
  owed(): bigint {
    const [taken] = this.all<{ sum: bigint | null }>("select sum(amount) as sum from deposits where status in ('swept', 'handed')");
    const [paid] = this.all<{ sum: bigint | null }>("select sum(amount) as sum from withdrawals where status = 'paid'");
    return (taken.sum ?? 0n) - (paid.sum ?? 0n);
  }
}
