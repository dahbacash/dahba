// Dollars in the browser wallet, the whole way, in a real browser.
//
//   node web/dollars-e2e.mjs
//
// It starts the dollars program's own whole-way test and lets it stay up
// (keeper/dollars/test/e2e.local.ts with E2E_STAY): a Dahba network of one node with a miner, the
// keeper, a Solana validator, a copy of Base, the desk between them, and USDC launched with its
// market. Then, as one person in the built page: makes a wallet, opens Receive for USDC and pays
// test dollars to the two addresses it shows, sees them arrive on Home, swaps dollars for coins
// (the two payments in are two pieces, so the wallet joins them first) and coins for dollars,
// sends dollars out to a Solana address and sees them paid there, and sends dollars to another
// wallet on Dahba. Everything is done with the screens, nothing by asking the engine.
//
// Needs what e2e.local.ts needs (see its head). Everything it starts it stops, and its files live
// in $E2E_DIR (default: a new temp folder). A network that already stays up is used and left up.

import { spawn, execFileSync } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { mkdtempSync, mkdirSync, openSync } from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const require = createRequire(path.join(app, "package.json"));
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");

const dir = process.env.E2E_DIR ?? mkdtempSync(path.join(tmpdir(), "dahba-web-dollars-e2e-"));
const shots = process.env.E2E_SHOTS ?? path.join(dir, "shots");
// The ports of e2e.local.ts, and this page's own
const NODE = "ws://127.0.0.1:47930";
const DESK = "http://127.0.0.1:18092";
const HAND = "http://127.0.0.1:18094";
const PAGE = 1433;
const PASSWORD = "correct horse battery";
const PATIENCE = Number(process.env.E2E_PATIENCE ?? 1) || 1;

const failures = [];
const people = [];
const log = (...words) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const check = (what, ok) => (ok ? log("ok:", what) : (failures.push(what), log("FAILED:", what)));

async function until(what, look, timeout = 180_000) {
  const begun = Date.now();
  timeout *= PATIENCE;
  for (;;) {
    const value = await look();
    if (value) return value;
    if (Date.now() - begun > timeout) throw new Error(`Waited ${timeout / 1000}s for: ${what}`);
    await sleep(500);
  }
}

/** Asks the one who hands out test dollars */
async function hand(pathname, body) {
  const response = await fetch(HAND + pathname, body === undefined ? {} : { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  const answer = await response.json();
  if (!response.ok) throw new Error(`${pathname}: ${JSON.stringify(answer)}`);
  return answer;
}

/** A new Solana address nobody has paid to */
function solanaAddress() {
  const bytes = generateKeyPairSync("ed25519").publicKey.export({ type: "spki", format: "der" }).subarray(-32);
  const letters = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
  let [left, text] = [BigInt(`0x${bytes.toString("hex")}`), ""];
  for (; left > 0n; left /= 58n) text = letters[Number(left % 58n)] + text;
  for (const byte of bytes) {
    if (byte !== 0) break;
    text = `1${text}`;
  }
  return text;
}

const button = (page, name) => page.getByRole("button", { name, exact: true });

async function person(browser, name) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2 });
  const page = await context.newPage();
  const errors = [];
  page.on("console", (message) => message.type() === "error" && errors.push(message.text()));
  page.on("pageerror", (error) => errors.push(String(error)));
  await page.goto(`http://127.0.0.1:${PAGE}/web.html`);
  const who = { name, page, context, errors };
  people.push(who);
  await button(page, "Create a new wallet").click();
  await page.locator(".words span").first().waitFor();
  const [first, again] = await page.locator(".secret input").all();
  await first.fill(PASSWORD);
  await again.fill(PASSWORD);
  await page.locator(".check input").check();
  await button(page, "Create wallet").click();
  await button(page, "Send").waitFor({ timeout: 60_000 });
  // With a desk and the token on the chain, Home is a list of coins
  await until(`${name}'s list of coins`, async () => (await home(who)).usdc !== null, 120_000);
  log(name, "has a wallet, and Home lists its coins");
  return who;
}

