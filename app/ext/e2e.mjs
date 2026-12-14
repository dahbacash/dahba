// The browser extension, end to end, on a throwaway dev network of real nodes, in real browsers
// with the built extension loaded.
//
//   DAHBA_BIN=<folder with dahbad and stratum-bridge> node ext/e2e.mjs
//
// The wallet engine itself is tried by `web/e2e.mjs`. This tries what the extension adds: the
// engine in a hidden page that the popup, the side panel and a tab share. It builds the extension
// for the dev network and then, as people with a browser each: installs it (the wallet opens in a
// tab), makes a wallet, mines to it, starts a private payment in the popup and closes the popup
// under it, pays from the popup and from the side panel, lets the wallet lock itself, sees the
// engine's page close and come back, restores the wallet in a fresh browser, and last switches
// the toolbar button between popup and side panel.
// The stratum bridge must be built with the feature `rkstratum_cpu_miner`.
// Everything it starts it stops, and its files live in $E2E_DIR (default: a new temp folder).

import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, openSync, writeFileSync, rmSync, existsSync, readSync, closeSync, fstatSync } from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");

// As a full path: what is started runs in another folder
const bin = path.resolve(process.env.DAHBA_BIN ?? path.resolve(app, "../target/release"));
const dir = process.env.E2E_DIR ?? mkdtempSync(path.join(tmpdir(), "dahba-ext-e2e-"));
const shots = process.env.E2E_SHOTS ?? path.join(dir, "shots");
// A build of its own: `dist-ext` may be the one loaded by hand in a browser, with a real wallet in it
const extension = path.join(dir, "extension");
// Two of these at once on one computer (two checkouts, each testing its own change) took each
// other's node: E2E_PORTS=<number> moves every port of this one up by that much
const MOVED = Number(process.env.E2E_PORTS ?? 0) || 0;
// Nearly every wait here is a count of blocks (a reward can be spent after some hundred), so the
// chain's pace is the test's. Its node checks no proof of work (params.json) and the miner sends a
// template every tenth of a second as it comes: ten blocks a second, as the network makes, and
// as many beside heavy builds, with no work for the computer.
const PARAMS = { skip_proof_of_work: true };
const PORTS = Object.fromEntries(Object.entries({ p2p: 46711, grpc: 46710, borsh: 47710, stratum: 45655, prom: 42214 }).map(([name, port]) => [name, port + MOVED]));
const NODE = `ws://127.0.0.1:${PORTS.borsh}`;
const PASSWORD = "correct horse battery";
const POPUP = { width: 380, height: 600 };
const PANEL = { width: 400, height: 900 };

const started = [];
const people = [];
const times = {};
const log = (...words) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

function start(name, command, args) {
  // What it prints goes straight to a file, so that it can be read while it runs
  const out = openSync(path.join(dir, `${name}.log`), "a");
  const child = spawn("nice", ["-n", "10", command, ...args], { cwd: dir, stdio: ["ignore", out, out] });
  started.push({ name, child });
  return child;
}

async function stop(name) {
  for (const entry of started.filter((each) => each.name === name && each.child.exitCode === null && each.child.signalCode === null)) {
    entry.child.kill("SIGTERM");
    // The bridge does not always go when asked while its miner is at work
    const hard = setTimeout(() => entry.child.kill("SIGKILL"), 5000);
    await new Promise((done) => entry.child.once("exit", done));
    clearTimeout(hard);
  }
}

async function stopAll() {
  for (const { name } of [...started].reverse()) await stop(name);
}

function bridge(miningKey) {
  writeFileSync(
    path.join(dir, "bridge.yaml"),
    `kaspad_address: "127.0.0.1:${PORTS.grpc}"
block_wait_time: 1000
print_stats: false
log_to_file: false
health_check_port: ""
web_dashboard_port: ""
var_diff: true
shares_per_min: 30
var_diff_stats: false
pow2_clamp: true
extranonce_size: 2
instances:
  - stratum_port: ":${PORTS.stratum}"
    min_share_diff: 4
    prom_port: ":${PORTS.prom}"
    log_to_file: false
`,
  );
  return start("bridge", path.join(bin, "stratum-bridge"), [
    "--config", "bridge.yaml", "--node-mode", "external", "--mine-when-not-synced",
    "--internal-cpu-miner", "--internal-cpu-miner-address", miningKey, "--internal-cpu-miner-threads", "1",
    "--internal-cpu-miner-template-poll-ms", "100", "--internal-cpu-miner-skip-pow",
  ]);
}

