// A website that trades through the wallet, end to end, on a throwaway dev network of real nodes,
// in real browsers with the built extension loaded.
//
//   DAHBA_BIN=<folder with dahbad and stratum-bridge> node ext/market-e2e.mjs
//
// A page that stands in for the launchpad asks the wallet, as the launchpad does (site-client.js):
// what trades, what a launch and a trade would come to, and then to launch a token with the
// creator's own first buy, to buy, to sell and to pay the fees out. Each of those opens the
// wallet's window with what it costs; the test reads the window, presses, and checks what the
// chain then says. Also: Cancel, a trade whose price ran past its limit, a page that is not
// connected, a locked wallet, and that a connected page is told when something changed. And a
// buy and a sale by someone with private coins alone: paid out of the private balance, and what
// they bring goes into it.
// The stratum bridge must be built with the feature `rkstratum_cpu_miner`.
// With `dahba-reader` built beside them, the reader follows the same network, and the test checks
// that it hands out the token, its trades, its chart and each trade on its push line as it lands.
// E2E_AFTER=<a module> names more to try while the network still runs: its default export is
// called with { alice, bob, gem, reader (its address, if it runs), check, log, shot, until }.
// Everything it starts it stops, and its files live in $E2E_DIR (default: a new temp folder).

import { spawn, execFileSync } from "node:child_process";
import http from "node:http";
import { mkdirSync, mkdtempSync, openSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const app = path.resolve(here, "..");
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");

const bin = path.resolve(process.env.DAHBA_BIN ?? path.resolve(app, "../target/release"));
const dir = process.env.E2E_DIR ?? mkdtempSync(path.join(tmpdir(), "dahba-market-e2e-"));
const shots = process.env.E2E_SHOTS ?? path.join(dir, "shots");
const extension = path.join(dir, "extension");
// Not the ports of `e2e.mjs`: both may run on one machine
const PORTS = { p2p: 46811, grpc: 46810, borsh: 47810, stratum: 45755, prom: 42314, reader: 48093 };
const READER = `http://127.0.0.1:${PORTS.reader}`;
const NODE = `ws://127.0.0.1:${PORTS.borsh}`;
const PASSWORD = "correct horse battery";

const PAGE = `<!doctype html><meta charset="utf-8"><title>A launchpad</title><p>A launchpad</p>
<script src="/site-client.js"></script><script>
window.changes = 0;
Dahba.on("changed", () => window.changes++);
// What the wallet answers, kept apart from what it refuses: a refusal is a text
window.asked = (work) => work.then((value) => ({ ok: true, value }), (why) => ({ ok: false, value: why }));
</script>`;

const started = [];
const people = [];
const failures = [];
const log = (...words) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const check = (what, ok) => (ok ? log("ok:", what) : (failures.push(what), log("FAILED:", what)));
const number = (text) => Number(String(text).replaceAll(",", ""));
/** Amounts of a token have more figures than a number holds exactly, so they are compared as counts of its smallest unit */
const units = (text) => {
  const [whole, fraction = ""] = String(text).replaceAll(",", "").split(".");
  return BigInt(whole + fraction.padEnd(8, "0"));
};

function start(name, command, args, env = {}) {
  const out = openSync(path.join(dir, `${name}.log`), "a");
  const child = spawn("nice", ["-n", "10", command, ...args], { cwd: dir, stdio: ["ignore", out, out], env: { ...process.env, ...env } });
  started.push({ name, child });
  return child;
}

async function stop(name) {
  for (const entry of started.filter((each) => each.name === name && each.child.exitCode === null && each.child.signalCode === null)) {
    entry.child.kill("SIGTERM");
    const hard = setTimeout(() => entry.child.kill("SIGKILL"), 5000);
    await new Promise((done) => entry.child.once("exit", done));
    clearTimeout(hard);
  }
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
    // Ten blocks a second with no work for the computer: the node checks none (params.json)
    "--internal-cpu-miner-template-poll-ms", "100", "--internal-cpu-miner-skip-pow",
  ]);
}

