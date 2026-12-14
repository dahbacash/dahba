// The "Testnet" switch of the browser extension, in a real browser with the built extension
// loaded.
//
//   DAHBA_BIN=<folder with dahbad> node ext/e2e-network.mjs
//
// The page's side of the switch is tried by `web/e2e-network.mjs`. This tries what the extension
// adds: the pick is taken by the engine's hidden page, which starts its worker again on the picked
// network and opens the wallet on it; every open screen (a tab and the popup here) loads itself
// again and shows the open wallet, and nobody is asked for the password.
//
// The extension is built as the store's file is: for the main network, with the test network's
// node beside it. That node is started here, alone on this machine. The main network's node is an
// address where nobody answers, so nothing of this reaches the real network.
// Everything it starts it stops, and its files live in $E2E_DIR (default: a new temp folder).

import { spawn, execFileSync } from "node:child_process";
import { mkdtempSync, openSync, readFileSync, rmSync, existsSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");

const bin = path.resolve(process.env.DAHBA_BIN ?? path.resolve(app, "../target/release"));
const dir = process.env.E2E_DIR ?? mkdtempSync(path.join(tmpdir(), "dahba-ext-network-"));
mkdirSync(dir, { recursive: true });
// A build of its own: `dist-ext` may be the one loaded by hand in a browser, with a real wallet in it
const extension = path.join(dir, "extension");
const PORTS = { p2p: 46811, grpc: 46810, borsh: 47810, nobody: 47819 };
const NODES = { VITE_DAHBA_NETWORK: "mainnet", VITE_DAHBA_NODE: `ws://127.0.0.1:${PORTS.nobody}`, VITE_DAHBA_TEST_NODE: `ws://127.0.0.1:${PORTS.borsh}` };
const PASSWORD = "correct horse battery";
const POPUP = { width: 380, height: 600 };

const log = (...words) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const button = (page, name) => page.getByRole("button", { name, exact: true });

async function until(what, check, timeout = 60_000) {
  const begun = Date.now();
  for (;;) {
    const value = await check();
    if (value) return value;
    if (Date.now() - begun > timeout) throw new Error(`Waited ${timeout / 1000}s for: ${what}`);
    await sleep(300);
  }
}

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

/** The words of the frame, without how far a syncing wallet is ("Syncing 43%, 2 min left") */
const frame = async (page) => (await page.locator(".status").innerText()).trim().replace(/ \d+%.*$/s, "");

/** What the engine says of its network, and the words of a screen's frame once they are `says` */
async function network(page, says) {
  await until(`the frame to say "${says}"`, async () => (await frame(page)) === says, 30_000).catch(() => undefined);
  const overview = await ask(page, "overview");
  const key = await ask(page, "mining_key");
  return { on: overview.test_network, says: await frame(page), key: key.slice(0, key.indexOf("1") + 1), address: overview.public_address.slice(0, overview.public_address.indexOf("1")) };
}

function expect(what, got, wanted) {
  const same = Object.entries(wanted).every(([name, value]) => got[name] === value);
  log(same ? "ok  " : "FAIL", what, JSON.stringify(got));
  if (!same) throw new Error(`${what}: ${JSON.stringify(got)}`);
}

/**
 * Presses the switch on one screen. The wallet stays open: every screen comes back on the other
 * network (`says` in its frame) with the wallet's Home, and none asks for the password on the way.
 */
async function switchOn(presser, screens, says) {
  const asked = [];
  const watching = setInterval(() => {
    // The screen that asks for the password, not the password boxes of Settings
    for (const screen of screens) void screen.getByText("Welcome back").count().then((there) => there > 0 && asked.push(screen.url()), () => undefined);
  }, 100);
  try {
    await presser.locator(".sidebar .nav", { hasText: "Settings" }).click();
    await presser.getByRole("switch", { name: "Testnet" }).click();
    for (const screen of screens) {
      await until(`the frame to say "${says}"`, async () => (await frame(screen).catch(() => "")) === says, 60_000);
      await button(screen, "Send").waitFor({ timeout: 60_000 });
    }
  } finally {
    clearInterval(watching);
  }
  if (asked.length) throw new Error(`the password was asked for at the switch: ${[...new Set(asked)].join(", ")}`);
}

const MAIN = { on: false, says: "Syncing", key: "dahbamine1", address: "dahba" };
const TEST = { on: true, says: "Testnet", key: "dahbaminetest1", address: "dahbatest" };

let node, context;
try {
  if (!existsSync(path.join(bin, "dahbad"))) throw new Error(`missing ${path.join(bin, "dahbad")}`);
  log("files in", dir);
  log("building the extension for the main network, with a test network's node beside it");
  execFileSync("pnpm", ["ext:build"], { cwd: app, stdio: "inherit", env: { ...process.env, ...NODES, DAHBA_EXT_OUT: extension } });
  const talksTo = /connect-src ([^;]*)/.exec(JSON.parse(readFileSync(path.join(extension, "manifest.json"), "utf8")).content_security_policy.extension_pages)?.[1];
  log("its pages may talk to:", talksTo);
  if (talksTo !== `'self' ${NODES.VITE_DAHBA_NODE} ${NODES.VITE_DAHBA_TEST_NODE} https://dex.dahba.cash https://diagnostics.dahba.cash`) throw new Error("the manifest does not name the two nodes, the desk and where it reports to, and nothing else");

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

  context = await playwright.chromium.launchPersistentContext(path.join(dir, "browser"), {
    // The full browser: the headless shell runs no extensions
    channel: "chromium",
    headless: true,
    viewport: { width: 1280, height: 800 },
    deviceScaleFactor: 2,
    args: [`--disable-extensions-except=${extension}`, `--load-extension=${extension}`],
  });
  const worker = context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker", { timeout: 20_000 }));
  const id = new URL(worker.url()).host;
  const engineThere = () => worker.evaluate(() => chrome.offscreen.hasDocument());
  const tab = await until("the wallet's tab, opened by the install", async () => context.pages().find((page) => page.url().endsWith("/tab.html")), 20_000);
  const errors = [];
  const watch = (page, label) => {
    page.on("pageerror", (error) => errors.push(`${label}: ${error}`));
  };
  watch(tab, "tab");

  // A wallet is made in the tab; the popup shows the same wallet, open already
  await button(tab, "Create a new wallet").click({ timeout: 60_000 });
  await tab.locator(".words span").first().waitFor();
  const [first, again] = await tab.locator(".secret input").all();
  await first.fill(PASSWORD);
  await again.fill(PASSWORD);
  await tab.locator(".check input").check();
  await button(tab, "Create wallet").click();
  await button(tab, "Send").waitFor({ timeout: 60_000 });
  const popup = await context.newPage();
  watch(popup, "popup");
  await popup.setViewportSize(POPUP);
  await popup.goto(`chrome-extension://${id}/popup.html`);
  await button(popup, "Send").waitFor({ timeout: 30_000 });
  // The main network's node is away: the wallet is open all the same, and so is its Settings
  expect("a new wallet is on the main network", await network(tab, MAIN.says), MAIN);

  // The switch is pressed in the tab; both screens stay open
  await switchOn(tab, [tab, popup], TEST.says);
  log("switched to the test network");
  expect("after the switch, in the tab", await network(tab, TEST.says), TEST);
  expect("and in the popup", await network(popup, TEST.says), TEST);
  if (!(await engineThere())) throw new Error("there is no engine page after the switch");
  await popup.screenshot({ path: path.join(dir, "popup-test-network.png") });
  await popup.locator(".sidebar .nav", { hasText: "Settings" }).click();
  if (!(await popup.getByRole("switch", { name: "Testnet" }).isChecked())) throw new Error("the popup's switch is off on the test network");

  // The popup is closed and opened again: the pick is the browser's, not a screen's
  await popup.close();
  const reopened = await context.newPage();
  watch(reopened, "popup again");
  await reopened.setViewportSize(POPUP);
  await reopened.goto(`chrome-extension://${id}/popup.html`);
  await button(reopened, "Send").waitFor({ timeout: 30_000 });
  expect("a popup opened later", await network(reopened, TEST.says), TEST);

  // And back, pressed in the popup
  await switchOn(reopened, [reopened, tab], MAIN.says);
  log("switched back");
  expect("back on the main network", await network(tab, MAIN.says), MAIN);
  expect("and in the popup", await network(reopened, MAIN.says), MAIN);
  if (errors.length) throw new Error(`errors on the pages:\n${errors.join("\n")}`);
  log("DONE: all passed");
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await context?.close().catch(() => undefined);
  if (node && node.exitCode === null) {
    node.kill("SIGTERM");
    const hard = setTimeout(() => node.kill("SIGKILL"), 5000);
    await new Promise((done) => node.once("exit", done));
    clearTimeout(hard);
  }
  if (!process.env.E2E_DIR && process.exitCode !== 1) rmSync(dir, { recursive: true, force: true });
  process.exit(process.exitCode ?? 0);
}