// A browser opening, and the extension starting in it, is the computer's own work. How many blocks
// the chain made meanwhile says nothing of it (a wait counted in blocks ends after its seconds
// where the chain goes on), and beside the builds of a release it takes many times as long as on
// a quiet computer: the second person's browser did not have its tab after 20 s there, and the
// whole check failed for the computer's sake. So it has two minutes, however the chain goes.
const OPENS_IN = 120_000;

/** Waits for something of a browser's own start: the value `check` gives once it gives one */
async function opened(what, check) {
  const begun = Date.now();
  for (;;) {
    const value = await check();
    if (value) return value;
    const waited = Date.now() - begun;
    if (waited > OPENS_IN) throw new Error(`Waited ${Math.round(waited / 1000)}s for: ${what}`);
    await sleep(250);
  }
}

/** A person with a browser of their own, the extension installed in it. The wallet's tab opens by itself. */
async function person(name) {
  const begun = Date.now();
  const context = await playwright.chromium.launchPersistentContext(path.join(dir, `browser-${name}`), {
    // The full browser: the headless shell runs no extensions
    channel: "chromium",
    headless: true,
    viewport: { width: 1280, height: 800 },
    deviceScaleFactor: 2,
    args: [`--disable-extensions-except=${extension}`, `--load-extension=${extension}`],
  });
  // What a click on "Copy" would put on the clipboard is kept where this script can read it
  await context.addInitScript(() => {
    const keep = (text) => ((window.__copied = text), Promise.resolve());
    try {
      Object.defineProperty(navigator, "clipboard", { value: { writeText: keep }, configurable: true });
    } catch {
      navigator.clipboard.writeText = keep;
    }
  });
  const worker = context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker", { timeout: OPENS_IN }));
  const who = { name, context, worker, id: new URL(worker.url()).host, errors: [] };
  people.push(who);
  who.tab = await opened(`${name}'s wallet tab, opened by the install`, async () => context.pages().find((page) => page.url().endsWith("/tab.html")));
  // Said where it was slow, so that a run beside heavy work shows what a browser's start took there
  if (Date.now() - begun > 5_000) log(`${name}'s browser and wallet tab took ${Math.round((Date.now() - begun) / 1000)} s to open`);
  watch(who, who.tab, "tab");
  return who;
}

function watch(who, page, label) {
  page.on("console", (message) => message.type() === "error" && who.errors.push(`${label}: ${message.text()}`));
  page.on("pageerror", (error) => who.errors.push(`${label}: ${error}`));
}

/** One of the extension's pages in a tab of the size the browser would give it */
async function open(who, file, size) {
  const page = await who.context.newPage();
  watch(who, page, file);
  if (size) await page.setViewportSize(size);
  await page.goto(`chrome-extension://${who.id}/${file}`);
  return page;
}

/** What the background worker knows: whether the engine's page is there, and what the toolbar button opens */
const browserSide = (who) =>
  who.worker.evaluate(async () => ({
    engine: await chrome.offscreen.hasDocument(),
    popup: (await chrome.action.getPopup({})).split("/").pop(),
    panel: (await chrome.sidePanel.getPanelBehavior()).openPanelOnActionClick,
  }));

/** Asks the engine a command the way a screen does, for what no screen of the extension shows */
const ask = (page, command, args) =>
  page.evaluate(
    ([command, args]) =>
      new Promise((resolve, reject) => {
        const port = chrome.runtime.connect({ name: "dahba-wallet" });
        port.onMessage.addListener((message) => {
          if (message.type === "ready") port.postMessage({ type: "ask", id: 1, command, args });
          if (message.type === "answer") {
            port.disconnect();
            (message.ok ? resolve : reject)(message.value);
          }
        });
      }),
    [command, args],
  );

const button = (page, name) => page.getByRole("button", { name, exact: true });

/** Makes a new wallet and returns its seed phrase */
async function create(page) {
  await button(page, "Create a new wallet").click();
  await page.locator(".words span").first().waitFor();
  const words = await page.locator(".words span").allTextContents();
  const [first, again] = await page.locator(".secret input").all();
  await first.fill(PASSWORD);
  await again.fill(PASSWORD);
  await page.locator(".check input").check();
  await button(page, "Create wallet").click();
  await button(page, "Send").waitFor({ timeout: 60_000 });
  return words.join(" ");
}