/** Home as it reads: the figure at the top, the two coins in dollars, and how many coins Dahba's line counts */
function home({ page }) {
  return page.evaluate(() => {
    const row = (name) => [...document.querySelectorAll(".coin")].find((each) => each.querySelector(".coin-name")?.firstChild?.textContent?.trim() === name);
    const money = (element) => {
      const text = element?.textContent?.trim() ?? "";
      return /^\$[\d,.]+$/.test(text) ? Number(text.replace(/[$,]/g, "")) : null;
    };
    const dollars = row("USD Coin");
    return {
      total: money(document.querySelector(".total")),
      dahba: money(row("Dahba")?.querySelector(".amount")),
      usdc: money(dollars?.querySelector(".amount")),
      coming: dollars?.querySelector(".coming")?.textContent?.trim() ?? "",
      // Dahba is one line: all of the wallet's coins, public and private
      coins: Number(row("Dahba")?.querySelector("[data-exact]")?.dataset.exact ?? ""),
    };
  });
}

async function shot({ page, name }, label) {
  mkdirSync(shots, { recursive: true });
  const file = path.join(shots, `${name}-${label}.png`);
  await page.screenshot({ path: file, caret: "initial" });
  log("screenshot", file);
}

/**
 * What a window says is wrong, or nothing: read as it is now, without waiting for it. What a swap
 * loses to price impact is red too and is no refusal: the market here is a few dollars deep.
 */
const wrong = async (dialog) => (await dialog.locator(".note.error").allTextContents()).join(" ").trim().replace(/^You lose about \S+ to price impact\.$/, "");
/** The line above a window's button, or nothing where it has none right now */
const noted = async (dialog) => (await dialog.locator(".foot .note").allTextContents()).join(" ").trim();

/** The lines of a window by their names */
const lines = (dialog) => dialog.locator(".lines .row").evaluateAll((rows) => Object.fromEntries(rows.map((row) => [row.children[0]?.textContent?.trim(), row.children[1]?.textContent?.trim() ?? ""])));

/** Fills in the Swap window, presses Swap, and waits for it to be done. Returns what the window said. */
async function swap(who, pays, amount, label) {
  const { page } = who;
  await button(page, "Swap").click();
  const dialog = page.locator(".dialog");
  const paying = async () => (await dialog.locator(".swap-box .coin-tag").first().textContent()).trim();
  if ((await paying()) !== pays) await dialog.locator(".turn").click();
  if ((await paying()) !== pays) throw new Error(`the Swap window does not pay ${pays}`);
  await dialog.getByPlaceholder("0").fill(String(amount));
  const priced = await until("a price for the swap", async () => {
    const now = await lines(dialog);
    const error = await wrong(dialog);
    if (error) throw new Error(`the Swap window says: ${error}`);
    return now["Network fee"] ? now : null;
  }, 30_000);
  // The whole figure is the box's title; what it shows is cut to what says something
  const gets = ((await dialog.locator(".swap-amount output").getAttribute("title")) ?? "").trim();
  const note = await noted(dialog);
  await shot(who, `${label}-priced`);
  const begun = Date.now();
  await dialog.locator("form .btn.primary").click();
  let steps = "";
  const said = [];
  await until("the swap to be done", async () => {
    const error = await wrong(dialog);
    if (error) throw new Error(`the Swap window says: ${error}`);
    const now = await noted(dialog);
    if (now && now !== steps) {
      log("  ", (steps = now));
      said.push(now);
    }
    return (await dialog.locator("h1", { hasText: "Swapped" }).count()) > 0;
  }, 600_000);
  const seconds = (Date.now() - begun) / 1000;
  // Home, behind the window, the moment the swap is out: no block has it yet
  const atOnce = await home(who);
  const got = (await dialog.locator(".done .sum").textContent()).trim();
  await shot(who, `${label}-done`);
  await button(page, "Done").click();
  return { priced, gets, note, got, seconds, atOnce, said };
}

/**
 * Watches Home for a while after a swap went out, through the block that takes it and the wallet
 * reading that block: every figure it shows in that time that is not the one it showed at once.
 * Dollars to the cent. Coins to a twentieth: of a swap behind a join the fee of the trade itself is
 * not known ahead, only its share of the fee the window named, and the two differ by about 0.02.
 */
async function moves(who, atOnce, forMs) {
  const same = (seen) => seen.usdc === atOnce.usdc && Math.abs(seen.coins - atOnce.coins) < 0.05 && Math.abs(seen.total - atOnce.total) < 0.011;
  const others = [];
  for (const began = Date.now(); Date.now() - began < forMs; await new Promise((done) => setTimeout(done, 250))) {
    const seen = await home(who);
    if (!same(seen) && JSON.stringify(others.at(-1)?.seen) !== JSON.stringify(seen)) others.push({ after: Date.now() - began, seen });
  }
  return others;
}

