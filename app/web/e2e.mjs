// The browser wallet, end to end, on a throwaway dev network of real nodes and real browsers.
//
//   DAHBA_BIN=<folder with dahbad and stratum-bridge> node web/e2e.mjs [chromium|webkit] [--single]
//
// It builds the page for that network, serves it with the headers a host would send, and then, as
// three people with a browser each: makes a wallet, mines to it, moves coins to public, sends
// publicly, moves back to private, sends privately, and restores the first wallet from its seed
// phrase in a fresh browser. Last, a fourth person opens the page from a host that sends none of
// its headers, where it has to run on one core. Times of the proofs and of the restore are printed
// at the end.
// `--single` forces the one-core engine where the browser could run the one that uses several.
// The stratum bridge must be built with the feature `rkstratum_cpu_miner`.
// Everything it starts it stops, and its files live in $E2E_DIR (default: a new temp folder).

import { spawn, execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, writeFileSync, rmSync, existsSync, readSync, closeSync, fstatSync } from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const require = createRequire(path.join(app, "package.json"));
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");

const browserName = process.argv.includes("webkit") ? "webkit" : "chromium";
const single = process.argv.includes("--single");
// As a full path: what is started runs in another folder
const bin = path.resolve(process.env.DAHBA_BIN ?? path.resolve(app, "../target/release"));
const dir = process.env.E2E_DIR ?? mkdtempSync(path.join(tmpdir(), "dahba-web-e2e-"));
const shots = process.env.E2E_SHOTS ?? path.join(dir, "shots");
// Two of these at once on one computer (two checkouts, each testing its own change) took each
// other's node: E2E_PORTS=<number> moves every port of this one up by that much
const MOVED = Number(process.env.E2E_PORTS ?? 0) || 0;
// Nearly every wait here is a count of blocks (a reward can be spent after some hundred), so the
// chain's pace is the test's. Its node checks no proof of work (params.json) and the miner sends a
// template every tenth of a second as it comes: ten blocks a second, as the network makes, and
// as many beside heavy builds, with no work for the computer.
const PARAMS = { skip_proof_of_work: true };
const PORTS = Object.fromEntries(Object.entries({ p2p: 46611, grpc: 46610, borsh: 47610, stratum: 45555, prom: 42114, page: 1431, plain: 1432 }).map(([name, port]) => [name, port + MOVED]));
const NODE = `ws://127.0.0.1:${PORTS.borsh}`;
const PASSWORD = "correct horse battery";
const PHONE = { width: 393, height: 852 };
const DESKTOP = { width: 1280, height: 800 };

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
  // Still running: neither ended by itself nor by a signal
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

/** The built page from a host that sends none of the headers the page asks for */
function plainHost() {
  const root = path.join(app, "dist-web");
  const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".wasm": "application/wasm", ".svg": "image/svg+xml" };
  const host = createServer((request, response) => {
    const file = path.join(root, path.normalize(new URL(request.url, "http://host").pathname));
    if (!file.startsWith(root + path.sep) || !existsSync(file)) return response.writeHead(404).end();
    response.writeHead(200, { "Content-Type": types[path.extname(file)] ?? "application/octet-stream" }).end(readFileSync(file));
  });
  return host.listen(PORTS.plain, "127.0.0.1");
}

/** A person with a browser of their own: nothing is shared with the others */
async function person(browser, name, viewport, address = `http://127.0.0.1:${PORTS.page}/web.html${single ? "?single" : ""}`) {
  const context = await browser.newContext({ viewport, deviceScaleFactor: 2 });
  // What a click on "Copy" would put on the clipboard is kept where this script can read it
  await context.addInitScript(() => {
    const keep = (text) => ((window.__copied = text), Promise.resolve());
    try {
      Object.defineProperty(navigator, "clipboard", { value: { writeText: keep }, configurable: true });
    } catch {
      navigator.clipboard.writeText = keep;
    }
  });
  const page = await context.newPage();
  const errors = [];
  page.on("console", (message) => message.type() === "error" && errors.push(message.text()));
  page.on("pageerror", (error) => errors.push(String(error)));
  await page.goto(address);
  const who = { name, page, context, errors };
  people.push(who);
  return who;
}