async function restore(page, phrase) {
  await button(page, "I already have a wallet").click();
  await page.locator("textarea").fill(phrase);
  const [first, again] = await page.locator(".secret input").all();
  await first.fill(PASSWORD);
  await again.fill(PASSWORD);
  await button(page, "Restore wallet").click();
  await button(page, "Send").waitFor({ timeout: 60_000 });
}

/** The balances on Home: total, and for public and private what is there and what can be spent */
async function balances(page) {
  return page.evaluate(() => {
    // The whole figure is written on each, whether the screen shows it whole or in short (8.4B)
    const figure = (element) => Number(element?.dataset.exact ?? "");
    const rows = [...document.querySelectorAll(".balance")].map((row) => {
      const all = figure(row.querySelector(".amount"));
      // Not the line that says what is on its way to the balance
      const available = row.querySelector(".right .muted:not(.coming)");
      return { all, spendable: available ? figure(available) : all };
    });
    return { total: figure(document.querySelector(".total")), public: rows[0], private: rows[1] };
  });
}

// On a computer that is busy with other work everything comes slowly, a browser's first tab too:
// E2E_PATIENCE=3 waits three times as long (as web/e2e.mjs does)
const PATIENCE = Number(process.env.E2E_PATIENCE ?? 1) || 1;

// What the node has taken in so far, by its log: how many blocks, and when the last one came
const chain = { blocks: 0, last: 0, read: 0, rest: "" };
function chainNow() {
  const file = path.join(dir, "node.log");
  if (!existsSync(file)) return chain;
  const log = openSync(file, "r");
  try {
    const size = fstatSync(log).size;
    if (size > chain.read) {
      const more = Buffer.alloc(size - chain.read);
      readSync(log, more, 0, more.length, chain.read);
      chain.read = size;
      const lines = (chain.rest + more.toString("utf8")).split("\n");
      chain.rest = lines.pop();
      for (const line of lines) {
        const found = /^(\S+) (\S+) .*Accepted (?:(\d+) blocks|block) /.exec(line);
        if (!found) continue;
        chain.blocks += Number(found[3] ?? 1);
        chain.last = Date.parse(`${found[1]}T${found[2]}`) || Date.now();
      }
    }
  } finally {
    closeSync(log);
  }
  return chain;
}
// Blocks a second the chain makes at the least. Nearly every wait here is a count of blocks, and
// beside heavy builds the node takes them in more slowly: a wait counted in seconds alone would
// then fail for the computer's sake and the whole test start over. So a wait's time is up only
// when the chain has also made that many blocks in it, or has stood still for a minute of it, or
// six times the time has gone by. (Before the first block there is no chain to go by, and a busy
// computer is as slow to open a browser: the minute counts from where the wait began.)
const AT_EASE = 1;

async function until(what, check, timeout = 180_000) {
  const begun = Date.now();
  const had = chainNow().blocks;
  timeout *= PATIENCE;
  for (;;) {
    const value = await check();
    if (value) return value;
    const waited = Date.now() - begun;
    if (waited > timeout) {
      const now = chainNow();
      const made = now.blocks - had;
      if (made >= (timeout / 1000) * AT_EASE || Date.now() - Math.max(now.last, begun) > 60_000 || waited > timeout * 6) {
        throw new Error(`Waited ${Math.round(waited / 1000)}s and ${made} blocks for: ${what}`);
      }
    }
    await sleep(500);
  }
}

const place = (page, name) => page.locator(".sidebar .nav", { hasText: name }).click();

async function addresses(page) {
  await button(page, "Receive").click();
  // One address at a time: the public one, and at the Private switch the private one
  const privately = page.locator(".dialog .private-line:not(.spare) .switch");
  await privately.setChecked(false);
  const publicAddress = (await page.locator(".dialog .address").textContent()).trim();
  await privately.setChecked(true);
  const privateAddress = (await page.locator(".dialog .address").textContent()).trim();
  await page.locator(".dialog .close").click();
  return { publicAddress, privateAddress };
}

