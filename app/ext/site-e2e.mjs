// A website and the wallet, end to end, in a real browser with the built extension loaded: the
// page finds the wallet, gets nothing before the person says yes, Connect / Cancel / closing the
// window, a locked wallet, staying connected over a reload, and Disconnect from both sides.
//
//   VITE_DAHBA_NETWORK=mainnet VITE_DAHBA_NODE=wss://<node> VITE_DAHBA_SITES="http://127.0.0.1/*" \
//     DAHBA_EXT_OUT=<folder> pnpm ext:build
//   node ext/site-e2e.mjs <folder> [folder for pictures]
//
// The build must name http://127.0.0.1/* as a site: the page this serves stands in for the
// launchpad. It makes a new, empty wallet and needs the node only to be reachable.
import { createRequire } from "node:module";
import http from "node:http";
import { readFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const [extension, shots] = process.argv.slice(2);
const here = path.dirname(fileURLToPath(import.meta.url));
const PAGE = `<!doctype html><meta charset="utf-8"><title>A site</title><button id="wallet">Connect wallet</button>
<script src="/site-client.js"></script><script>
const b = document.getElementById("wallet");
const show = (now) => (b.innerHTML = now && now.address ? "<span>" + now.address + "</span>" : "Connect wallet");
b.onclick = () => Dahba.connect().then(show, () => undefined);
Dahba.available().then((there) => there && Dahba.account().then(show, () => undefined));
</script>`;
const PASSWORD = "correct horse battery";
const log = (...words) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);
const server = http.createServer((request, response) => {
  const name = new URL(request.url, "http://x").pathname;
  if (name === "/site-client.js") return response.writeHead(200, { "content-type": "text/javascript" }).end(readFileSync(path.join(here, "site-client.js")));
  if (name === "/" || name === "/index.html") return response.writeHead(200, { "content-type": "text/html" }).end(PAGE);
  response.writeHead(404).end();
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
const SITE = `http://127.0.0.1:${server.address().port}`;
const dir = mkdtempSync(path.join(tmpdir(), "dahba-connect-"));
const failures = [];
const check = (what, ok) => (ok ? log("ok:", what) : (failures.push(what), log("FAILED:", what)));
const button = (page, name) => page.getByRole("button", { name, exact: true });
let context;
try {
  context = await playwright.chromium.launchPersistentContext(path.join(dir, "browser"), {
    channel: "chromium", headless: true, viewport: { width: 1320, height: 860 },
    args: [`--disable-extensions-except=${extension}`, `--load-extension=${extension}`],
  });
  const errors = [];
  context.on("page", (page) => page.on("pageerror", (error) => errors.push(`${page.url()}: ${error}`)));
  const worker = context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker", { timeout: 20_000 }));
  const id = new URL(worker.url()).host;
  let tab;
  for (let i = 0; i < 100 && !tab; i++) { tab = context.pages().find((page) => page.url().endsWith("/tab.html")); if (!tab) await new Promise((r) => setTimeout(r, 200)); }
  check("the wallet opens in a tab at install", !!tab);

  // A page of the site before there is a wallet: the wallet is found, nothing is connected
  const page = await context.newPage();
  await page.goto(`${SITE}/index.html`);
  check("the page finds the wallet", await page.evaluate(() => Dahba.available()));
  check("nothing is connected at first", (await page.evaluate(() => Dahba.account())) === null);
  check("the page itself has no door into the extension", await page.evaluate(() => typeof chrome === "undefined" || !chrome.runtime || !chrome.runtime.sendMessage));
  check("an unknown request is turned down", await page.evaluate(() => (Dahba.connect().catch(() => undefined), true) && new Promise((done) => { addEventListener("message", function on(e) { if (e.data?.dahba === "answer" && e.data.id === 9001) { removeEventListener("message", on); done(e.data.ok === false); } }); postMessage({ dahba: "ask", id: 9001, method: "seed_phrase" }, location.origin); })).catch(() => false));
  // That first connect() opened a window that asks (no wallet yet): it offers to make one
  let asks = await context.waitForEvent("page", { predicate: (p) => p.url().includes("/approve.html"), timeout: 15_000 }).catch(() => undefined);
  asks ??= context.pages().find((p) => p.url().includes("/approve.html"));
  check("no wallet yet: the window says so", !!asks && (await asks.getByText("No wallet yet").waitFor({ timeout: 15_000 }).then(() => true, () => false)));
  await asks?.close();
  await page.waitForTimeout(500);

  // Make a wallet in the tab
  await tab.bringToFront();
  await button(tab, "Create a new wallet").click();
  await tab.locator(".words span").first().waitFor();
  const [first, again] = await tab.locator(".secret input").all();
  await first.fill(PASSWORD); await again.fill(PASSWORD);
  await tab.locator(".check input").check();
  await button(tab, "Create wallet").click();
  await button(tab, "Send").waitFor({ timeout: 90_000 });
  log("wallet made");

  // Connect, and say no
  await page.bringToFront();
  await page.reload();
  let opened = context.waitForEvent("page", { predicate: (p) => p.url().includes("/approve.html"), timeout: 15_000 });
  await button(page, "Connect wallet").click();
  asks = await opened;
  await asks.getByRole("heading", { name: "Connect" }).waitFor({ timeout: 20_000 });
  check("the window names the site", (await asks.locator(".site").textContent()) === SITE.replace("http://", ""));
  if (shots) await asks.screenshot({ path: path.join(shots, "wallet-asks.png") });
  await button(asks, "Cancel").click();
  await page.waitForTimeout(600);
  check("Cancel: the page is not connected", (await page.evaluate(() => Dahba.account())) === null && (await button(page, "Connect wallet").isVisible()));

  // Connect, and close the window: a no
  opened = context.waitForEvent("page", { predicate: (p) => p.url().includes("/approve.html"), timeout: 15_000 });
  const closed = page.evaluate(() => Dahba.connect().then(() => "connected", (why) => why));
  asks = await opened;
  await asks.getByRole("heading", { name: "Connect" }).waitFor({ timeout: 20_000 });
  await asks.close();
  check("closing the window is a no", (await closed) === "Cancelled");

  // Connect, and say yes
  opened = context.waitForEvent("page", { predicate: (p) => p.url().includes("/approve.html"), timeout: 15_000 });
  await button(page, "Connect wallet").click();
  asks = await opened;
  await button(asks, "Connect").click();
  await page.locator("#wallet span").waitFor({ timeout: 10_000 });
  const account = await page.evaluate(() => Dahba.account());
  check("Connect: the page has the public address", typeof account?.address === "string" && account.address.startsWith("dahba"));
  log("address", account?.address);
  const ownAddress = await tab.evaluate(() => new Promise((resolve, reject) => {
    const port = chrome.runtime.connect({ name: "dahba-wallet" });
    port.onMessage.addListener((m) => { if (m.type === "ready") port.postMessage({ type: "ask", id: 1, command: "overview" }); if (m.type === "answer") { port.disconnect(); (m.ok ? resolve : reject)(m.value?.public_address); } });
  }));
  check("it is the wallet's own public address", ownAddress === account?.address);

  // It stays connected over a reload, and a second connect asks nobody
  await page.reload();
  await page.locator("#wallet span").waitFor({ timeout: 10_000 });
  check("still connected after a reload", (await page.evaluate(() => Dahba.connect()))?.address === account?.address && !context.pages().some((p) => p.url().includes("/approve.html")));

  // Settings lists the site; Disconnect ends it
  await tab.bringToFront();
  await button(tab, "Settings").click().catch(() => tab.getByText("Settings", { exact: true }).first().click());
  const row = tab.locator(".item", { hasText: SITE.replace("http://", "") });
  check("Settings lists the connected site", await row.waitFor({ timeout: 10_000 }).then(() => true, () => false));
  if (shots) await tab.screenshot({ path: path.join(shots, "wallet-settings.png") });
  await row.getByRole("button", { name: "Disconnect" }).click();
  await tab.waitForTimeout(500);
  check("Disconnect in Settings: the page is not connected", (await page.evaluate(() => Dahba.account())) === null);

  // Locked wallet: the window asks for the password first
  await tab.evaluate(() => new Promise((resolve) => {
    const port = chrome.runtime.connect({ name: "dahba-wallet" });
    port.onMessage.addListener((m) => { if (m.type === "ready") port.postMessage({ type: "ask", id: 1, command: "lock" }); if (m.type === "answer") { port.disconnect(); resolve(); } });
  }));
  await page.bringToFront();
  await page.reload();
  opened = context.waitForEvent("page", { predicate: (p) => p.url().includes("/approve.html"), timeout: 15_000 });
  await button(page, "Connect wallet").click();
  asks = await opened;
  await asks.getByRole("heading", { name: "Unlock to connect" }).waitFor({ timeout: 20_000 });
  if (shots) await asks.screenshot({ path: path.join(shots, "wallet-asks-locked.png") });
  await asks.locator("input[type=password]").fill(PASSWORD);
  await button(asks, "Unlock").click();
  await button(asks, "Connect").click({ timeout: 60_000 });
  await page.locator("#wallet span").waitFor({ timeout: 10_000 });
  check("locked wallet: unlock in the window, then connected", (await page.evaluate(() => Dahba.account()))?.address === account?.address);

  // The page's own request to end it
  await page.evaluate(() => Dahba.disconnect());
  check("the page can disconnect itself", (await page.evaluate(() => Dahba.account())) === null);
  check("no page errors", errors.length === 0);
  if (errors.length) log(errors);
} catch (error) {
  failures.push(String(error));
  log("ERROR", error);
  for (const [n, p] of (context?.pages() ?? []).entries()) {
    log("page", n, p.url(), JSON.stringify((await p.evaluate(() => document.body.innerText.slice(0, 300)).catch(() => "?"))));
    if (shots) await p.screenshot({ path: path.join(shots, `fail-${n}.png`) }).catch(() => undefined);
  }
  log("worker asking:", await context?.serviceWorkers()[0]?.evaluate(() => chrome.storage.session.get("asking")).catch((e) => String(e)));
} finally {
  await context?.close().catch(() => undefined);
  server.close();
  rmSync(dir, { recursive: true, force: true });
}
log(failures.length ? `FAILED: ${failures.length}` : "ALL PASSED");
process.exit(failures.length ? 1 : 0);