async function until(what, look, timeout = 180_000) {
  const begun = Date.now();
  for (;;) {
    const value = await look();
    if (value) return value;
    if (Date.now() - begun > timeout) throw new Error(`Waited ${timeout / 1000}s for: ${what}`);
    await sleep(500);
  }
}

/** Asks the engine a command the way a screen does */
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

/** A person with a browser of their own, the extension in it, a new wallet, and a page of the site open */
async function person(name, site) {
  const context = await playwright.chromium.launchPersistentContext(path.join(dir, `browser-${name}`), {
    channel: "chromium",
    headless: true,
    viewport: { width: 1280, height: 800 },
    deviceScaleFactor: 2,
    args: [`--disable-extensions-except=${extension}`, `--load-extension=${extension}`],
  });
  const worker = context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker", { timeout: 20_000 }));
  const who = { name, context, worker, id: new URL(worker.url()).host, errors: [] };
  people.push(who);
  context.on("page", (page) => page.on("pageerror", (error) => who.errors.push(`${page.url()}: ${error}`)));
  who.tab = await until(`${name}'s wallet tab, opened by the install`, async () => context.pages().find((page) => page.url().endsWith("/tab.html")), 20_000);
  await button(who.tab, "Create a new wallet").waitFor({ timeout: 90_000 });
  const phrase = await ask(who.tab, "new_seed_phrase", { words: 12 });
  await ask(who.tab, "create_wallet", { phrase, password: PASSWORD });
  await ask(who.tab, "set_auto_combine", { on: false });
  who.address = (await ask(who.tab, "overview")).public_address;
  who.page = await context.newPage();
  await who.page.goto(site);
  log(name, "has a wallet", who.address);
  return who;
}

const overview = (who) => ask(who.tab, "overview");
/** What the page gets when it asks the wallet: { ok, value } */
const site = (who, work, argument) => who.page.evaluate(`window.asked((${work})(${JSON.stringify(argument ?? null)}))`);

/** The page asks for something the person must allow: the wallet's window opens, and is given to `inWindow` */
async function asksPerson(who, work, argument, title, inWindow) {
  const opened = who.context.waitForEvent("page", { predicate: (page) => page.url().includes("/approve.html"), timeout: 30_000 });
  const answer = site(who, work, argument);
  const window = await opened;
  await window.getByRole("heading", { name: title, exact: true }).waitFor({ timeout: 60_000 });
  await inWindow(window);
  return answer;
}

/** The rows of the window, by name, once every figure is there */
async function rows(window) {
  await until("the window's figures", async () => (await window.locator(".asks .bar").count()) === 0 && (await window.locator(".asks .item").count()) > 0, 60_000);
  return window.evaluate(() => Object.fromEntries([...document.querySelectorAll(".asks .item")].map((row) => [row.querySelector(".name").textContent, row.querySelector("b")?.firstChild?.textContent ?? ""])));
}

async function shot(page, label) {
  mkdirSync(shots, { recursive: true });
  const file = path.join(shots, `${label}.png`);
  await page.screenshot({ path: file });
  log("screenshot", file);
}

/** What the reader answers at a path */
const reads = (pathname) => fetch(READER + pathname).then((answer) => answer.json());

/** Listens on the reader's push line: every event it says, as { event, data } */
function listen() {
  const said = [];
  const request = http.get(`${READER}/live`, (response) => {
    let kept = "";
    response.setEncoding("utf8");
    response.on("data", (chunk) => {
      kept += chunk;
      for (let end = kept.indexOf("\n\n"); end >= 0; end = kept.indexOf("\n\n")) {
        const lines = kept.slice(0, end).split("\n");
        kept = kept.slice(end + 2);
        const event = lines.find((line) => line.startsWith("event: "))?.slice(7);
        const data = lines.find((line) => line.startsWith("data: "))?.slice(6);
        if (event && data) said.push({ event, data: JSON.parse(data), at: Date.now() });
      }
    });
  });
  request.on("error", () => undefined);
  return { said, close: () => request.destroy() };
}

/** The token as the page reads it from the wallet, or nothing while the wallet has not read of it */
async function token(who, id) {
  const answer = await site(who, "() => Dahba.tokens()");
  return answer.ok ? answer.value.tokens.find((each) => each.id === id) : undefined;
}