/** Fills in the Send or the Move window and presses its button */
async function fill(page, { to, from, amount }) {
  await button(page, to ? "Send" : "Move").click();
  const dialog = page.locator(".dialog");
  if (to) await dialog.getByPlaceholder("Address").fill(to);
  await dialog.getByPlaceholder("0").fill(String(amount));
  // Send: the Private switch. Move: the pair of directions, which starts with public to private.
  if (to) await dialog.locator(".privacy .switch").setChecked(from === "private");
  else await dialog.locator(".segments button").nth(from === "public" ? 0 : 1).click();
  // The window prices itself; the fee line fills in
  await until("a price for the payment", async () => (await dialog.locator(".lines .row").first().locator("span").nth(1).textContent()).trim() !== "", 30_000);
  await dialog.locator("form .btn.primary").click();
}

/** A whole payment. Returns the seconds until the window said it was done. */
async function pay(page, payment) {
  const { to } = payment;
  const begun = Date.now();
  await fill(page, payment);
  // The window says "Sending" or "Moving" from the press, while the payment is made behind it:
  // what it says next is the node having it, or the form back with why not
  await page.locator(".dialog .done h1", { hasNotText: /^(Sending|Moving)$/ }).waitFor({ timeout: 900_000 });
  // The node has it: the window says "On its way" until a block has it, then Sent or Moved
  await page.locator(".dialog h1", { hasText: to ? "Sent" : "Moved" }).waitFor({ timeout: 120_000 });
  if (!(await page.locator(".dialog .tick:not(.coming)").isVisible())) throw new Error("done without its tick");
  const seconds = (Date.now() - begun) / 1000;
  await button(page, "Done").click();
  return seconds;
}

async function shot(page, label) {
  mkdirSync(shots, { recursive: true });
  const file = path.join(shots, `${label}.png`);
  await page.screenshot({ path: file, caret: "initial" });
  log("screenshot", file);
}

