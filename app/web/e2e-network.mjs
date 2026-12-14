// The "Testnet" switch of the browser wallet, in a real browser.
//
//   DAHBA_BIN=<folder with dahbad> node web/e2e-network.mjs
//
// It builds the page as a release is built: for the main network, with the test network's node
// beside it. The test network's node is started here, alone on this machine (it looks for no
// other). The main network's node is an address where nobody answers, so nothing of this reaches
// the real network: a wallet whose node is away still opens, and says that it is syncing.
//
// Then, as one person: makes a wallet (main network), switches to the test network in Settings,
// which starts the page again (a wallet that is kept open stays open, one that is not asks for
// the password); the wallet is the same one, on the test
// network, with that network's addresses; the pick is still there after the page is loaded
// again; and the switch leads back.
// Everything it starts it stops, and its files live in $E2E_DIR (default: a new temp folder).
//
// With E2E_TEST_NODE=wss://testnet-node.dahba.cash no node is started here: the test network's
// side is the real one, as its server answers wallets. Nothing is sent, the wallet stays empty.

import { spawn, execFileSync } from "node:child_process";
import { mkdtempSync, openSync, rmSync, existsSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const require = createRequire(path.join(app, "package.json"));
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");

const bin = path.resolve(process.env.DAHBA_BIN ?? path.resolve(app, "../target/release"));
const dir = process.env.E2E_DIR ?? mkdtempSync(path.join(tmpdir(), "dahba-web-network-"));
mkdirSync(dir, { recursive: true });
const PORTS = { p2p: 46711, grpc: 46710, borsh: 47710, nobody: 47719, page: 1433 };
const hosted = process.env.E2E_TEST_NODE;
const NODES = { VITE_DAHBA_NETWORK: "mainnet", VITE_DAHBA_NODE: `ws://127.0.0.1:${PORTS.nobody}`, VITE_DAHBA_TEST_NODE: hosted ?? `ws://127.0.0.1:${PORTS.borsh}` };
const PASSWORD = "correct horse battery";

const log = (...words) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const button = (page, name) => page.getByRole("button", { name, exact: true });
const place = (page, name) => page.locator(".sidebar .nav", { hasText: name }).click();

async function until(what, check, timeout = 60_000) {
  const begun = Date.now();
  for (;;) {
    const value = await check();
    if (value) return value;
    if (Date.now() - begun > timeout) throw new Error(`Waited ${timeout / 1000}s for: ${what}`);
    await sleep(300);
  }
}

/** The words of the frame, without how far a syncing wallet is ("Syncing 43%, 2 min left") */
const frame = async (page) => (await page.locator(".status").innerText()).trim().replace(/ \d+%.*$/s, "");

/**
 * What the wallet says of its network: the words of the frame, once they are `says` (that a
 * wallet is syncing is said after a moment, not at once), the switch, and how its mining key begins
 */
async function network(page, says) {
  await until(`the frame to say "${says}"`, async () => (await frame(page)) === says, 30_000).catch(() => undefined);
  await place(page, "Settings");
  const row = page.locator(".item", { hasText: "Mining key" });
  await row.getByRole("button", { name: "Show" }).click();
  await row.locator(".copy").click();
  const key = await page.evaluate(() => window.__copied);
  await row.getByRole("button", { name: "Hide" }).click();
  const on = await page.getByRole("switch", { name: "Testnet" }).isChecked();
  return { on, says: await frame(page), key: key.slice(0, key.indexOf("1") + 1) };
}

/** Presses the switch. The page starts again, with the same wallet. */
async function switchTo(page, on) {
  await place(page, "Settings");
  const loaded = page.waitForEvent("load");
  await page.getByRole("switch", { name: "Testnet" }).click();
  await loaded;
  await unlock(page);
  log(on ? "switched to the test network" : "switched back");
}

/**
 * The wallet's screens once the page has started again. A wallet that is kept open for a time
 * (the web wallet's way, see keep.ts) is open at once, on the network just picked; one that is
 * not asks for the password, which opens the same wallet.
 */
async function unlock(page) {
  const send = button(page, "Send");
  const password = page.locator(".secret input");
  await send.or(password).first().waitFor({ timeout: 60_000 });
  if (await password.isVisible()) {
    await password.fill(PASSWORD);
    await button(page, "Unlock").click();
  }
  await send.waitFor({ timeout: 60_000 });
}

function expect(what, got, wanted) {
  const same = Object.entries(wanted).every(([name, value]) => (value instanceof RegExp ? value.test(got[name]) : got[name] === value));
  log(same ? "ok  " : "FAIL", what, JSON.stringify(got));
  if (!same) throw new Error(`${what}: ${JSON.stringify(got)}`);
}

let node, browser, server;
try {
  if (!hosted && !existsSync(path.join(bin, "dahbad"))) throw new Error(`missing ${path.join(bin, "dahbad")}`);
  log("files in", dir);
  log("building the page for the main network, with a test network's node beside it");
  execFileSync("pnpm", ["web:build"], { cwd: app, stdio: "inherit", env: { ...process.env, ...NODES } });

  if (!hosted) {
    const out = openSync(path.join(dir, "node.log"), "a");
    node = spawn(
      "nice",
      [
        "-n", "10", path.join(bin, "dahbad"),
        "--testnet", "--netsuffix=10", "--utxoindex", "--nodnsseed", "--disable-upnp", "--nologfiles", "--ram-scale=0.3",
        "--appdir", path.join(dir, "node"), `--listen=127.0.0.1:${PORTS.p2p}`, `--rpclisten=127.0.0.1:${PORTS.grpc}`, `--rpclisten-borsh=127.0.0.1:${PORTS.borsh}`,
      ],
      { cwd: dir, stdio: ["ignore", out, out] },
    );
    await sleep(4000);
  }

  Object.assign(process.env, NODES);
  const { preview } = await import(require.resolve("vite"));
  server = await preview({ root: app, configFile: path.join(app, "vite.web.config.ts"), preview: { port: PORTS.page, strictPort: true, host: "127.0.0.1" } });

  browser = await playwright.chromium.launch();
  const context = await browser.newContext({ viewport: { width: 393, height: 852 }, deviceScaleFactor: 2 });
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
  const policy = (await (await page.goto(`http://127.0.0.1:${PORTS.page}/web.html`)).allHeaders())["content-security-policy"];
  const talksTo = /connect-src ([^;]*)/.exec(policy)?.[1];
  log("the page may talk to:", talksTo);
  if (talksTo !== `'self' ${NODES.VITE_DAHBA_NODE} ${NODES.VITE_DAHBA_TEST_NODE} https://dex.dahba.cash https://diagnostics.dahba.cash`) throw new Error("the page's policy does not name the two nodes, the desk and where it reports to, and nothing else");

  await button(page, "Create a new wallet").click({ timeout: 60_000 });
  await page.locator(".words span").first().waitFor();
  const [first, again] = await page.locator(".secret input").all();
  await first.fill(PASSWORD);
  await again.fill(PASSWORD);
  await page.locator(".check input").check();
  await button(page, "Create wallet").click();
  await button(page, "Send").waitFor({ timeout: 60_000 });
  // The main network's node is away: the wallet is open all the same, and so is its Settings
  expect("a new wallet is on the main network", await network(page, "Syncing"), { on: false, says: "Syncing", key: "dahbamine1" });

  await switchTo(page, true);
  // This node has the test network's first block and nothing to fetch: the wallet has read it all
  // (the real one has a chain to read, short while few use it)
  expect("after the switch", await network(page, "Testnet"), { on: true, says: "Testnet", key: "dahbaminetest1" });
  await page.screenshot({ path: path.join(dir, "test-network.png") });

  await page.reload();
  await unlock(page);
  expect("the page loaded again", await network(page, "Testnet"), { on: true, says: "Testnet", key: "dahbaminetest1" });

  await switchTo(page, false);
  expect("and back", await network(page, "Syncing"), { on: false, says: "Syncing", key: "dahbamine1" });
  log("DONE: all passed");
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  if (node && node.exitCode === null) {
    node.kill("SIGTERM");
    const hard = setTimeout(() => node.kill("SIGKILL"), 5000);
    await new Promise((done) => node.once("exit", done));
    clearTimeout(hard);
  }
  await browser?.close().catch(() => undefined);
  server?.httpServer.closeAllConnections?.();
  await Promise.race([new Promise((done) => (server ? server.httpServer.close(done) : done())), sleep(3000)]);
  if (!process.env.E2E_DIR && process.exitCode !== 1) rmSync(dir, { recursive: true, force: true });
  process.exit(process.exitCode ?? 0);
}