/** Fills in the Send window for dollars and presses Send. Leaves the window open on what it says after. */
async function sendDollars(who, to, amount, label) {
  const { page } = who;
  await button(page, "Send").click();
  const dialog = page.locator(".dialog");
  await dialog.locator(".segments button", { hasText: "USDC" }).click();
  await dialog.getByPlaceholder("Dahba, Solana or Base address").fill(to);
  await dialog.getByPlaceholder("0").fill(String(amount));
  const priced = await until("a price for the payment", async () => {
    const now = await lines(dialog);
    const error = await wrong(dialog);
    if (error) throw new Error(`the Send window says: ${error}`);
    return now["Network fee"] ? now : null;
  }, 30_000);
  await shot(who, `${label}-priced`);
  await dialog.locator("form .btn.primary").click();
  await until("the payment to be sent", async () => {
    const error = await wrong(dialog);
    if (error) throw new Error(`the Send window says: ${error}`);
    return (await dialog.locator(".done").count()) > 0;
  }, 600_000);
  return { dialog, priced };
}

const started = [];
let browser, server;
try {
  log("files in", dir);
  log("building the page for the dev network, with the desk of this machine");
  const built = { VITE_DAHBA_NETWORK: "devnet", VITE_DAHBA_NODE: NODE, VITE_DAHBA_DESK: DESK };
  execFileSync("pnpm", ["web:build"], { cwd: app, stdio: "inherit", env: { ...process.env, ...built } });

  // One that already stays up (started by hand: `E2E_STAY=1 node test/e2e.local.ts`) is used as it is, and left running
  let up = await hand("/").catch(() => null);
  if (!up) {
    log("starting the network, the two other chains, the keeper and the desk (some minutes)");
    mkdirSync(path.join(dir, "chain"), { recursive: true });
    const out = openSync(path.join(dir, "chain.log"), "a");
    const chain = spawn(process.execPath, ["test/e2e.local.ts"], { cwd: path.resolve(app, "../keeper/dollars"), stdio: ["ignore", out, out], env: { ...process.env, E2E_STAY: "1", E2E_DIR: path.join(dir, "chain") }, detached: true });
    started.push(chain);
    up = await until("the network with its desk", async () => {
      if (chain.exitCode !== null) throw new Error(`the network's own test ended (${chain.exitCode}): see ${path.join(dir, "chain.log")}`);
      return hand("/").catch(() => null);
    }, 1_800_000);
  }
  log("it is up:", JSON.stringify(up));

  Object.assign(process.env, built);
  const { preview } = await import(require.resolve("vite"));
  server = await preview({ root: app, configFile: path.join(app, "vite.web.config.ts"), preview: { port: PAGE, strictPort: true, host: "127.0.0.1" } });
  browser = await playwright.chromium.launch();

  const alice = await person(browser, "alice");
  let now = await home(alice);
  check("a new wallet is worth nothing, and says so in dollars", now.total === 0 && now.usdc === 0 && now.dahba === 0);
  await shot(alice, "1-home-new");

  // Receive: the two addresses dollars are paid in at
  const { page } = alice;
  await button(page, "Receive").click();
  const dialog = page.locator(".dialog");
  await dialog.locator(".segments button", { hasText: "USDC" }).click();
  const shown = async (shape) => {
    const text = ((await dialog.locator(".address").textContent()) ?? "").trim();
    return shape.test(text) && text;
  };
  const error = () => wrong(dialog);
  const solana = await until("the Solana address", async () => {
    if (await error()) throw new Error(`Receive says: ${await error()}`);
    return (await dialog.locator(".segments button.on", { hasText: "Solana" }).count()) > 0 && shown(/^[1-9A-HJ-NP-Za-km-z]{32,44}$/);
  }, 30_000);
  await shot(alice, "2-receive-solana");
  await dialog.locator(".segments button", { hasText: "Base" }).click();
  const base = await until("the Base address", () => shown(/^0x[0-9a-fA-F]{40}$/), 30_000);
  log("alice pays dollars in at", solana, "and", base);
  await dialog.locator(".segments button", { hasText: "Solana" }).click();

  await hand("/pay", { chain: "solana", to: solana, amount: "30000000" });
  let begun = Date.now();
  // 30 dollars on Solana, with the window open: it says how far they are, and ends on what was received
  const received = () => dialog.locator("h1", { hasText: "Received" }).count();
  await until("the window to say 30 dollars are coming", async () => (await noted(dialog)).startsWith("30.00 USDC ") || (await received()) > 0, 240_000);
  log(`the window said so after ${((Date.now() - begun) / 1000).toFixed(0)}s`);
  await shot(alice, "3-receive-on-its-way");
  await until("the window to end on what was received", async () => (await received()) > 0, 300_000);
  const came = [(await dialog.locator(".done .sum").textContent()).replace(/\s+/g, " ").trim(), (await dialog.locator(".done .muted").textContent()).trim()];
  check("it ends on Received, 30.00 USDC from Solana", came[0] === "30.00 USDC" && came[1] === "from Solana");
  await shot(alice, "3-received");
  await button(page, "Done").click();
  await until("30 dollars on Home", async () => (await home(alice)).usdc === 30, 300_000);
  log(`30 dollars were in the wallet ${((Date.now() - begun) / 1000).toFixed(0)}s after they were paid on Solana`);
  // The first payment in brings coins for the network's fees
  await until("the coins that come with the first dollars", async () => (await home(alice)).coins >= 2, 60_000);
  now = await home(alice);
  check("Home counts the dollars and the coins in dollars", now.usdc === 30 && now.dahba !== null && now.dahba > 0 && Math.abs(now.total - (30 + now.dahba)) < 0.011);
  await shot(alice, "4-home-30");

  // 20 on Base, with the window closed: Home says they are on their way, then has them
  await hand("/pay", { chain: "base", to: base, amount: "20000000" });
  begun = Date.now();
  const coming = await until("Home to say dollars are on their way, or to have them", async () => {
    const seen = await home(alice);
    return seen.coming || seen.usdc === 50 ? seen : null;
  }, 300_000);
  check("Home says what is on its way", coming.coming === "+20.00 on its way");
  if (coming.coming) await shot(alice, "5-home-on-its-way");
  await until("50 dollars on Home", async () => (await home(alice)).usdc === 50, 300_000);
  log(`20 more were in the wallet ${((Date.now() - begun) / 1000).toFixed(0)}s after they were paid on Base`);

  // Dollars for coins: 45 of the 50, which are two pieces, so the wallet joins them first
  const before = await home(alice);
  const sold = await swap(alice, "USDC", 45, "6-swap-dollars");
  log(`swapped 45 USDC in ${sold.seconds.toFixed(0)}s:`, JSON.stringify(sold));
  check("the window counted the join: 2 transactions", sold.said.some((line) => line.endsWith("of 2 transactions")));
  // 45 dollars into a market that counts about 15: most of what they are worth at its price is lost, and the window says so
  check("a sale that large beside the market says what it loses", /^You lose about \$\d+\.\d\d to price impact\.$/.test(sold.note) && /^\d\d\.\d%$/.test(sold.priced["Price impact"]));
  log("the window said:", sold.note, sold.priced["Price impact"]);
  // A hundredth of what trades: of the 45 paid, 45 / 101 is the fee and the rest goes into the market
  check("the fee is a hundredth of what trades, in dollars", sold.priced["Pool fee"] === "0.445545 USDC");
  // The balances have the swap at the press, and the block that takes it changes nothing on screen
  check("Home has the swap the moment it is out", sold.atOnce.usdc === 5 && sold.atOnce.coins > before.coins + 1);
  log("Home at once:", JSON.stringify(sold.atOnce), "before:", JSON.stringify(before));
  let moved = await moves(alice, sold.atOnce, 75_000);
  check("Home does not move again while the block takes the swap", moved.length === 0);
  if (moved.length) log("it showed:", JSON.stringify(moved));
  await until("the dollars to be gone and the coins there", async () => {
    const seen = await home(alice);
    return seen.usdc === 5 && seen.coins > before.coins + 1;
  }, 120_000);
  now = await home(alice);
  log("alice now has", now.coins, "coins and", now.usdc, "dollars");
  await shot(alice, "7-home-after-swap");

  // Coins for dollars
  const coinsPaid = Math.floor(now.coins / 2);
  const bought = await swap(alice, "DAH", coinsPaid, "8-swap-coins");
  log(`swapped ${coinsPaid} DAH in ${bought.seconds.toFixed(0)}s:`, JSON.stringify(bought));
  // Half the wallet's coins into a market that small: a good part of them is lost, never more than all
  check("what a swap of coins loses is a part of what it pays", /^\d\d\.\d%$/.test(bought.priced["Price impact"]) && /^You lose about \$/.test(bought.note));
  log("the window said:", bought.note, bought.priced["Price impact"]);
  check("Home has that swap too the moment it is out", bought.atOnce.usdc > 5 && bought.atOnce.coins < now.coins - coinsPaid + 1);
  moved = await moves(alice, bought.atOnce, 75_000);
  check("Home does not move again while the block takes it", moved.length === 0);
  if (moved.length) log("it showed:", JSON.stringify(moved));
  const after = await until("the dollars the coins bought", async () => {
    const seen = await home(alice);
    return seen.usdc > 5 && seen.coins < now.coins - coinsPaid + 1 ? seen : null;
  }, 120_000);
  check("what the window said it brings is what came", Math.abs(after.usdc - 5 - Number(bought.got.replace(/[^\d.]/g, ""))) < 0.011);

  // Dollars out to Solana: a Send to a Solana address
  const receiver = solanaAddress();
  begun = Date.now();
  const out3 = await sendDollars(alice, receiver, 3, "9-send-solana");
  check("the window names the chain's fee and what arrives", out3.priced["Payout fee"] === "0.60 USDC" && out3.priced["They get"] === "2.40 USDC");
  await shot(alice, "10-send-solana-on-its-way");
  await until("the window to say it was paid", async () => {
    const said = await wrong(out3.dialog);
    if (said) throw new Error(`the payment out was held: ${said}`);
    return (await out3.dialog.locator("h1", { hasText: "Paid" }).count()) > 0;
  }, 600_000);
  log(`paid out on Solana ${((Date.now() - begun) / 1000).toFixed(0)}s after the press`);
  await shot(alice, "11-send-solana-paid");
  check("2.40 dollars are at the Solana address", (await hand(`/balance?chain=solana&address=${receiver}`)).amount === "2400000");
  await button(page, "Done").click();

  // Dollars to another wallet on Dahba
  const bob = await person(browser, "bob");
  await button(bob.page, "Receive").click();
  await bob.page.locator(".dialog .segments button", { hasText: "Public" }).click();
  const bobAddress = ((await bob.page.locator(".dialog .address").textContent()) ?? "").trim();
  await bob.page.locator(".dialog .close").click();
  if (!bobAddress.startsWith("dahbadev1q")) throw new Error(`not bob's public address: ${bobAddress}`);
  const held = (await home(alice)).usdc;
  const paid = await sendDollars(alice, bobAddress, 1.5, "12-send-dahba");
  check("a payment on Dahba has no payout fee", !("Payout fee" in paid.priced));
  await paid.dialog.locator("h1", { hasText: "Sent" }).waitFor({ timeout: 60_000 });
  await button(page, "Done").click();
  await until("bob's dollars", async () => (await home(bob)).usdc === 1.5, 180_000);
  await until("alice's dollars less", async () => Math.abs((await home(alice)).usdc - (held - 1.5)) < 0.011, 120_000);
  await shot(bob, "13-home-bob");

  // The page loaded again: the wallet stays open, with its coins
  await page.reload();
  await until("Home after the page is loaded again", async () => (await home(alice)).usdc !== null && (await home(alice)).usdc > 0, 120_000);
  await shot(alice, "14-home-after-reload");

  for (const who of people) check(`${who.name}'s page said nothing was wrong`, who.errors.length === 0 || (log(who.errors.join("\n")), false));
} catch (error) {
  failures.push(String(error?.message ?? error));
  log("FAILED:", error?.stack ?? error);
  for (const who of people) await shot(who, "failed").catch(() => undefined);
  for (const who of people) if (who.errors.length) log(`${who.name}'s page:`, who.errors.join("\n"));
} finally {
  await browser?.close().catch(() => undefined);
  await new Promise((done) => (server ? server.httpServer.close(done) : done()));
  // The network's own test and everything it started: they are one group of processes
  for (const child of started) {
    try {
      process.kill(-child.pid, "SIGTERM");
    } catch {
      // Already gone
    }
  }
  await sleep(1500);
}
log(failures.length ? `FAILED (${failures.length}): ${failures.join("; ")}` : "PASS");
log("files in", dir);
process.exit(failures.length ? 1 : 0);