let server;
try {
  for (const file of ["dahbad", "stratum-bridge"]) if (!existsSync(path.join(bin, file))) throw new Error(`missing ${path.join(bin, file)}`);
  log("files in", dir);

  server = http.createServer((request, response) => {
    const name = new URL(request.url, "http://x").pathname;
    if (name === "/site-client.js") return response.writeHead(200, { "content-type": "text/javascript" }).end(readFileSync(path.join(here, "site-client.js")));
    if (name === "/" || name === "/index.html") return response.writeHead(200, { "content-type": "text/html" }).end(PAGE);
    response.writeHead(404).end();
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const SITE = `http://127.0.0.1:${server.address().port}/index.html`;

  log("building the extension for the dev network");
  execFileSync("pnpm", ["ext:build"], { cwd: app, stdio: "inherit", env: { ...process.env, VITE_DAHBA_NETWORK: "devnet", VITE_DAHBA_NODE: NODE, VITE_DAHBA_SITES: "http://127.0.0.1/*", DAHBA_EXT_OUT: extension } });

  writeFileSync(path.join(dir, "params.json"), JSON.stringify({ skip_proof_of_work: true }));
  start("node", path.join(bin, "dahbad"), [
    "--devnet", "--utxoindex", "--enable-unsynced-mining", "--nodnsseed", "--disable-upnp", "--yes", "--nologfiles", "--ram-scale=0.3",
    `--override-params-file=${path.join(dir, "params.json")}`,
    "--appdir", path.join(dir, "node"), `--listen=127.0.0.1:${PORTS.p2p}`, `--rpclisten=127.0.0.1:${PORTS.grpc}`, `--rpclisten-borsh=127.0.0.1:${PORTS.borsh}`,
  ]);
  await sleep(5000);
  // The reader, if it was built: it follows the network from here on
  const reader = existsSync(path.join(bin, "dahba-reader"));
  if (reader) start("reader", path.join(bin, "dahba-reader"), [], { READER_NETWORK: "devnet", READER_NODE: NODE, READER_DIR: path.join(dir, "reader"), READER_LISTEN: `127.0.0.1:${PORTS.reader}` });
  else log("no dahba-reader beside the node: the reader is not tried");
  const line = reader && (await until("the reader's door", () => reads("/health").then((said) => said.ok && listen(), () => false), 60_000));

  // Alice will launch. Blocks are mined to her first: every reward is a private coin of hers.
  const alice = await person("alice", SITE);
  bridge(await ask(alice.tab, "mining_key"));
  await until("alice's first rewards", async () => number((await overview(alice)).private_spendable) >= 2000, 300_000);
  // Carol's wallet takes the mining over, so that blocks keep coming and Alice's balance holds still
  const carol = await person("carol", SITE);
  await stop("bridge");
  bridge(await ask(carol.tab, "mining_key"));
  await until("alice's rewards all spendable", async () => {
    const now = await overview(alice);
    return now.private === now.private_spendable;
  });
  log("alice was paid", (await overview(alice)).private);

  // A launch and a trade are public: she moves coins to her public balance, and pays Bob some
  let begun = Date.now();
  const move = { from: "private", amount: "1500" };
  await ask(alice.tab, "send", { ...move, fee: (await ask(alice.tab, "quote", move)).fee });
  await until("the moved coins", async () => number((await overview(alice)).public_spendable) >= 1500, 900_000);
  log(`alice moved 1500 to her public balance in ${((Date.now() - begun) / 1000).toFixed(0)}s`);
  const bob = await person("bob", SITE);
  const gift = { from: "public", to: bob.address, amount: "400" };
  await ask(alice.tab, "send", { ...gift, fee: (await ask(alice.tab, "quote", gift)).fee });
  await until("bob's coins", async () => number((await overview(bob)).public_spendable) === 400);
  await until("alice's change", async () => {
    const now = await overview(alice);
    return now.public === now.public_spendable;
  });

  // Before she connects, the page gets nothing
  let answer = await site(alice, "() => Dahba.tokens()");
  check("a page that is not connected reads nothing", !answer.ok && answer.value === "Connect the wallet first.");
  answer = await site(alice, "(launch) => Dahba.launch(launch)", { name: "Gem", ticker: "GEM" });
  check("a page that is not connected launches nothing", !answer.ok && answer.value === "Connect the wallet first." && !alice.context.pages().some((page) => page.url().includes("/approve.html")));
  for (const who of [alice, bob]) {
    answer = await asksPerson(who, "() => Dahba.connect()", null, "Connect", (window) => button(window, "Connect").click());
    check(`${who.name} connects the page`, answer.ok && answer.value.address === who.address);
  }
  answer = await site(alice, "() => Dahba.tokens()");
  check("this network has tokens, and none trades yet", answer.ok && answer.value.on === true && answer.value.tokens.length === 0);
  check("the page reads the network and what the wallet can trade with", answer.value.network === "Testnet" && answer.value.coins === (await overview(alice)).public_spendable);

  // What a launch would come to: read without asking her
  // The launchpad picks what the whole supply is worth at the start. Nothing but one coin goes into the market.
  const launch = { name: "Gem", ticker: "GEM", creator_fee: "2", amount: "50", market_cap: "2500" };
  const price = await site(alice, "(launch) => Dahba.launchQuote(launch)", launch);
  log("launch quote", JSON.stringify(price.value));
  check("a launch is priced without asking", price.ok && price.value.coins === "1" && Math.abs(price.value.market_cap - 2500) < 1e-6 && price.value.buy?.coins === "50" && number(price.value.total) > 52 && number(price.value.total) < 53 && !alice.context.pages().some((page) => page.url().includes("/approve.html")));
  answer = await site(alice, "(launch) => Dahba.launchQuote(launch)", { ...launch, creator_fee: "9" });
  check("a creator fee above 3% is refused", !answer.ok && answer.value === "The creator fee is 3% at most.");
  answer = await site(alice, "(launch) => Dahba.launchQuote(launch)", { name: "Gem", ticker: "GEM" });
  check("a launch that names no start is at 1,000 coins", answer.ok && answer.value.coins === "1" && Math.abs(answer.value.market_cap - 1000) < 1e-6);
  answer = await site(alice, "(launch) => Dahba.launchQuote(launch)", { ...launch, market_cap: "0.5" });
  check("a start no market can have is refused", !answer.ok && answer.value === "That is not a market cap a token can start at.");

  // Cancel in the window: nothing is launched
  answer = await asksPerson(alice, "(launch) => Dahba.launch(launch)", launch, "Launch GEM", (window) => button(window, "Cancel").click());
  check("Cancel: nothing is launched", !answer.ok && answer.value === "Cancelled");

  // The launch, with her own first buy right behind it
  const before = await overview(alice);
  begun = Date.now();
  let shown;
  answer = await asksPerson(alice, "(launch) => Dahba.launch(launch)", launch, "Launch GEM", async (window) => {
    shown = await rows(window);
    await shot(window, "1-launch");
    await button(window, "Launch").click();
  });
  log("the window showed", JSON.stringify(shown), "and the page got", JSON.stringify(answer));
  check("the window shows the launch's cost, line by line", shown?.["Kept in the market"] === "1 DAH" && shown["Starting market cap"] === "2,500 DAH" && shown["Your first buy"] === "50 DAH" && shown["Creator fee"] === "2%" && shown.Total === `${price.value.total} DAH`);
  check("its lines add up to its total", Math.abs(["Kept in the market", "Your first buy", "Refundable deposit", "Network fee"].reduce((sum, name) => sum + number((shown?.[name] ?? "0").replace(" DAH", "")), 0) - number(price.value.total)) < 1e-6);
  check("Launch: the page gets the token's id", answer.ok && /^[0-9a-f]{64}$/.test(answer.value.token));
  const gem = answer.value.token;
  const trades = [];
  check("the window closed at the press", !alice.context.pages().some((page) => page.url().includes("/approve.html")));
  const mine = await until("alice's wallet to read of her token", async () => {
    const now = await token(alice, gem);
    return now && number(now.held) > 0 && now;
  });
  log(`launched and bought in ${((Date.now() - begun) / 1000).toFixed(1)}s:`, JSON.stringify(mine));
  check("the token trades, and she holds her first buy", mine.ticker === "GEM" && mine.mine === true && mine.creator === alice.address && mine.creator_fee === 2 && mine.platform_fee === 1 && mine.held === price.value.buy.tokens);
  await until("alice's coins to settle", async () => {
    const now = await overview(alice);
    return now.public === now.public_spendable;
  });
  const paid = number(before.public) - number((await overview(alice)).public);
  check("she paid what the window said", Math.abs(paid - number(price.value.total)) < 1e-6);
  // The pages of connected sites are told at most once a second (SITES_TOLD_EVERY in engine.ts):
  // on a chain of ten blocks a second her coins can settle before that second is up
  const told = await until("her page to be told that something changed", () => alice.page.evaluate(() => window.changes > 0), 10_000).catch(() => false);
  check("her page was told that something changed", told === true);

  // Bob buys
  await until("bob's wallet to read of the token", () => token(bob, gem));
  const buy = { token: gem, side: "buy", amount: "100" };
  const buyPrice = await site(bob, "(trade) => Dahba.tradeQuote(trade)", buy);
  log("buy quote", JSON.stringify(buyPrice.value));
  // The market's fee is 3% (1% and the creator's 2%) of what buys the tokens, and the two together are what he pays
  check("a buy is priced without asking", buyPrice.ok && buyPrice.value.side === "buy" && buyPrice.value.coins === "100" && units(buyPrice.value.traded) + units(buyPrice.value.market_fee) === units("100") && Math.abs(number(buyPrice.value.market_fee) - 0.03 * number(buyPrice.value.traded)) < 1e-7);
  // A limit the price cannot meet: nothing is traded, and he is told why
  answer = await asksPerson(bob, "(trade) => Dahba.trade(trade)", { ...buy, least: "999999999" }, "Buy GEM", async (window) => {
    await rows(window);
    await button(window, "Buy").click();
  });
  check("a trade that would bring less than its limit does not go out", !answer.ok && answer.value === "The price moved past your limit. Nothing was traded.");
  const bobBefore = await overview(bob);
  answer = await asksPerson(bob, "(trade) => Dahba.trade(trade)", buy, "Buy GEM", async (window) => {
    shown = await rows(window);
    await shot(window, "2-buy");
    await button(window, "Buy").click();
  });
  log("the window showed", JSON.stringify(shown), "and the page got", JSON.stringify(answer));
  check("the window shows the buy's cost, line by line", shown?.["You get"] === `${number(buyPrice.value.tokens).toLocaleString("en-US", { maximumFractionDigits: 8 })} GEM` && shown.Buy === `${buyPrice.value.traded} DAH` && shown["Trade fee"] === `${buyPrice.value.market_fee} DAH` && shown["Refundable deposit"] === "1 DAH" && shown.Total === `${buyPrice.value.total} DAH`);
  check("Buy: the page gets what was bought", answer.ok && answer.value.tokens === buyPrice.value.tokens && answer.value.coins === "100");
  trades.push({ id: answer.value.id, side: "buy", tokens: buyPrice.value.tokens, coins: buyPrice.value.coins, at: Date.now() });
  await until("bob's tokens", async () => (await token(bob, gem))?.held === buyPrice.value.tokens);
  await until("bob's coins to settle", async () => {
    const now = await overview(bob);
    return now.public === now.public_spendable;
  });
  check("he paid what the window said", Math.abs(number(bobBefore.public) - number((await overview(bob)).public) - number(buyPrice.value.total)) < 1e-6);
  const dearer = await until("alice's page to read the new price", async () => {
    const now = await token(alice, gem);
    return now && now.price > mine.price && now;
  });
  check("the price went up for everybody", dearer.price > mine.price && dearer.market_cap > mine.market_cap);

  // Alice sells half of hers
  const half = String(Math.floor(number(mine.held) / 2));
  const sale = { token: gem, side: "sell", amount: half };
  const salePrice = await site(alice, "(trade) => Dahba.tradeQuote(trade)", sale);
  log("sale quote", JSON.stringify(salePrice.value));
  const aliceBefore = await overview(alice);
  answer = await asksPerson(alice, "(trade) => Dahba.trade(trade)", sale, "Sell GEM", async (window) => {
    shown = await rows(window);
    await shot(window, "3-sell");
    await button(window, "Sell").click();
  });
  log("the window showed", JSON.stringify(shown), "and the page got", JSON.stringify(answer));
  check("the window shows what the sale brings", shown?.["You receive"] === `${salePrice.value.total} DAH` && shown.Sale === `${salePrice.value.traded} DAH`);
  check("Sell: the page gets what was sold", answer.ok && answer.value.coins === salePrice.value.coins);
  trades.push({ id: answer.value.id, side: "sell", tokens: half, coins: salePrice.value.coins, at: Date.now() });
  await until("alice's tokens to go", async () => {
    const now = await token(alice, gem);
    return now && units(now.held) === units(mine.held) - units(half);
  });
  await until("alice's coins to settle", async () => {
    const now = await overview(alice);
    return now.public === now.public_spendable;
  });
  check("she received what the window said", Math.abs(number((await overview(alice)).public) - number(aliceBefore.public) - number(salePrice.value.total)) < 1e-6);

  // The fees the trades left in the market are paid out: anyone may ask for it, here the creator
  const owed = await site(alice, "(token) => Dahba.payoutQuote(token)", gem);
  log("payout quote", JSON.stringify(owed.value));
  check("the fees owed are split between the creator and the launchpad", owed.ok && number(owed.value.creator) > 0 && number(owed.value.platform) > 0 && Math.abs(number(owed.value.creator) - 2 * number(owed.value.platform)) < 1e-6);
  const beforePayout = await overview(alice);
  answer = await asksPerson(alice, "(token) => Dahba.payout(token)", gem, "Pay out GEM fees", async (window) => {
    shown = await rows(window);
    await shot(window, "4-payout");
    await button(window, "Pay out").click();
  });
  check("Pay out: the page gets the transaction", answer.ok && /^[0-9a-f]{64}$/.test(answer.value));
  await until("the market to owe nothing", async () => (await token(alice, gem))?.fees === "0");
  await until("alice's coins to settle", async () => {
    const now = await overview(alice);
    return now.public === now.public_spendable;
  });
  const got = number((await overview(alice)).public) - number(beforePayout.public);
  check("the creator was paid her part, less the network fee she paid", Math.abs(got - (number(owed.value.creator) - number(owed.value.network_fee))) < 1e-6);

  // The reader followed all of it with no wallet of anybody's: the token, its trades, its chart
  if (reader) {
    const paidOut = await token(alice, gem);
    const listed = await until("the reader to read of the payout", async () => {
      const said = await reads("/tokens");
      return said.tokens.length === 1 && said.tokens[0].fees === "0" && said;
    }, 60_000);
    const row = listed.tokens[0];
    log("the reader's row", JSON.stringify(row));
    check("the reader lists the token as the wallet reads it", row.id === gem && row.ticker === "GEM" && row.name === "Gem" && row.creator === alice.address && row.creator_fee === 2 && row.platform_fee === 1 && Math.abs(row.price - paidOut.price) < 1e-12 && row.coins === paidOut.coins && row.in_market === paidOut.in_market);
    const told = (await reads(`/trades?token=${gem}&most=10`)).trades;
    log("the reader's trades", JSON.stringify(told));
    // Newest first: her sale, his buy, her own first buy
    check("the reader has the three trades, newest first, and no payout among them", told.length === 3 && told[0].side === "sell" && told[1].side === "buy" && told[2].side === "buy" && told[0].id === trades[1].id && told[1].id === trades[0].id);
    // A trade's coins are what its trader paid the market or got from it, its fee in them
    check("each trade is what the wallet priced: the tokens, and the coins paid or received", units(told[0].tokens) === units(trades[1].tokens) && Math.abs(number(told[0].coins) - number(trades[1].coins)) < 1e-6 && units(told[1].tokens) === units(trades[0].tokens) && Math.abs(number(told[1].coins) - number(trades[0].coins)) < 1e-6 && units(told[2].tokens) === units(price.value.buy.tokens) && Math.abs(number(told[2].coins) - number(price.value.buy.coins)) < 1e-6);
    check("a day's figures count them", row.trades_day === 3 && Math.abs(number(row.volume_day) - told.reduce((sum, one) => sum + number(one.coins), 0)) < 1e-6 && Math.abs(row.price_day_ago - 2500 / 1e9) < 1e-12);
    const now = Math.floor(Date.now() / 1000);
    const bars = await reads(`/chart/history?symbol=${gem}&resolution=1&from=${now - 86_400}&to=${now + 60}&countback=300`);
    log("the reader's bars", JSON.stringify(bars));
    check("the chart has bars that end at the price now", bars.s === "ok" && bars.t.length >= 1 && Math.abs(bars.c.at(-1) - row.price) < 1e-12 && Math.abs(bars.v.reduce((sum, one) => sum + one, 0) - number(row.volume_day)) < 1e-6);
    const symbol = await reads(`/chart/symbols?symbol=${gem}`);
    check("the chart names the token", symbol.name === "GEM/DAH" && symbol.ticker === gem);
    const pushed = line.said.filter((one) => one.event === "trade");
    log("the push line said", line.said.map((one) => one.event).join(" "));
    check("each trade was said on the push line as it landed", pushed.length === 3 && pushed[1].data.id === trades[0].id && pushed[2].data.id === trades[1].id && line.said.some((one) => one.event === "token" && one.data.id === gem));
    for (const [n, one] of trades.entries()) log(`the reader said trade ${n + 1} ${((pushed[n + 1]?.at - one.at) / 1000).toFixed(1)}s after the wallet's window closed`);
    line.close();
  }
  // Dave has private coins and nothing else. His buy on the page is paid out of them, and what
  // it buys goes into his private balance, in one transaction: the window names the balance. The
  // first private buy of GEM opens its private side, on a coin that stays there.
  const dave = await person("dave", SITE);
  const toDave = { from: "private", to: (await overview(dave)).private_address, amount: "300" };
  await ask(alice.tab, "send", { ...toDave, fee: (await ask(alice.tab, "quote", toDave)).fee });
  await until("dave's private coins", async () => number((await overview(dave)).private_spendable) === 300, 900_000);
  answer = await asksPerson(dave, "() => Dahba.connect()", null, "Connect", (window) => button(window, "Connect").click());
  check("dave connects the page", answer.ok && answer.value.address === dave.address);
  answer = await site(dave, "() => Dahba.tokens()");
  check("the page reads his public and his private coins", answer.ok && number(answer.value.coins) === 0 && number(answer.value.private_coins) === 300);
  await until("dave's wallet to read of the token", () => token(dave, gem));
  const privateBuy = { token: gem, side: "buy", amount: "50" };
  const privateBuyPrice = await site(dave, "(trade) => Dahba.tradeQuote(trade)", privateBuy);
  log("private buy quote", JSON.stringify(privateBuyPrice.value));
  check("a buy his public balance cannot pay is private, and opens the token's private side", privateBuyPrice.ok && privateBuyPrice.value.private === true && privateBuyPrice.value.under === "1");
  let pressed = 0;
  answer = await asksPerson(dave, "(trade) => Dahba.trade(trade)", privateBuy, "Buy GEM", async (window) => {
    shown = await rows(window);
    await shot(window, "5-private-buy");
    pressed = Date.now();
    await button(window, "Buy").click();
  });
  log(`the page heard of the private buy ${((Date.now() - pressed) / 1000).toFixed(1)}s after the press; the window showed`, JSON.stringify(shown), "and the page got", JSON.stringify(answer));
  check("the window names the private balance and the opening fee", shown?.Balance === "Private" && shown["Opening fee"] === "1 DAH" && !("Refundable deposit" in shown));
  check("its lines add up to its total", Math.abs(["Buy", "Trade fee", "Opening fee", "Network fee"].reduce((sum, name) => sum + number((shown?.[name] ?? "0").replace(" DAH", "")), 0) - number(privateBuyPrice.value.total)) < 1e-6);
  check("Private buy: the page gets what was bought", answer.ok && answer.value.tokens === privateBuyPrice.value.tokens && answer.value.coins === "50");
  const daves = await until("dave's private tokens", async () => {
    const now = await token(dave, gem);
    return now?.private === privateBuyPrice.value.tokens && now;
  });
  await until("dave's coins to settle", async () => {
    const now = await overview(dave);
    return now.private === now.private_spendable;
  });
  const daveBought = await overview(dave);
  check("what he bought is private, and nothing of his is public", daves.public === "0" && number(daveBought.public) === 0);
  check("he paid what the window said, out of his private coins", Math.abs(300 - number(daveBought.private) - number(privateBuyPrice.value.total)) < 1e-6);

  // He sells it all, and the coins go into his private balance
  const privateSale = { token: gem, side: "sell", amount: privateBuyPrice.value.tokens };
  const privateSalePrice = await site(dave, "(trade) => Dahba.tradeQuote(trade)", privateSale);
  log("private sale quote", JSON.stringify(privateSalePrice.value));
  check("a sale his public part does not hold is private", privateSalePrice.ok && privateSalePrice.value.private === true && privateSalePrice.value.under === "0");
  answer = await asksPerson(dave, "(trade) => Dahba.trade(trade)", privateSale, "Sell GEM", async (window) => {
    shown = await rows(window);
    await shot(window, "6-private-sell");
    pressed = Date.now();
    await button(window, "Sell").click();
  });
  log(`the page heard of the private sale ${((Date.now() - pressed) / 1000).toFixed(1)}s after the press; the window showed`, JSON.stringify(shown), "and the page got", JSON.stringify(answer));
  check("the window names the private balance and what the sale brings", shown?.Balance === "Private" && shown["You receive"] === `${privateSalePrice.value.total} DAH`);
  check("Private sale: the page gets what was sold", answer.ok && answer.value.coins === privateSalePrice.value.coins);
  await until("dave's tokens to go", async () => number((await token(dave, gem))?.held ?? "1") === 0);
  const daveSold = await until("dave's coins to settle", async () => {
    const now = await overview(dave);
    return now.private === now.private_spendable && number(now.private) > number(daveBought.private) && now;
  });
  check("he received what the window said, privately", number(daveSold.public) === 0 && Math.abs(number(daveSold.private) - number(daveBought.private) - number(privateSalePrice.value.total)) < 1e-6);

  if (process.env.E2E_AFTER) await (await import(path.resolve(process.env.E2E_AFTER))).default({ alice, bob, gem, reader: reader ? READER : "", check, log, shot, until });

  // A locked wallet: the page reads nothing, asks her to open it, and reads again
  await ask(alice.tab, "lock");
  answer = await site(alice, "() => Dahba.tokens()");
  check("a locked wallet reads nothing to the page", !answer.ok && answer.value === "The wallet is locked.");
  answer = await asksPerson(alice, "() => Dahba.unlock()", null, "Unlock", async (window) => {
    await window.locator("input[type=password]").fill(PASSWORD);
    await button(window, "Unlock").click();
  });
  check("the page asks her to unlock, and she does", answer.ok);
  check("then it reads again", (await until("the token again", () => token(alice, gem), 60_000)).ticker === "GEM");
  answer = await site(alice, "() => Dahba.unlock()");
  check("an open wallet is not asked to unlock", answer.ok && !alice.context.pages().some((page) => page.url().includes("/approve.html")));

  for (const who of people) {
    check(`no page errors for ${who.name}`, who.errors.length === 0);
    if (who.errors.length) log(who.errors);
  }
} catch (error) {
  failures.push(String(error));
  log("ERROR", error);
  for (const who of people) {
    for (const [n, page] of who.context.pages().entries()) {
      log(who.name, "page", n, page.url(), JSON.stringify(await page.evaluate(() => document.body.innerText.slice(0, 300)).catch(() => "?")));
      mkdirSync(shots, { recursive: true });
      await page.screenshot({ path: path.join(shots, `fail-${who.name}-${n}.png`) }).catch(() => undefined);
    }
  }
} finally {
  for (const who of people) await who.context.close().catch(() => undefined);
  for (const { name } of [...started].reverse()) await stop(name);
  server?.close();
}
log(failures.length ? `FAILED: ${failures.length}` : "ALL PASSED", "- files in", dir);
process.exit(failures.length ? 1 : 0);
