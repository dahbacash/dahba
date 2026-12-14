// The book on disk: one written by the program of before opens in this one, as it was.

import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { Book } from "../src/db.ts";

test("a book written before deposits paid for the keeper's coins gets the column, and every deposit of before kept nothing", () => {
  const folder = mkdtempSync(join(tmpdir(), "dollars-book-"));
  try {
    const path = join(folder, "dollars.sqlite");
    const old = new Book(path);
    old.addAccount({ slot: 1n, dahba_address: "dahba:alice", solana_owner: "So1", solana_account: "SoAta1", evm_address: "0x1", created_at: 1n });
    old.addSweep({ chain: "solana", slot: 1n, amount: 25_000_000n, coins: 200_000_000n, fee: 0n, sweep_tx: "sweep-1", raw: "raw", expires: 1n, seen_at: 2n });
    old.sweepIsFinal(1n, 3n);
    // As the book of before is: no such column
    old.db.exec("alter table deposits drop column fee");
    old.db.close();

    const book = new Book(path);
    const [deposit] = book.deposits("swept");
    assert.deepEqual([deposit.amount, deposit.coins, deposit.fee], [25_000_000n, 200_000_000n, 0n]);
    assert.ok(book.giftGiven(1n));
    book.addSweep({ chain: "base", slot: 1n, amount: 3_000_000n, coins: 0n, fee: 1_400n, sweep_tx: "sweep-2", raw: "raw", expires: 1n, seen_at: 4n });
    assert.equal(book.deposits("sweeping")[0].fee, 1_400n);
    book.db.close();
    // Opened again: nothing more to add
    new Book(path).db.close();
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});