try {
  for (const file of ["dahbad", "stratum-bridge"]) if (!existsSync(path.join(bin, file))) throw new Error(`missing ${path.join(bin, file)}`);
  log("files in", dir);

  log("building the extension for the dev network");
  execFileSync("pnpm", ["ext:build"], { cwd: app, stdio: "inherit", env: { ...process.env, VITE_DAHBA_NETWORK: "devnet", VITE_DAHBA_NODE: NODE, DAHBA_EXT_OUT: extension } });

  writeFileSync(path.join(dir, "params.json"), JSON.stringify(PARAMS));
  start("node", path.join(bin, "dahbad"), [
    "--devnet", "--utxoindex", "--enable-unsynced-mining", "--nodnsseed", "--disable-upnp", "--yes", "--nologfiles", "--ram-scale=0.3",
    `--override-params-file=${path.join(dir, "params.json")}`,
    "--appdir", path.join(dir, "node"), `--listen=127.0.0.1:${PORTS.p2p}`, `--rpclisten=127.0.0.1:${PORTS.grpc}`, `--rpclisten-borsh=127.0.0.1:${PORTS.borsh}`,
  ]);
  await sleep(5000);

  // Alice installs the extension: the wallet opens in a tab, and she makes a wallet there
  const alice = await person("alice");
  log("chromium", alice.context.browser()?.version() ?? "", "extension", alice.id);
  await button(alice.tab, "Create a new wallet").waitFor({ timeout: 60_000 });
  times.engine = await alice.tab.evaluate(() => ({ engine: document.documentElement.dataset.engine, isolated: self.crossOriginIsolated, cores: navigator.hardwareConcurrency }));
  log("engine", times.engine);
  if (times.engine.engine !== "threads") throw new Error(`the ${times.engine.engine} engine runs`);

  // A popup opened before there is a wallet sends her to that tab and closes
  const early = await alice.context.newPage();
  const closed = early.waitForEvent("close", { timeout: 15_000 }).then(() => true, () => false);
  await early.goto(`chrome-extension://${alice.id}/popup.html`).catch(() => undefined);
  if (!(await closed)) throw new Error("a popup without a wallet stayed open");
  if (alice.context.pages().filter((page) => page.url().endsWith("/tab.html")).length !== 1) throw new Error("a second wallet tab was opened");

  const phrase = await create(alice.tab);
  log("alice has a wallet");
  const aliceKey = await ask(alice.tab, "mining_key");
  if (!aliceKey?.startsWith("dahbaminedev1")) throw new Error(`not a mining key: ${aliceKey}`);
  if ((await alice.tab.locator(".item", { hasText: "Mining key" }).count()) !== 0) throw new Error("the extension shows a mining key");

  // The popup shows the same wallet, open already
  let popup = await open(alice, "popup.html", POPUP);
  await button(popup, "Send").waitFor({ timeout: 30_000 });
  const size = await popup.evaluate(() => ({ width: document.documentElement.offsetWidth, height: document.documentElement.offsetHeight }));
  if (size.width !== POPUP.width || size.height !== POPUP.height) throw new Error(`the popup's page is ${JSON.stringify(size)}`);

  // Blocks are mined to it: every reward is a private coin of hers
  bridge(aliceKey);
  await until("alice's first spendable reward", async () => (await balances(popup)).private.spendable > 0, 240_000);
  log("alice was paid", (await balances(popup)).private);

  // Carol's wallet takes the mining over, so that Alice's balance holds still and blocks keep coming
  const carol = await person("carol");
  await create(carol.tab);
  const carolKey = await ask(carol.tab, "mining_key");
  await stop("bridge");
  bridge(carolKey);

  // Bob gives Alice his two addresses
  const bob = await person("bob");
  await create(bob.tab);
  const bobAt = await addresses(bob.tab);
  if (!bobAt.publicAddress.startsWith("dahbadev1q") || !bobAt.privateAddress.startsWith("dahbadev1z")) throw new Error(`addresses: ${JSON.stringify(bobAt)}`);

  // The blocks found for Alice before the miner changed hands pay her in the blocks after them,
  // which Carol's miner makes. What she had is taken once no reward has come for a while (a hundred
  // blocks), or the rewards read after would count as money from nowhere (as in the web wallet's test).
  let most = { total: -1, at: Date.now() };
  await until("alice's last rewards, all spendable", async () => {
    const now = await balances(popup);
    if (now.total > most.total) most = { total: now.total, at: Date.now() };
    return now.private.all > 0 && now.private.all === now.private.spendable && Date.now() - most.at > 10_000;
  });
  const before = await balances(popup);
  await shot(popup, "1-popup-home");

  // Private to public, the first proof, with the popup closed under it: the engine's page goes on
  const moveBegun = Date.now();
  await fill(popup, { from: "private", amount: 1000 });
  await sleep(300);
  await popup.close();
  await alice.tab.close();
  if (!(await browserSide(alice)).engine) throw new Error("the engine's page went with the popup");
  // Nobody looks for a while
  await sleep(4000);
  popup = await open(alice, "popup.html", POPUP);
  await button(popup, "Send").waitFor({ timeout: 30_000 });
  await until("the moved coins to arrive", async () => (await balances(popup)).public.spendable === 1000);
  times.moveWithPopupClosed = (Date.now() - moveBegun) / 1000;
  log(`moved 1000 to public in ${times.moveWithPopupClosed.toFixed(1)}s, the popup closed meanwhile`);

  // A public payment to Bob from the popup
  times.publicSend = await pay(popup, { to: bobAt.publicAddress, from: "public", amount: 100 });
  await until("bob's public payment", async () => (await balances(bob.tab)).public.all === 100);
  log(`sent 100 publicly from the popup in ${times.publicSend.toFixed(1)}s`);

  // A private payment to Bob from the side panel, while the popup is open too
  const panel = await open(alice, "panel.html", PANEL);
  await button(panel, "Send").waitFor({ timeout: 30_000 });
  await until("alice's private coins to be spendable", async () => {
    const now = await balances(panel);
    return now.private.all === now.private.spendable;
  });
  times.privateSend = await pay(panel, { to: bobAt.privateAddress, from: "private", amount: 50 });
  log(`sent 50 privately from the side panel in ${times.privateSend.toFixed(1)}s`);
  await until("bob's private payment", async () => (await balances(bob.tab)).private.all === 50);
  // Both of her screens show the same wallet
  await until("the popup and the side panel to agree", async () => JSON.stringify(await balances(popup)) === JSON.stringify(await balances(panel)), 30_000);
  await until("alice's change", async () => {
    const now = await balances(panel);
    return now.private.all === now.private.spendable && now.public.all === now.public.spendable;
  });
  const after = await balances(panel);
  const spent = before.total - after.total;
  // 150 sent and the fees of three payments (and room for the fees of combining, were it switched on)
  if (!(spent >= 150 && spent < 160)) throw new Error(`alice had ${before.total}, has ${after.total}`);
  log("alice", after);
  await shot(panel, "2-panel-home");
  await place(popup, "Transactions");
  await shot(popup, "3-popup-transactions");

  // The wallet locks, on every screen at once. Auto-lock is the same lock at a time picked here:
  // the times are the wall clock's, and the test does not sit them out
  await place(popup, "Settings");
  await shot(popup, "4-popup-settings");
  const lengths = await popup.locator("select.pick option").allTextContents();
  if (lengths.join() !== "1 minute,5 minutes,15 minutes,1 hour,4 hours,8 hours,24 hours,7 days,Never") throw new Error(`auto-lock offers ${lengths.join()}`);
  await popup.locator(".item", { hasText: "Lock wallet" }).getByRole("button", { name: "Lock" }).click();
  await button(popup, "Unlock").waitFor({ timeout: 10_000 });
  await button(panel, "Unlock").waitFor({ timeout: 5_000 });
  log("locked, on every screen at once");
  await shot(popup, "5-popup-locked");

  // Locked and nobody looks: the engine's page closes, by itself twenty seconds after the last
  // screen. Closed here at once, as then: what is tried is the way back from a closed engine
  await popup.close();
  await panel.close();
  await alice.worker.evaluate(() => chrome.offscreen.closeDocument());
  await until("the engine's page to close", async () => !(await browserSide(alice)).engine, 10_000);

  // It comes back with the popup, which takes the password from the keyboard at once
  const openBegun = Date.now();
  popup = await open(alice, "popup.html", POPUP);
  await button(popup, "Unlock").waitFor({ timeout: 30_000 });
  times.coldPopupMs = Date.now() - openBegun;
  await popup.keyboard.type("not the password");
  await popup.keyboard.press("Enter");
  await popup.getByText("Wrong password.").waitFor();
  await popup.locator(".secret input").fill("");
  await popup.keyboard.type(PASSWORD);
  await popup.keyboard.press("Enter");
  await button(popup, "Send").waitFor({ timeout: 60_000 });
  // Its coins (less the fees of combining, were it switched on while it stood open at Never)
  await until(
    "the reopened wallet to show its coins",
    async () => {
      const { total } = await balances(popup);
      return total <= after.total && total > after.total - 10;
    },
    60_000,
  );
  log(`a popup on a closed engine showed Unlock after ${times.coldPopupMs} ms, and the wallet has its coins`);

  // Lock is a button in Settings, not one of the places
  if ((await popup.locator(".sidebar .nav", { hasText: "Lock" }).count()) !== 0) throw new Error("the bar of places has a Lock");
  await place(popup, "Settings");
  await popup.locator(".item", { hasText: "Lock wallet" }).getByRole("button", { name: "Lock" }).click();
  await button(popup, "Unlock").waitFor({ timeout: 10_000 });
  await popup.keyboard.type(PASSWORD);
  await popup.keyboard.press("Enter");
  // Unlocked, the popup is on the place it was locked on: its address names the place
  await popup.locator(".item", { hasText: "Lock wallet" }).waitFor({ timeout: 60_000 });
  await place(popup, "Home");
  await button(popup, "Send").waitFor({ timeout: 10_000 });

  // Her seed phrase in a fresh browser finds the same coins
  const again = await person("alice-restored");
  const restoreBegun = Date.now();
  await restore(again.tab, phrase);
  await until("the restored wallet to read the chain", async () => (await balances(again.tab)).total === (await balances(popup)).total && (await again.tab.locator(".status").textContent()).trim() !== "Syncing", 600_000);
  times.restore = (Date.now() - restoreBegun) / 1000;
  log("restored", await balances(again.tab), `in ${times.restore.toFixed(1)}s`);
  await shot(again.tab, "6-tab-home");

  // A password that was forgotten. The popup sends to the tab for it (a popup closes at a click
  // beside it), and there the seed phrase under a new password takes the locked wallet's place.
  const NEW_PASSWORD = "another password";
  await place(again.tab, "Settings");
  await again.tab.locator(".item", { hasText: "Lock wallet" }).getByRole("button", { name: "Lock" }).click();
  await button(again.tab, "Unlock").waitFor({ timeout: 10_000 });
  const asks = await open(again, "popup.html", POPUP);
  const sent = asks.waitForEvent("close", { timeout: 15_000 }).then(() => true, () => false);
  await button(asks, "Forgot password?").click();
  if (!(await sent)) throw new Error("the popup stayed open at Forgot password?");
  if (again.context.pages().filter((page) => page.url().includes("/tab.html")).length !== 1) throw new Error("Forgot password? opened a second wallet tab");
  await shot(again.tab, "7-forgot");
  await button(again.tab, "Restore with seed phrase").click();
  await again.tab.locator("textarea").fill(phrase);
  for (const field of await again.tab.locator(".secret input").all()) await field.fill(NEW_PASSWORD);
  await button(again.tab, "Restore wallet").click();
  await again.tab.locator(".check.missed").waitFor();
  await again.tab.locator(".check input").check();
  await button(again.tab, "Restore wallet").click();
  await button(again.tab, "Send").waitFor({ timeout: 60_000 });
  await until("the wallet that replaced the locked one to read the chain", async () => (await balances(again.tab)).total === (await balances(popup)).total && (await again.tab.locator(".status").textContent()).trim() !== "Syncing", 600_000);
  // The password of before opens nothing now
  await place(again.tab, "Settings");
  await again.tab.locator(".item", { hasText: "Lock wallet" }).getByRole("button", { name: "Lock" }).click();
  // Settings has a password field of its own: the one of the locked screen is waited for
  await button(again.tab, "Unlock").waitFor({ timeout: 10_000 });
  await again.tab.locator(".secret input").fill(PASSWORD);
  await button(again.tab, "Unlock").click();
  await again.tab.getByText("Wrong password.").waitFor();
  await again.tab.locator(".secret input").fill(NEW_PASSWORD);
  await button(again.tab, "Unlock").click();
  // Unlocked, it is on Settings again, where it was locked
  await again.tab.locator(".item", { hasText: "Lock wallet" }).waitFor({ timeout: 60_000 });
  await place(again.tab, "Home");
  await button(again.tab, "Send").waitFor({ timeout: 10_000 });
  log("a forgotten password: from the popup to the tab, and the seed phrase under a new one brought the coins back");

  // Last, what the toolbar button opens. These open a real side panel and a real popup in her browser.
  const start0 = await browserSide(alice);
  if (start0.popup !== "popup.html" || start0.panel) throw new Error(`at first: ${JSON.stringify(start0)}`);
  let gone = popup.waitForEvent("close", { timeout: 15_000 }).then(() => true, () => false);
  await button(popup, "Open as side panel").click();
  if (!(await gone)) throw new Error("the popup stayed open beside the side panel");
  const asPanel = await browserSide(alice);
  if (asPanel.popup !== "" || !asPanel.panel) throw new Error(`as side panel: ${JSON.stringify(asPanel)}`);
  const real = await alice.worker.evaluate(async () => (await chrome.runtime.getContexts({ contextTypes: ["SIDE_PANEL"] })).length);
  if (real !== 1) throw new Error(`${real} side panels are open`);
  const second = await open(alice, "panel.html", PANEL);
  gone = second.waitForEvent("close", { timeout: 15_000 }).then(() => true, () => false);
  await button(second, "Open as popup").click();
  if (!(await gone)) throw new Error("the side panel stayed open");
  await sleep(1000);
  const asPopup = await browserSide(alice);
  if (asPopup.popup !== "popup.html" || asPopup.panel) throw new Error(`as popup again: ${JSON.stringify(asPopup)}`);
  log("the toolbar button opens the side panel, and the popup again");

  for (const who of people) if (who.errors.length) throw new Error(`${who.name}'s pages reported: ${who.errors.join(" | ")}`);
  console.log("TIMES", JSON.stringify(times));
  log("PASSED");
} catch (error) {
  console.error("FAILED", error);
  // What every page showed and said when it went wrong
  for (const who of people) {
    for (const page of who.context.pages()) {
      const text = await page.locator("body").innerText().catch(() => "");
      console.error("PAGE", who.name, page.url().split("/").pop(), text.replace(/\n+/g, " | ").slice(0, 400));
    }
    if (who.errors.length) console.error("ERRORS", who.name, who.errors.join(" | ").slice(0, 800));
  }
  process.exitCode = 1;
} finally {
  await stopAll();
  for (const who of people) await who.context.close().catch(() => undefined);
  if (!process.env.E2E_DIR && process.exitCode !== 1) rmSync(dir, { recursive: true, force: true });
  process.exit(process.exitCode ?? 0);
}
