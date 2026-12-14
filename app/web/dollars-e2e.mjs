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
// The ports of e2e.local.ts, and this page's own. Two runs on one computer at once take each
// other's network for their own: E2E_PORTS=<number> moves every port of this one, and of the
// network it starts, up by that much.
const MOVED = Number(process.env.E2E_PORTS ?? 0) || 0;
const NODE = `ws://127.0.0.1:${47930 + MOVED}`;
const DESK = `http://127.0.0.1:${18092 + MOVED}`;
const HAND = `http://127.0.0.1:${18094 + MOVED}`;
const PAGE = 1433 + MOVED;
const PASSWORD = "correct horse battery";
const PATIENCE = Number(process.env.E2E_PATIENCE ?? 1) || 1;
// The parts to run, by the wallet each is of: alice (dollars paid in, swapped, sent out, moved and
// paid privately, with bob) and carol (swaps out of a wallet that holds only private dollars). One
// part alone takes minutes on a network that stays up (`E2E_STAY=1 node test/e2e.local.ts` in
// keeper/dollars, or a run of this one stopped with its network left up): E2E_PARTS=carol
const PARTS = (process.env.E2E_PARTS ?? "alice,carol").split(",").map((part) => part.trim());
// The browser the pages run in, and how many cores it tells them of. A phone is not this machine:
// an iPhone runs every browser on Safari's engine and tells of 4 cores, and what takes this
// machine's twelve a moment takes it several times as long. E2E_BROWSER=webkit E2E_CORES=4 is the
// nearest to one that runs here.
const BROWSER = process.env.E2E_BROWSER ?? "chromium";
const CORES = Number(process.env.E2E_CORES ?? 0) || 0;
// E2E_AGENT=iphone has the pages say they are an iPhone's. An iPhone tells of 4 cores and has 6,
// and the wallet makes proofs on six threads there (web/worker.ts): with it the run goes as that
// rule has it go on the phone. Nothing else in the page reads what browser it is in.
const AGENTS = { iphone: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1" };
const AGENT = AGENTS[process.env.E2E_AGENT ?? ""];
/** How many threads the wallet makes proofs on where the pages say that: one line of its report for each */
const THREADS = AGENT === AGENTS.iphone ? 6 : 0;
// How long a swap out of the private balance may take after the press, in seconds, on this
// computer: read before the press (its proof is made by then), pressed the moment its price shows
// (it waits for its one proof), and pressed at once on a page just loaded (the key is still being
// built too). A phone takes about two and a half times as long as this computer does with four of
// its cores (measured: the same swap, 32.4 s on an iPhone and 13.6 s here).
const AT_MOST = { read: 2, hurried: 6, loaded: 9 };
/** How soon after the press the Swap window says what it is doing, in ms: the swap is made behind it */
const ANSWERS_IN = 1000;
/** How long a price is read before the press, where it is read: longer than a proof takes here */
const READS_FOR = 6_000;
// Taking a screenshot puts a stylesheet of the test's own into the page. The page's policy
// refuses it, as it should, and Safari's engine says so in the page's console: no word of the page's.
const OF_A_SCREENSHOT = /^Refused to apply a stylesheet because its hash, its nonce, or 'unsafe-inline' does not appear in the style-src directive/;
/** A Solana address, as Receive shows one */
const solanaShape = /^[1-9A-HJ-NP-Za-km-z]{32,44}$/;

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
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2, ...(AGENT ? { userAgent: AGENT } : {}) });
  if (CORES) await context.addInitScript((cores) => Object.defineProperty(Navigator.prototype, "hardwareConcurrency", { get: () => cores }), CORES);
  const page = await context.newPage();
  const errors = [];
  page.on("console", (message) => message.type() === "error" && !OF_A_SCREENSHOT.test(message.text()) && errors.push(message.text()));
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

/**
 * What the Received window says, as numbers: what came, the figure in the middle, and from the card
 * under it what was sent and the fee the desk kept for the coins it paid out for it. A desk that
 * keeps none shows no card: what came is what was sent.
 */
async function deposited(dialog) {
  const figure = (text) => Number((text ?? "").replace(/[^\d.]/g, ""));
  const card = await lines(dialog);
  const got = figure(await dialog.locator(".done .sum").textContent());
  return { got, sent: card.Sent ? figure(card.Sent) : got, fee: figure(card["Deposit fee"] ?? "0") };
}