const button = (page, name) => page.getByRole("button", { name, exact: true });

/** Makes a new wallet and returns its seed phrase */
async function create({ page }) {
  await button(page, "Create a new wallet").click();
  await page.locator(".words span").first().waitFor();
  const words = await page.locator(".words span").allTextContents();
  const [first, again] = await page.locator('.secret input').all();
  await first.fill(PASSWORD);
  await again.fill(PASSWORD);
  await page.locator(".check input").check();
  await button(page, "Create wallet").click();
  await button(page, "Send").waitFor({ timeout: 60_000 });
  return words.join(" ");
}

async function restore({ page }, phrase) {
  await button(page, "I already have a wallet").click();
  await page.locator("textarea").fill(phrase);
  const [first, again] = await page.locator('.secret input').all();
  await first.fill(PASSWORD);
  await again.fill(PASSWORD);
  await button(page, "Restore wallet").click();
  await button(page, "Send").waitFor({ timeout: 60_000 });
}

/** The balances on Home: total, and for public and private what is there and what can be spent */
async function balances({ page }) {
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

// On a computer that is busy with other work the miner finds its blocks slowly: E2E_PATIENCE=3 waits three times as long
const PATIENCE = Number(process.env.E2E_PATIENCE ?? 1) || 1;
// E2E_NO_PLACES=1: a node that keeps no places. A seed phrase typed in anew then has nothing to
// read on from: it passes over the whole chain for its payments and takes the coins it mined
// from the node's book of block rewards, which is what a phrase does that no wallet left a place for.
const KEEPS_PLACES = !process.env.E2E_NO_PLACES;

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

async function place({ page }, name) {
  await page.locator(".sidebar .nav", { hasText: name }).click();
}

/** Locks the wallet: a row of Settings, and no button among the places */
async function lock(who) {
  if ((await who.page.locator(".sidebar .nav", { hasText: "Lock" }).count()) !== 0) throw new Error("the bar of places has a Lock");
  await place(who, "Settings");
  await who.page.locator(".item", { hasText: "Lock wallet" }).getByRole("button", { name: "Lock" }).click();
}

async function addresses(who) {
  const { page } = who;
  await place(who, "Home");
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

async function miningKey(who) {
  const { page } = who;
  await place(who, "Settings");
  await page.locator(".item", { hasText: "Mining key" }).getByRole("button", { name: "Show" }).click();
  await page.locator(".item", { hasText: "Mining key" }).locator(".copy").click();
  const key = await page.evaluate(() => window.__copied);
  await place(who, "Home");
  return key;
}

/**
 * Fills in the Send or the Move window and presses its button. Returns the seconds until it said it was done.
 * `memo`: a note to go with a payment to a private address, typed in after a press on "+ Add note".
 */
async function pay(who, { to, from, amount, both = false, memo }) {
  const { page } = who;
  await place(who, "Home");
  await button(page, to ? "Send" : "Move").click();
  const dialog = page.locator(".dialog");
  if (to) await dialog.getByPlaceholder("Address").fill(to);
  await dialog.getByPlaceholder("0").fill(String(amount));
  // Send: the Private switch. Move: the pair of directions, which starts with public to private.
  if (to) await dialog.locator(".privacy .switch").setChecked(from === "private");
  else await dialog.locator(".segments button").nth(from === "public" ? 0 : 1).click();
  if (memo) {
    await dialog.locator(".add-memo").click();
    await dialog.locator(".memo-input").fill(memo);
  }
  // The window prices itself; the fee line fills in
  await until("a price for the payment", async () => (await dialog.locator(".lines .row").first().locator("span").nth(1).textContent()).trim() !== "", 30_000);
  // `both`: more than the balance it leaves from holds, so the other one sends the rest over first.
  // The form says nothing of that: it goes by itself
  if (both) {
    const note = (await dialog.locator("form .note").textContent()).trim();
    if (note !== "") throw new Error(`the form says "${note}" of what the other balance sends over first`);
  }
  // E2E_READS=<milliseconds>: the form stands that long before the press, as it does under a
  // person who reads it. The payment is proven meanwhile, and the press then only sends it.
  const reads = Number(process.env.E2E_READS ?? 0) || 0;
  if (reads) await page.waitForTimeout(reads);
  const begun = Date.now();
  await dialog.locator("form .btn.primary").click();
  // The window says "Sending" or "Moving" from the press, while the payment is made behind it:
  // what it says next is the node having it, or the form back with why not
  await page.locator(".dialog .done h1", { hasNotText: /^(Sending|Moving)$/ }).waitFor({ timeout: 900_000 });
  log(`  ${to ? "sent" : "moved"} ${amount} from ${from}: with the node ${((Date.now() - begun) / 1000).toFixed(1)}s after the press${reads ? `, the form read for ${reads / 1000}s first` : ""}`);
  // The node has it: the window says "On its way" until a block has it, then Sent or Moved
  await page.locator(".dialog h1", { hasText: to ? "Sent" : "Moved" }).waitFor({ timeout: 120_000 });
  if (!(await page.locator(".dialog .tick:not(.coming)").isVisible())) throw new Error("done without its tick");
  const seconds = (Date.now() - begun) / 1000;
  await button(page, "Done").click();
  return seconds;
}

async function activity(who) {
  const { page } = who;
  await place(who, "Transactions");
  const rows = await page.locator(".table .tr").evaluateAll((all) =>
    all.map((row) => ({ what: row.querySelector(".what")?.textContent, amount: row.querySelector(".amt")?.textContent, memo: row.querySelector(".memo-said")?.textContent })),
  );
  await place(who, "Home");
  return rows;
}

async function shot(who, label) {
  const { page, name, errors } = who;
  mkdirSync(shots, { recursive: true });
  const file = path.join(shots, `${browserName}-${name}-${label}.png`);
  // WebKit's picture-taking puts a style sheet of its own into the page, which the page's policy
  // refuses, and says so on the console. That one line, said while a picture is taken, is the
  // test's own doing and not the wallet's.
  const before = errors.length;
  await page.screenshot({ path: file, caret: "initial" });
  await sleep(100);
  const during = errors.splice(before);
  errors.push(...during.filter((line) => !line.startsWith("Refused to apply a stylesheet")));
  log("screenshot", file);
}

let browser, server, plain;
try {
  for (const file of ["dahbad", "stratum-bridge"]) if (!existsSync(path.join(bin, file))) throw new Error(`missing ${path.join(bin, file)}`);
  log("files in", dir);

  log("building the page for the dev network");
  execFileSync("pnpm", ["web:build"], { cwd: app, stdio: "inherit", env: { ...process.env, VITE_DAHBA_NETWORK: "devnet", VITE_DAHBA_NODE: NODE } });

  writeFileSync(path.join(dir, "params.json"), JSON.stringify(PARAMS));
  start("node", path.join(bin, "dahbad"), [
    "--devnet", "--utxoindex", "--enable-unsynced-mining", "--nodnsseed", "--disable-upnp", "--yes", "--nologfiles", "--ram-scale=0.3",
    `--override-params-file=${path.join(dir, "params.json")}`,
    "--appdir", path.join(dir, "node"), `--listen=127.0.0.1:${PORTS.p2p}`, `--rpclisten=127.0.0.1:${PORTS.grpc}`, `--rpclisten-borsh=127.0.0.1:${PORTS.borsh}`,
    // The node's log says what wallets ask of its book of block rewards
    "--loglevel=info,kaspa_consensus::consensus::wallet_tree=debug",
    ...(KEEPS_PLACES ? ["--walletplaces"] : []),
  ]);
  await sleep(5000);
  // Beside the node, as on the servers: the program that leaves the chain's places, which the
  // wallets made after the first blocks begin at (Carol's and Bob's). Without it they pass over
  // the chain of before, which is what the extension's test runs.
  const places = path.join(dir, "node", "dahba-devnet", "wallet-places", "chain");
  const placer = KEEPS_PLACES ? path.join(bin, "dahba-placer") : "";
  // PLACER_STALE: a node with no peers does not call itself level with its network, and this one is alone
  if (existsSync(placer)) start("placer", "env", [`PLACER_NODE=${NODE}`, "PLACER_NETWORK=devnet", `PLACER_DIR=${places}`, "PLACER_STALE=1", placer]);

  process.env.VITE_DAHBA_NETWORK = "devnet";
  process.env.VITE_DAHBA_NODE = NODE;
  const { preview } = await import(require.resolve("vite"));
  server = await preview({ root: app, configFile: path.join(app, "vite.web.config.ts"), preview: { port: PORTS.page, strictPort: true, host: "127.0.0.1" } });

  browser = await playwright[browserName].launch(browserName === "webkit" && process.env.WEBKIT ? { executablePath: process.env.WEBKIT } : {});
  log(browserName, browser.version());

  // Alice makes a wallet on a phone
  const alice = await person(browser, "alice", PHONE);
  await shot(alice, "1-welcome");
  await button(alice.page, "Create a new wallet").waitFor({ timeout: 60_000 });
  await alice.page.waitForFunction(() => document.documentElement.dataset.engine, null, { timeout: 60_000 });
  times.engine = await alice.page.evaluate(() => ({ engine: document.documentElement.dataset.engine, isolated: self.crossOriginIsolated, cores: navigator.hardwareConcurrency }));
  log("engine", times.engine);
  if (times.engine.engine !== (single ? "single" : "threads")) throw new Error(`the ${times.engine.engine} engine runs`);
  const phrase = await create(alice);
  log("alice has a wallet");
  const aliceKey = await miningKey(alice);
  if (!aliceKey?.startsWith("dahbaminedev1")) throw new Error(`not a mining key: ${aliceKey}`);

  // Blocks are mined to it: every reward is a private coin of hers
  bridge(aliceKey);
  await until("alice's first spendable reward", async () => (await balances(alice)).private.spendable > 0, 240_000);
  log("alice was paid", (await balances(alice)).private);
  await shot(alice, "2-home-mined");

  // Carol's wallet takes the mining over, so that Alice's balance holds still and blocks keep coming.
  // Hers begins at the chain's place, as Bob's will: the node has one to hand out by now.
  if (existsSync(placer)) {
    await until("the chain's first place", async () => existsSync(places) && readdirSync(places).some((file) => !file.endsWith(".part")), 120_000);
    log("the chain's places:", readdirSync(places).length);
  }
  const carol = await person(browser, "carol", DESKTOP);
  await create(carol);
  const carolKey = await miningKey(carol);
  await stop("bridge");
  bridge(carolKey);

  // Bob, on a desktop, gives Alice his two addresses
  const bob = await person(browser, "bob", DESKTOP);
  await create(bob);
  const bobAt = await addresses(bob);
  if (!bobAt.publicAddress.startsWith("dahbadev1q") || !bobAt.privateAddress.startsWith("dahbadev1z")) throw new Error(`addresses: ${JSON.stringify(bobAt)}`);

  // Private to public: the first proof, which also builds the proving key
  // The blocks found for Alice before the miner changed hands pay her in the blocks after them,
  // which Carol's miner makes. What she had is taken once no reward has come for a while (a
  // hundred blocks), or the rewards that come after would count as money from nowhere. (Her total
  // goes down a little now and then where combining by itself was switched on: it pays fees.)
  let most = { total: -1, at: Date.now() };
  await until("alice's last rewards", async () => {
    const now = await balances(alice);
    if (now.total > most.total) most = { total: now.total, at: Date.now() };
    return now.private.spendable >= 1001 && Date.now() - most.at > 10_000;
  });
  const before = await balances(alice);
  times.firstProof = await pay(alice, { from: "private", amount: 1000 });
  log(`moved 1000 to public in ${times.firstProof.toFixed(1)}s (with the proving key)`);
  await until("the moved coins to arrive", async () => (await balances(alice)).public.spendable === 1000);
  await shot(alice, "3-home-after-move");

  // A public payment to Bob
  times.publicSend = await pay(alice, { to: bobAt.publicAddress, from: "public", amount: 100 });
  await until("bob's public payment", async () => (await balances(bob)).public.all === 100);
  log(`sent 100 publicly in ${times.publicSend.toFixed(1)}s`);

  // Public to private, then a private payment to Bob: two more proofs, the key already built
  await until("alice's change", async () => (await balances(alice)).public.spendable > 800);
  times.shield = await pay(alice, { from: "public", amount: 200 });
  log(`moved 200 to private in ${times.shield.toFixed(1)}s`);
  await until("alice's private coins to be spendable again", async () => {
    const now = await balances(alice);
    return now.private.all === now.private.spendable && now.public.all < 800;
  });
  // With a note, which the two sides of the payment read in their Transactions
  const note = "for the pizza on friday";
  times.privateSend = await pay(alice, { to: bobAt.privateAddress, from: "private", amount: 50, memo: note });
  log(`sent 50 privately with a note in ${times.privateSend.toFixed(1)}s`);
  await until("bob's private payment", async () => (await balances(bob)).private.all === 50);
  await shot(bob, "4-bob-home");
  const bobSaw = await activity(bob);
  if (!bobSaw.some((row) => row.what === "Received privately") || !bobSaw.some((row) => row.what === "Received")) throw new Error(`bob's activity: ${JSON.stringify(bobSaw)}`);
  if (!bobSaw.some((row) => row.what === "Received privately" && row.memo === note)) throw new Error(`bob's activity without the note: ${JSON.stringify(bobSaw)}`);
  const aliceSaw = await activity(alice);
  if (!aliceSaw.some((row) => row.what === "Sent privately" && row.memo === note)) throw new Error(`alice's activity without the note: ${JSON.stringify(aliceSaw)}`);
  if (bobSaw.concat(aliceSaw).some((row) => row.memo && row.memo !== note)) throw new Error("a note on a payment that had none");

  // Alice's balances add up: what she had, less what she sent and the fees
  await until("alice's last change", async () => {
    const now = await balances(alice);
    return now.private.all === now.private.spendable && now.public.all === now.public.spendable;
  });
  const after = await balances(alice);
  const spent = before.total - after.total;
  // 150 sent and the fees of four payments (and room for the fees of combining, about half a
  // coin each, were it switched on)
  if (!(spent >= 150 && spent < (single ? 151 : 160))) throw new Error(`alice had ${before.total}, has ${after.total}`);
  log("alice", after);

  // A payment for more than the balance it leaves from holds: the wallet shows one balance, and
  // the other side sends over what is missing first. Publicly, with private coins helping ...
  const bobHad = await balances(bob);
  const openly = Math.floor(after.public.spendable) + 20;
  if (!(after.private.spendable > 25)) throw new Error(`alice's private balance is too small to help: ${after.private.spendable}`);
  times.bothPublic = await pay(alice, { to: bobAt.publicAddress, from: "public", amount: openly, both: true });
  await until("bob's payment out of both balances", async () => (await balances(bob)).public.all === bobHad.public.all + openly);
  log(`sent ${openly} publicly out of both balances in ${times.bothPublic.toFixed(1)}s`);
  await until("alice's change", async () => {
    const now = await balances(alice);
    return now.private.all === now.private.spendable && now.public.all === now.public.spendable && now.public.all > 0.5;
  });
  const emptied = await balances(alice);
  // (Where her wallet combines its pieces by itself it pays for that too, about half a coin each time)
  const combining = single ? 0 : 5;
  const cost = after.total - emptied.total - openly;
  if (!(cost > 0 && cost < 1 + combining)) throw new Error(`alice had ${after.total}, sent ${openly}, has ${emptied.total}`);
  log("alice, after the payment out of both balances", emptied);
  // ... and privately, the other way around: Bob's private balance holds 50 of the 60 he sends,
  // and his public coins bring the rest
  const aliceAt = await addresses(alice);
  const bobHas = await balances(bob);
  if (!(bobHas.private.spendable === 50 && bobHas.public.spendable > 20)) throw new Error(`bob before his payment: ${JSON.stringify(bobHas)}`);
  times.bothPrivate = await pay(bob, { to: aliceAt.privateAddress, from: "private", amount: 60, both: true });
  // The 60 come whole. Alice's wallet may combine its pieces meanwhile, which takes its fee off what she has.
  await until("alice's private payment out of both of bob's balances", async () => {
    const came = (await balances(alice)).private.all - emptied.private.all;
    return came < 60 + 1e-4 && came > 60 - 1e-4 - combining;
  }).catch(async (error) => {
    // What each of them holds when it did not come, to the last digit
    log("alice has", await balances(alice), "bob has", await balances(bob));
    throw error;
  });
  log(`sent 60 privately out of both balances in ${times.bothPrivate.toFixed(1)}s`);
  await until("bob's change", async () => {
    const now = await balances(bob);
    return now.private.all === now.private.spendable && now.public.all === now.public.spendable;
  });
  const bobLeft = await balances(bob);
  const bobPaid = bobHas.total - bobLeft.total - 60;
  if (!(bobPaid > 0 && bobPaid < 1 && bobLeft.private.all < 2)) throw new Error(`bob had ${JSON.stringify(bobHas)}, sent 60, has ${JSON.stringify(bobLeft)}`);
  log("bob, after his payment out of both balances", bobLeft);
  await place(alice, "Transactions");
  await shot(alice, "5-transactions");
  await place(alice, "Settings");
  await shot(alice, "6-settings");
  await place(alice, "Home");

  // Her seed phrase in a fresh browser finds the same coins
  const again = await person(browser, "alice-restored", DESKTOP);
  const restoreBegun = Date.now();
  await restore(again, phrase);
  await until("the restored wallet to read the chain", async () => (await balances(again)).total === (await balances(alice)).total && (await again.page.locator(".status").textContent()).trim() !== "Syncing", 600_000);
  times.restore = (Date.now() - restoreBegun) / 1000;
  // The coins she mined are ready to pay with there too: the node gave the tree around each
  await until("the restored wallet's mined coins to be ready to pay with", async () => (await balances(again)).private.spendable === (await balances(alice)).private.spendable, 120_000);
  times.restoreReady = (Date.now() - restoreBegun) / 1000;
  times.places = KEEPS_PLACES;
  // With no place to read on from, the coins came out of the node's book: their addresses, and
  // the tree around each. Reading every block would have found them too, and takes hours on a long chain.
  // The coins came out of the node's book: their addresses, and the tree around each. Reading
  // every block would have found them too, and takes hours on a long chain. (The chain here is
  // too short for the wallet to look for a place.)
  const said = (what) => readFileSync(path.join(dir, "node.log"), "utf8").split(`Block rewards for wallets: ${what}`).length - 1;
  times.book = { addresses: said("asked for addresses"), lines: said("asked for lines"), nodes: said("asked for nodes"), notTold: said("not told") };
  if (!times.book.addresses || !times.book.nodes) throw new Error(`the restored wallet did not take its mined coins from the node's book: ${JSON.stringify(times.book)}`);
  // How long the chain it read was: the node says how many blocks it took in, a few to a line
  times.blocks = [...readFileSync(path.join(dir, "node.log"), "utf8").matchAll(/Accepted (\d+) blocks?/g)].reduce((sum, [, count]) => sum + Number(count), 0);
  // E2E_RESTORES=<n>: the phrase is restored that many more times, each in a browser of its own,
  // and what its screen showed when is printed. A look at where a slow restore spends its time.
  for (let k = 0; k < (Number(process.env.E2E_RESTORES ?? 0) || 0); k++) {
    const one = await person(browser, `alice-restored-${k}`, DESKTOP);
    const want = await balances(alice);
    const begun = Date.now();
    const since = () => (Date.now() - begun) / 1000;
    await restore(one, phrase);
    const home = since();
    const seen = [];
    let [last, done] = ["", null];
    while (since() < 40) {
      const now = await balances(one);
      const status = (await one.page.locator(".status").textContent()).trim();
      const line = `${status} | total ${now.total === want.total ? "there" : now.total} | to pay with ${now.private.spendable === want.private.spendable ? "there" : now.private.spendable}`;
      if (line !== last) seen.push(`${since().toFixed(2)}s ${(last = line)}`);
      if (now.total === want.total && now.private.spendable === want.private.spendable && status !== "Syncing") done ??= since();
      if (done !== null && since() - done > 1.5) break;
      await sleep(100);
    }
    log(`restore ${k}: Home after ${home.toFixed(2)}s, all there after ${done === null ? "more than 40" : done.toFixed(2)}s`, seen);
    await one.context.close();
  }
  await shot(again, "7-restored");
  const restored = await balances(again);
  log("restored", restored, `in ${times.restore.toFixed(1)}s`);
  // The note on the payment to Bob: read with the rest where the wallet read its block, fetched
  // after where it passed over it
  await until("the restored wallet to read the note it sent", async () => (await activity(again)).some((row) => row.what === "Sent privately" && row.memo === note));

  // A locked wallet opens with its password, and with nothing else
  await lock(again);
  await again.page.locator(".secret input").fill("not the password");
  await button(again.page, "Unlock").click();
  await again.page.getByText("Wrong password.").waitFor();
  await again.page.locator(".secret input").fill(PASSWORD);
  await button(again.page, "Unlock").click();
  await button(again.page, "Send").waitFor({ timeout: 60_000 });

  // A password that was forgotten. Going back from the steps leaves the wallet as it was ...
  await lock(again);
  await button(again.page, "Forgot password?").click();
  await button(again.page, "Restore with seed phrase").click();
  await again.page.locator("textarea").fill(phrase);
  await button(again.page, "Back").click();
  await button(again.page, "Back").click();
  await again.page.locator(".secret input").fill(PASSWORD);
  await button(again.page, "Unlock").click();
  await button(again.page, "Send").waitFor({ timeout: 60_000 });
  // ... and the seed phrase under a new password takes its place, once the box says so
  const NEW_PASSWORD = "another password";
  await lock(again);
  await button(again.page, "Forgot password?").click();
  await shot(again, "7b-forgot");
  await button(again.page, "Restore with seed phrase").click();
  await again.page.locator("textarea").fill(phrase);
  for (const field of await again.page.locator(".secret input").all()) await field.fill(NEW_PASSWORD);
  await button(again.page, "Restore wallet").click();
  await again.page.locator(".check.missed").waitFor();
  await again.page.locator(".check input").check();
  await shot(again, "7c-forgot-restore");
  await button(again.page, "Restore wallet").click();
  await button(again.page, "Send").waitFor({ timeout: 60_000 });
  await until("the wallet that replaced the locked one to read the chain", async () => (await balances(again)).total === (await balances(alice)).total && (await again.page.locator(".status").textContent()).trim() !== "Syncing", 600_000);
  // The password of before opens nothing now, and a refresh keeps the new wallet open
  await lock(again);
  await again.page.locator(".secret input").fill(PASSWORD);
  await button(again.page, "Unlock").click();
  await again.page.getByText("Wrong password.").waitFor();
  await again.page.locator(".secret input").fill(NEW_PASSWORD);
  await button(again.page, "Unlock").click();
  await button(again.page, "Send").waitFor({ timeout: 60_000 });
  log("a forgotten password: the seed phrase under a new one brought the coins back");

  // Two tabs of one wallet: one engine runs, in the tab that is looked at (web/tabs.ts)
  {
    const { page: first, context } = again;
    const tabSays = (page) => page.evaluate(() => document.documentElement.dataset.tab).catch(() => "");
    const elsewhere = (page) => page.getByText("Dahba is open in another tab").waitFor({ timeout: 60_000 });
    const runs = async (page, timeout = 60_000) => {
      await until("the tab to run the wallet", async () => (await tabSays(page)) === "here", timeout);
      await button(page, "Send").waitFor({ timeout: 60_000 });
    };
    const engines = () => [first, second].filter((page) => page.workers().some((worker) => /\/worker-/.test(worker.url()))).length;
    const before = await balances(again);
    const second = await context.newPage();
    second.on("console", (message) => message.type() === "error" && again.errors.push(`second tab: ${message.text()}`));
    second.on("pageerror", (error) => again.errors.push(`second tab: ${error}`));
    await second.goto(first.url());
    // The second tab has the wallet, open, with no password asked; the first says where it is
    await runs(second);
    await elsewhere(first);
    await until("the second tab to show the same balances", async () => (await balances({ page: second })).total === before.total);
    await until("the first tab's engine to have stopped", async () => engines() === 1, 30_000);
    await shot(again, "7d-open-in-another-tab");
    // "Use here" brings it back
    await button(first, "Use here").click();
    await runs(first);
    await elsewhere(second);
    await until("the first tab to show the balances again", async () => (await balances(again)).private.spendable === before.private.spendable && (await first.locator(".status").textContent()).trim() !== "Syncing");
    // A payment under way is finished before the wallet moves: it is sent from the first tab,
    // and the second is come back to before the first has said it is done
    await button(first, "Send").click();
    const dialog = first.locator(".dialog");
    await dialog.getByPlaceholder("Address").fill(bobAt.privateAddress);
    await dialog.getByPlaceholder("0").fill("5");
    await dialog.locator(".privacy .switch").setChecked(true);
    await until("a price for the payment", async () => (await dialog.locator(".lines .row").first().locator("span").nth(1).textContent()).trim() !== "", 30_000);
    const bobHad = (await balances(bob)).private.all;
    await dialog.locator("form .btn.primary").click();
    await button(second, "Use here").click();
    await runs(second, 900_000);
    await elsewhere(first);
    await until("the payment made in the first tab to arrive", async () => (await balances(bob)).private.all === bobHad + 5);
    await until("the second tab to show what is left", async () => (await balances({ page: second })).total < before.total - 5 + 0.001 && (await balances({ page: second })).total > before.total - 6);
    await until("one engine", async () => engines() === 1, 30_000);
    // A tab opened behind the one in front (a link opened in the background) leaves it alone
    const behind = await context.newPage();
    await behind.addInitScript(() => Object.defineProperty(Document.prototype, "visibilityState", { get: () => "hidden" }));
    await behind.goto(first.url());
    await elsewhere(behind);
    await sleep(1500);
    if ((await tabSays(second)) !== "here") throw new Error("a tab opened behind took the wallet from the one in front");
    await behind.close();
    // The tab that has it is closed: the other takes it when it is come back to, and it is open
    await second.close();
    await first.evaluate(() => window.dispatchEvent(new Event("focus")));
    await runs(first);
    log("two tabs: one engine at a time, the wallet goes to the tab that is looked at, a payment under way is finished first");
  }

  // A host that sends none of the page's headers, which is also what a browser that will not
  // isolate a page amounts to (an app's built-in one, on some phones): the page runs on one core,
  // and a wallet is made and reads the chain
  plain = plainHost();
  const dave = await person(browser, "dave", PHONE, `http://127.0.0.1:${PORTS.plain}/web.html`);
  await button(dave.page, "Create a new wallet").waitFor({ timeout: 60_000 });
  // The first screen stands before the engine has arrived: which engine it is, is known once it has
  await dave.page.waitForFunction(() => document.documentElement.dataset.engine, null, { timeout: 60_000 });
  const without = await dave.page.evaluate(() => ({ engine: document.documentElement.dataset.engine, isolated: self.crossOriginIsolated }));
  if (without.engine !== "single" || without.isolated) throw new Error(`without the headers: ${JSON.stringify(without)}`);
  await create(dave);
  await until("dave's wallet to read the chain", async () => (await dave.page.locator(".status").textContent()).trim() !== "Syncing");
  await shot(dave, "8-without-headers");
  log("a page served without its headers runs on one core", without);

  for (const who of [alice, bob, carol, again, dave]) if (who.errors.length) throw new Error(`${who.name}'s page reported: ${who.errors.join(" | ")}`);
  console.log("TIMES", JSON.stringify(times));
  log("PASSED");
} catch (error) {
  console.error("FAILED", error);
  // What every page showed and said when it went wrong
  for (const context of browser?.contexts() ?? []) {
    for (const page of context.pages()) {
      const text = await page.locator("body").innerText().catch(() => "");
      console.error("PAGE", text.replace(/\n+/g, " | ").slice(0, 500));
    }
  }
  for (const who of people) if (who.errors.length) console.error("ERRORS", who.name, who.errors.join(" | ").slice(0, 800));
  process.exitCode = 1;
} finally {
  await stopAll();
  await browser?.close().catch(() => undefined);
  // The page servers are closed with their connections, or they wait for the browser's kept ones
  plain?.closeAllConnections?.();
  plain?.close();
  server?.httpServer.closeAllConnections?.();
  await Promise.race([new Promise((done) => (server ? server.httpServer.close(done) : done())), sleep(3000)]);
  if (!process.env.E2E_DIR && process.exitCode !== 1) rmSync(dir, { recursive: true, force: true });
  process.exit(process.exitCode ?? 0);
}