/**
 * Fills in the Swap window, presses Swap, and waits for it to be done. Returns what the window
 * said, the seconds from the press to Swapped, and how soon after the press the window answered
 * (`answered`, in ms: it says "Swapping" at the press and makes the swap behind that). A person
 * reads the price before the press: `waits` is that long.
 */
async function swap(who, pays, amount, label, waits = 0) {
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
  if (waits) await page.waitForTimeout(waits);
  const begun = Date.now();
  await dialog.locator("form .btn.primary").click();
  // A form that comes back with what is wrong never answers: the wait below says what it said
  const answered = await dialog.locator(".done h1").first().waitFor({ timeout: 15_000 }).then(() => Date.now() - begun, () => NaN);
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
  // What a swap out of the private balance waited for, as the engine counted it (the page keeps
  // the last such line): "proofs 2100, blocks 0, key 3000, proof 2000, cores 40 41 40 42"
  const took = await page.evaluate(() => document.documentElement.dataset.took ?? "");
  return { priced, gets, note, got, seconds, answered, atOnce, said, took };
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

/** The two parts of the dollars as Home shows them under their line, which is opened for it */
async function parts({ page }) {
  if ((await page.locator('[data-part="dollar-public"]').count()) === 0) await page.locator('button[data-coin="dollar"]').click();
  return page.evaluate(() => {
    const read = (kind) => Number((document.querySelector(`[data-part="dollar-${kind}"] .amount`)?.textContent ?? "").replace(/[$,]/g, ""));
    return { public: read("public"), private: read("private") };
  });
}

/** Moves dollars out of the balance named into the wallet's other one, and waits for the window to say Moved */
async function moveDollars(who, from, amount, label) {
  const { page } = who;
  await button(page, "Move").click();
  const dialog = page.locator(".dialog");
  const form = dialog.locator(".stack > .form");
  await form.locator(".segments button", { hasText: "USDC" }).click();
  await form.locator(`[data-from="${from}"]`).click();
  await form.getByPlaceholder("0").fill(String(amount));
  const priced = await until("a price for the move", async () => {
    const now = await lines(form);
    const error = await wrong(form);
    if (error) throw new Error(`the Move window says: ${error}`);
    return now["Network fee"] ? now : null;
  }, 30_000);
  await shot(who, `${label}-priced`);
  const begun = Date.now();
  await form.locator(".btn.primary").click();
  await until("the move to be sent", async () => {
    const error = await wrong(dialog);
    if (error) throw new Error(`the Move window says: ${error}`);
    return (await dialog.locator("h1", { hasText: "Moved" }).count()) > 0;
  }, 600_000);
  await shot(who, `${label}-done`);
  await button(page, "Done").click();
  return { priced, seconds: (Date.now() - begun) / 1000 };
}

/**
 * Fills in the Send window for dollars, on the network named, and presses Send. Leaves the window
 * open on what it says after. On Dahba it is paid privately where `from` says "private", and
 * publicly else: the window's Private switch is set either way. Both pay out of both balances as
 * one. On another network there is no such switch.
 */
async function sendDollars(who, network, to, amount, label, from, waits = 0) {
  const { page } = who;
  await button(page, "Send").click();
  const dialog = page.locator(".dialog");
  // The form that is seen: the other coin's form lies unseen under it, so that the window is one size
  const form = dialog.locator(".stack > .form");
  await form.locator(".segments button", { hasText: "USDC" }).click();
  await form.locator(".segments button", { hasText: network }).click();
  await form.getByPlaceholder(`${network} address`).fill(to);
  await form.getByPlaceholder("0").fill(String(amount));
  if (network === "Dahba") await form.locator(".privacy:not(.spare) .switch").setChecked(from === "private");
  else if ((await form.locator(".privacy:not(.spare)").count()) > 0) throw new Error(`Send has a Private switch on ${network}`);
  const priced = await until("a price for the payment", async () => {
    const now = await lines(form);
    const error = await wrong(form);
    if (error) throw new Error(`the Send window says: ${error}`);
    return now["Network fee"] ? now : null;
  }, 30_000);
  await shot(who, `${label}-priced`);
  // How many transactions the window counts: one where it names no count
  const steps = Number(/(\d+) transactions/.exec(await form.innerText())?.[1] ?? 1);
  // A person reads what the window says before the press: `waits` is that long
  if (waits) await page.waitForTimeout(waits);
  const pressed = Date.now();
  await form.locator(".btn.primary").click();
  await until("the payment to be sent", async () => {
    const error = await wrong(dialog);
    if (error) throw new Error(`the Send window says: ${error}`);
    // The window says "Sending" or "Moving" from the press, while the payment is made behind it
    return (await dialog.locator(".done h1", { hasNotText: /^(Sending|Moving)$/ }).count()) > 0;
  }, 600_000);
  // From the press to the payment made and with the node
  return { dialog, priced, steps, seconds: (Date.now() - pressed) / 1000 };
}

const started = [];
let browser, server;
try {
  log("files in", dir);
  log("building the page for the dev network, with the desk of this machine");
  const built = { VITE_DAHBA_NETWORK: "devnet", VITE_DAHBA_NODE: NODE, VITE_DAHBA_DESK: DESK };
  // E2E_BUILT=1: the page as it was built for this network before, where only the browser differs
  if (!process.env.E2E_BUILT) execFileSync("pnpm", ["web:build"], { cwd: app, stdio: "inherit", env: { ...process.env, ...built } });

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
  // This server answers "not changed" to a page loaded again without the page's headers, and
  // Safari's engine then refuses the wallet's worker (the site's host sends them with that answer
  // too, and the page loads again there). So here every file is asked for as if for the first time.
  server.middlewares.stack.unshift({
    route: "",
    handle: (request, _response, next) => {
      delete request.headers["if-none-match"];
      delete request.headers["if-modified-since"];
      next();
    },
  });
  browser = await playwright[BROWSER].launch();
  log(`pages in ${BROWSER}${CORES ? `, told of ${CORES} cores` : ""}${AGENT ? `, as ${process.env.E2E_AGENT}` : ""}`);

  if (PARTS.includes("alice")) {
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
    // On Dahba they come in at the wallet's own public address
    await dialog.locator(".segments button", { hasText: "Dahba" }).click();
    check("Receive names the wallet's own address for dollars on Dahba", Boolean(await shown(/^dahba[a-z]*1q[a-z0-9]+$/)));
    await dialog.locator(".segments button", { hasText: "Solana" }).click();

    await hand("/pay", { chain: "solana", to: solana, amount: "30000000" });
    let begun = Date.now();
    // 30 dollars on Solana, with the window open: it says how far they are, and ends on what was
    // received. Each deposit pays the desk for the coins it pays out for it, so what comes is the 30
    // less that fee.
    const received = () => dialog.locator("h1", { hasText: "Received" }).count();
    await until("the window to say dollars are coming", async () => /^[\d.]+ USDC /.test(await noted(dialog)) || (await received()) > 0, 240_000);
    log(`the window said so after ${((Date.now() - begun) / 1000).toFixed(0)}s`);
    await shot(alice, "3-receive-on-its-way");
    await until("the window to end on what was received", async () => (await received()) > 0, 300_000);
    // The amount with USD Coin's mark, and under it the chain it was paid on with its own: "on Solana"
    const came = [(await dialog.locator(".done .sum").textContent()).replace(/\s+/g, " ").trim(), (await dialog.locator(".done .on").textContent()).replace(/\s+/g, " ").trim()];
    const marked = (await dialog.locator(".done .sum .coin-logo").count()) === 1 && (await dialog.locator(".done .on .chain-logo").count()) === 1;
    const first = await deposited(dialog);
    log("the window said:", came.join(" / "), JSON.stringify(first));
    check("it ends on Received, the 30 sent less the deposit fee, on Solana, each with its mark", first.sent === 30 && first.fee > 0 && Math.abs(first.got - (30 - first.fee)) < 1e-6 && came[1] === "on Solana" && marked);
    await shot(alice, "3-received");
    await button(page, "Done").click();
    await until("the dollars that came on Home", async () => Math.abs((await home(alice)).usdc - first.got) < 0.011, 300_000);
    log(`${first.got} dollars were in the wallet ${((Date.now() - begun) / 1000).toFixed(0)}s after 30 were paid on Solana`);
    // The first payment in brings coins for the network's fees
    await until("the coins that come with the first dollars", async () => (await home(alice)).coins >= 2, 60_000);
    now = await home(alice);
    // Each of the three figures is to the cent: their sum can be a cent and a half off
    check("Home counts the dollars and the coins in dollars", Math.abs(now.usdc - first.got) < 0.011 && now.dahba !== null && now.dahba > 0 && Math.abs(now.total - (now.usdc + now.dahba)) < 0.016);
    await shot(alice, "4-home-30");

    // 20 on Base, with the window closed: Home says they are on their way, then has them, less the
    // deposit fee (the 20 once the desk has settled that)
    const held30 = now.usdc;
    const landed = (seen) => seen.usdc > held30 + 19;
    await hand("/pay", { chain: "base", to: base, amount: "20000000" });
    begun = Date.now();
    const coming = await until("Home to say dollars are on their way, or to have them", async () => {
      const seen = await home(alice);
      return seen.coming || landed(seen) ? seen : null;
    }, 300_000);
    const onWay = Number(/^\+([\d.]+) on its way$/.exec(coming.coming)?.[1]);
    check("Home says what is on its way", onWay > 19 && onWay <= 20);
    log("Home said:", coming.coming);
    if (coming.coming) await shot(alice, "5-home-on-its-way");
    await until("the 20 less their fee on Home", async () => landed(await home(alice)), 300_000);
    log(`20 more were in the wallet ${((Date.now() - begun) / 1000).toFixed(0)}s after they were paid on Base, less their fee`);

    // Dollars for coins: 45 of what came, which are two pieces, so the wallet joins them first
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
    const left = (seen) => Math.abs(seen.usdc - (before.usdc - 45)) < 0.011;
    check("Home has the swap the moment it is out", left(sold.atOnce) && sold.atOnce.coins > before.coins + 1);
    log("Home at once:", JSON.stringify(sold.atOnce), "before:", JSON.stringify(before));
    let moved = await moves(alice, sold.atOnce, 75_000);
    check("Home does not move again while the block takes the swap", moved.length === 0);
    if (moved.length) log("it showed:", JSON.stringify(moved));
    await until("the dollars to be gone and the coins there", async () => {
      const seen = await home(alice);
      return left(seen) && seen.coins > before.coins + 1;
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
    check("Home has that swap too the moment it is out", bought.atOnce.usdc > now.usdc && bought.atOnce.coins < now.coins - coinsPaid + 1);
    moved = await moves(alice, bought.atOnce, 75_000);
    check("Home does not move again while the block takes it", moved.length === 0);
    if (moved.length) log("it showed:", JSON.stringify(moved));
    const after = await until("the dollars the coins bought", async () => {
      const seen = await home(alice);
      return seen.usdc > now.usdc && seen.coins < now.coins - coinsPaid + 1 ? seen : null;
    }, 120_000);
    check("what the window said it brings is what came", Math.abs(after.usdc - now.usdc - Number(bought.got.replace(/[^\d.]/g, ""))) < 0.011);

    // Dollars out to Solana: a Send to a Solana address
    const receiver = solanaAddress();
    begun = Date.now();
    const out3 = await sendDollars(alice, "Solana", receiver, 3, "9-send-solana");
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
    await bob.page.locator(".dialog .private-line:not(.spare) .switch").setChecked(false);
    const bobAddress = ((await bob.page.locator(".dialog .address").textContent()) ?? "").trim();
    await bob.page.locator(".dialog .close").click();
    if (!bobAddress.startsWith("dahbadev1q")) throw new Error(`not bob's public address: ${bobAddress}`);
    const held = (await home(alice)).usdc;
    const paid = await sendDollars(alice, "Dahba", bobAddress, 1.5, "12-send-dahba");
    check("a payment on Dahba has no payout fee", !("Payout fee" in paid.priced));
    await paid.dialog.locator("h1", { hasText: "Sent" }).waitFor({ timeout: 60_000 });
    await button(page, "Done").click();
    await until("bob's dollars", async () => (await home(bob)).usdc === 1.5, 180_000);
    await until("alice's dollars less", async () => Math.abs((await home(alice)).usdc - (held - 1.5)) < 0.011, 120_000);
    await shot(bob, "13-home-bob");

    // The private side of dollars. Alice moves 2 of hers into her private balance: Home counts as
    // many as before, 2 of them private.
    const whole = (await home(alice)).usdc;
    const open = (await parts(alice)).public;
    const moved2 = await moveDollars(alice, "public", 2, "15-move-private");
    log(`moved 2 USDC to private in ${moved2.seconds.toFixed(0)}s`);
    await until("2 dollars in the private balance", async () => (await parts(alice)).private === 2, 180_000);
    now = await home(alice);
    check("a move leaves as many dollars as there were", Math.abs(now.usdc - whole) < 0.011 && Math.abs((await parts(alice)).public - (open - 2)) < 0.011);
    await shot(alice, "15-home-two-parts");

    // Half a dollar to Bob's private address, out of the private balance
    await button(bob.page, "Receive").click();
    await bob.page.locator(".dialog .segments button", { hasText: "USDC" }).click();
    await bob.page.locator(".dialog .segments button", { hasText: "Dahba" }).click();
    await bob.page.locator(".dialog .private-line:not(.spare) .switch").check();
    const bobPrivate = ((await bob.page.locator(".dialog .address").textContent()) ?? "").trim();
    await shot(bob, "16-receive-private");
    await bob.page.locator(".dialog .close").click();
    if (!bobPrivate.startsWith("dahbadev1") || bobPrivate === bobAddress || bobPrivate.startsWith("dahbadev1q")) throw new Error(`not bob's private address: ${bobPrivate}`);
    begun = Date.now();
    const privately = await sendDollars(alice, "Dahba", bobPrivate, 0.5, "16-send-private", "private");
    await privately.dialog.locator("h1", { hasText: "Sent" }).waitFor({ timeout: 60_000 });
    log(`sent 0.5 USDC privately in ${((Date.now() - begun) / 1000).toFixed(0)}s, ${privately.seconds.toFixed(1)}s of it after the press`);
    await button(page, "Done").click();
    await until("bob's private half dollar", async () => (await parts(bob)).private === 0.5, 180_000);
    check("bob holds them beside his public ones", (await home(bob)).usdc === 2 && (await parts(bob)).public === 1.5);
    await until("alice's private balance less", async () => (await parts(alice)).private === 1.5, 120_000);

    // One balance: 2 dollars privately, where the private balance holds 1.5. The half dollar it
    // lacks comes over from the public balance first.
    const held16 = await parts(alice);
    begun = Date.now();
    const across = await sendDollars(alice, "Dahba", bobPrivate, 2, "16-send-private-both", "private");
    await across.dialog.locator("h1", { hasText: "Sent" }).waitFor({ timeout: 60_000 });
    log(`sent 2 USDC privately out of both balances in ${((Date.now() - begun) / 1000).toFixed(0)}s, ${across.seconds.toFixed(1)}s of it after the press`);
    check("the window said Private: On", (await lines(across.dialog)).Private === "On");
    await button(page, "Done").click();
    await until("bob's private two and a half dollars", async () => (await parts(bob)).private === 2.5, 180_000);
    await until("alice's private balance empty, half a dollar less in public", async () => {
      const now = await parts(alice);
      return now.private === 0 && Math.abs(now.public - (held16.public - 0.5)) < 0.011;
    }, 120_000);
    // And 1.5 into the private balance again, for what follows
    await moveDollars(alice, "public", 1.5, "16-move-private-again");
    await until("1.5 dollars in the private balance again", async () => (await parts(alice)).private === 1.5, 180_000);

    // A swap of more dollars than the public balance holds takes the rest from the private one
    const held2 = await parts(alice);
    const selling = Math.floor((held2.public + 0.2) * 100) / 100;
    const both = await swap(alice, "USDC", selling, "18-swap-both-parts");
    log(`swapped ${selling} USDC out of both parts in ${both.seconds.toFixed(0)}s:`, JSON.stringify(both.said));
    await until("the dollars of both parts to be sold", async () => {
      const left = await parts(alice);
      return left.public < 0.011 && Math.abs(left.private - (held2.private - (selling - held2.public))) < 0.021;
    }, 180_000);
    await shot(alice, "18-home-after-swap");

    // Paid out on Solana with nothing public left: what is paid out is made public first, then paid
    // out as any other
    const second = solanaAddress();
    begun = Date.now();
    const out4 = await sendDollars(alice, "Solana", second, 1.2, "17-payout-private");
    check("a payout out of the private balance counts the step before it", Number(out4.priced["Payout fee"]?.split(" ")[0]) === 0.6 && out4.priced["They get"] === "0.60 USDC");
    await until("the window to say it was paid", async () => {
      const said = await wrong(out4.dialog);
      if (said) throw new Error(`the payment out was held: ${said}`);
      return (await out4.dialog.locator("h1", { hasText: "Paid" }).count()) > 0;
    }, 600_000);
    log(`paid out of the private balance ${((Date.now() - begun) / 1000).toFixed(0)}s after the press`);
    check("0.60 dollars are at the Solana address", (await hand(`/balance?chain=solana&address=${second}`)).amount === "600000");
    await button(page, "Done").click();
    await until("alice's balances after the payout", async () => {
      const now = await parts(alice);
      return now.public < 0.011 && Math.abs(now.private - 0.1) < 0.021;
    }, 120_000);
    await shot(alice, "17-home-after-payout");

    // Dollars paid in on Solana for the private address: Receive keeps the Private switch on
    // Solana, shows another deposit address for it, and what is paid there lands in the private part
    const partsBefore = await parts(alice);
    await button(page, "Receive").click();
    await dialog.locator(".segments button", { hasText: "USDC" }).click();
    await dialog.locator(".segments button", { hasText: "Solana" }).click();
    const privateTurn = dialog.locator(".private-line:not(.spare) .switch");
    check("Receive on Solana has the Private switch", (await privateTurn.count()) === 1);
    await privateTurn.setChecked(false);
    check("with Private off it is the deposit address from before", (await until("the Solana address again", () => shown(solanaShape), 30_000)) === solana);
    await privateTurn.setChecked(true);
    const hidden = await until("the private deposit's Solana address", async () => {
      if (await error()) throw new Error(`Receive says: ${await error()}`);
      const at = await shown(solanaShape);
      return at && at !== solana && at;
    }, 30_000);
    log("alice pays dollars in privately at", hidden);
    await shot(alice, "18-receive-solana-private");
    // 20 of them: the first deposit to an address pays for the 2 DAH that come with it, at the
    // market's price, and the swaps above left a coin of this small market at 30 cents
    await hand("/pay", { chain: "solana", to: hidden, amount: "20000000" });
    begun = Date.now();
    await until("the window to end on the 20 dollars received", async () => (await received()) > 0, 300_000);
    const hid = [(await dialog.locator(".done .sum").textContent()).replace(/\s+/g, " ").trim(), (await dialog.locator(".done .on").textContent()).replace(/\s+/g, " ").trim()];
    const hidden20 = await deposited(dialog);
    log("the window said:", hid.join(" / "), JSON.stringify(hidden20));
    check("it ends on Received, the 20 sent less the deposit fee, on Solana", hidden20.sent === 20 && Math.abs(hidden20.got - (20 - hidden20.fee)) < 1e-6 && hid[1] === "on Solana");
    await button(page, "Done").click();
    await until("what came in the private part, none in the public", async () => {
      const now = await parts(alice);
      return Math.abs(now.private - (partsBefore.private + hidden20.got)) < 0.011 && Math.abs(now.public - partsBefore.public) < 0.011;
    }, 300_000);
    log(`${hidden20.got} dollars were in the private part ${((Date.now() - begun) / 1000).toFixed(0)}s after 20 were paid on Solana`);
    await shot(alice, "18-home-after-private-deposit");

    // The list of transactions has what was done with the dollars, each row in USDC: what came
    // in, what was swapped, sent and moved
    const listed = async (who) => {
      await who.page.locator(".sidebar .nav", { hasText: "Transactions" }).click();
      await who.page.locator(".table .tr").first().waitFor({ timeout: 30_000 });
      const rows = await who.page.locator(".table .tr").evaluateAll((all) => all.map((row) => `${row.querySelector(".what")?.textContent?.trim()} ${row.querySelector(".amt")?.textContent?.replace(/\s+/g, " ").trim()}`));
      await shot(who, "19-transactions");
      await who.page.locator(".sidebar .nav", { hasText: "Home" }).click();
      return rows;
    };
    const has = (rows, what) => rows.some((row) => what.test(row));
    const alices = await listed(alice);
    log("alice's transactions:", JSON.stringify(alices));
    check("the list has the dollars that came in", has(alices, /^Received \+[\d.,]+ USDC$/));
    check("the list has the dollars that came in privately", has(alices, /^Received privately \+[\d.,]+ USDC$/));
    check("the list has a swap for dollars and one out of them", has(alices, /^Swapped \+[\d.,]+ USDC-.+ DAH$/) && has(alices, /^Swapped \+.+ DAH-[\d.,]+ USDC$/));
    check("the list has the payment on Dahba", has(alices, /^Sent -1\.50 USDC$/));
    check("the list has the private payment", has(alices, /^Sent privately -0\.50 USDC$/));
    check("the list has the moves", has(alices, /^Moved to private [+-]?2\.00 USDC$/) && has(alices, /^Moved to private [+-]?1\.50 USDC$/));
    check("no row of a payment of dollars is one of coins", !has(alices, /^Sent -1(\.\d+)? DAH$/));
    const bobs = await listed(bob);
    log("bob's transactions:", JSON.stringify(bobs));
    check("bob's list has what he was paid", has(bobs, /^Received \+1\.50 USDC$/) && has(bobs, /^Received privately \+0\.50 USDC$/));

    // The page loaded again: the wallet stays open, with its coins. It opens on what it last kept and
    // reads the blocks since: the private dollars are as they were once it has.
    const kept = (await parts(alice)).private;
    await page.reload();
    await until("Home after the page is loaded again", async () => (await home(alice)).usdc !== null && (await home(alice)).usdc > 0, 120_000);
    await until("the private dollars as they were", async () => Math.abs((await parts(alice)).private - kept) < 0.011, 120_000);
    await shot(alice, "14-home-after-reload");

    // A private payment that is one transaction: the wallet holds private coins for its fee (what
    // the payments above left there). How
    // long the press takes, on a page that was just loaded (the proving key is not built yet), on
    // one that has it, and where the window stood ten seconds before the press.
    for (const [said, waits] of [["on a page just loaded", 0], ["with the key built", 0], ["ten seconds after the window priced it", 10_000]]) {
      const held = (await parts(alice)).private;
      const one = await sendDollars(alice, "Dahba", bobPrivate, 0.3, `20-one-step-${waits}`, "private", waits);
      await one.dialog.locator("h1", { hasText: "Sent" }).waitFor({ timeout: 60_000 });
      log(`sent 0.3 USDC privately, ${one.steps} transaction(s), ${said}: ${one.seconds.toFixed(1)}s after the press`);
      await button(page, "Done").click();
      await until("the private dollars less", async () => Math.abs((await parts(alice)).private - (held - 0.3)) < 0.011, 180_000);
      await page.waitForTimeout(15_000);
    }
  }

  if (PARTS.includes("carol")) {
    // Dollars for coins out of a wallet that holds both privately only, as one whose first deposit
    // was to its private address: the coins that came with it are private too. The swap goes out
    // of the private balance as one transaction with one proof, which is made while its price is
    // read, and pays its own fee out of what it brings.
    const carol = await person(browser, "carol");
    await button(carol.page, "Receive").click();
    const receives = carol.page.locator(".dialog");
    await receives.locator(".segments button", { hasText: "USDC" }).click();
    await receives.locator(".segments button", { hasText: "Solana" }).click();
    const carolsAddress = async () => ((await receives.locator(".address").textContent()) ?? "").trim();
    const carolsPrivateTurn = receives.locator(".private-line:not(.spare) .switch");
    await carolsPrivateTurn.setChecked(false);
    const carolsPublic = await until("carol's Solana address", async () => solanaShape.test(await carolsAddress()) && carolsAddress(), 30_000);
    await carolsPrivateTurn.setChecked(true);
    const carolsPrivate = await until("carol's private deposit address", async () => {
      const at = await carolsAddress();
      return solanaShape.test(at) && at !== carolsPublic && at;
    }, 30_000);
    log("carol pays dollars in privately at", carolsPrivate);
    // 20, as alice's last: at this market's price, the fee for the 2 DAH that come with a first
    // deposit takes most of 10
    await hand("/pay", { chain: "solana", to: carolsPrivate, amount: "20000000" });
    await until("carol's deposit to be received", async () => (await receives.locator("h1", { hasText: "Received" }).count()) > 0, 300_000);
    const carols = await deposited(receives);
    await button(carol.page, "Done").click();
    await until("carol's private dollars and the coins that came with them", async () => {
      const [now, held] = [await home(carol), await parts(carol)];
      return Math.abs(held.private - carols.got) < 0.011 && held.public < 0.011 && now.coins >= 1.9;
    }, 300_000);
    await shot(carol, "21-home-private-only");
    // Pressed the moment the price shows, as a person in a hurry does: it waits for its one proof
    const hurried = await swap(carol, "USDC", 2, "21-swap-private-at-once");
    log(`carol swapped 2 private USDC, pressed at once: ${hurried.seconds.toFixed(1)}s after the press, its window answered in ${hurried.answered} ms`, hurried.took);
    await until("carol's private dollars less 2", async () => Math.abs((await parts(carol)).private - (carols.got - 2)) < 0.021, 180_000);
    // The next swap spends what came back of the first, once the wallet has read its block: on
    // this network at once, on the main one three seconds later (the wallet reads 30 blocks behind
    // the newest there). A person starts the next swap a few seconds after the first.
    await carol.page.waitForTimeout(5_000);
    // Pressed after the price was read: the proof is made by then
    const read = await swap(carol, "USDC", 2, "21-swap-private-read", READS_FOR);
    log(`carol swapped 2 private USDC, ${READS_FOR / 1000} seconds after the price: ${read.seconds.toFixed(1)}s after the press, its window answered in ${read.answered} ms`, read.took);
    await until("carol's private dollars less 4", async () => Math.abs((await parts(carol)).private - (carols.got - 4)) < 0.021, 180_000);
    // Pressed the moment the page is loaded again, as after an update: the key proofs are made
    // with is built from the moment the wallet opens, and the swap waits for what is left of it
    await carol.page.reload();
    await until("carol's Home after the page is loaded again", async () => ((await home(carol)).usdc ?? 0) > 0, 120_000);
    const loaded = await swap(carol, "USDC", 2, "21-swap-private-loaded");
    log(`carol swapped 2 private USDC, pressed at once on a page just loaded: ${loaded.seconds.toFixed(1)}s after the press, its window answered in ${loaded.answered} ms`, loaded.took);
    await until("carol's private dollars less 6", async () => Math.abs((await parts(carol)).private - (carols.got - 6)) < 0.021, 180_000);

    const waited = (swapped, what) => Number(new RegExp(`\\b${what} (\\d+)`).exec(swapped.took)?.[1] ?? NaN);
    // The press is answered at once, whatever the proof takes: on a phone that is several seconds
    check(`a swap out of private dollars answers the press within ${ANSWERS_IN} ms: its window says so and makes it behind that`, [hurried, read, loaded].every((swapped) => swapped.answered < ANSWERS_IN));
    check("a swap out of private dollars is one transaction: it waits for no block", [hurried, read, loaded].every((swapped) => waited(swapped, "blocks") === 0));
    check("a swap out of private dollars read before the press waits for no proof", waited(read, "proofs") < 400 && read.seconds < AT_MOST.read);
    check(`a swap out of private dollars pressed at once is done in ${AT_MOST.hurried} seconds`, hurried.seconds < AT_MOST.hurried);
    check(`a swap out of private dollars on a page just loaded is done in ${AT_MOST.loaded} seconds`, loaded.seconds < AT_MOST.loaded);
    // The engine times every one of its threads: as many figures as it has threads
    const threads = (swapped) => (/\bcores ([\d ]+)/.exec(swapped.took)?.[1] ?? "").trim().split(" ").filter(Boolean).length;
    if (THREADS) check(`the pages say they are an iPhone's, and proofs are made on ${THREADS} threads`, [hurried, read, loaded].every((swapped) => threads(swapped) === THREADS));
  }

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
