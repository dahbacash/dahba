// What the app reports while "Share diagnostics" is on, and what it never does (`src/diagnostics.ts`).
//
//   node web/diagnostics.mjs
//
// The screens run on the stand-in backend (`src/mock.ts`) in a real browser, and report to a
// server of this script's own, which keeps every word it was sent. Checked: a payment between
// public addresses is told with its amount and receiver; one that touches the private balance is
// told without them; the seed phrase, the password and private addresses are in nothing that was
// sent; the switch in Settings stops all of it; the support code stays the same.

import { createServer as listenOn } from "node:http";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const { createServer } = await import(path.join(app, "node_modules/vite/dist/node/index.js"));
const PORT = 5410 + (Number(process.env.E2E_PORTS ?? 0) || 0);
const server = await createServer({ root: app, server: { port: PORT, strictPort: true }, logLevel: "error", define: { __WEB__: "true" } });
await server.listen();

/** Every report, as it was sent */
const posts = [];
const door = listenOn((request, answer) => {
  const allow = { "Access-Control-Allow-Origin": "*", "Access-Control-Allow-Headers": "content-type" };
  if (request.method !== "POST") return answer.writeHead(204, allow).end();
  let body = "";
  request.on("data", (piece) => (body += piece));
  request.on("end", () => {
    posts.push({ type: request.headers["content-type"], body });
    answer.writeHead(204, allow).end();
  });
});
await new Promise((ready) => door.listen(PORT + 1, "127.0.0.1", ready));

const PHRASE = "legal winner thank year wave sausage worth useful legal winner thank yellow";
const PASSWORD = "a password of mine";
const PUBLIC = "dahba1qpzry9x8gf2tvdw0s3jn54khce6mua7lpzry9x8gf2tvdw0s3jn54khce6mua7l";
const PRIVATE = "dahba1zqpzry9x8gf2tvdw0s3jn54khce6mua7lqpzry9x8gf2tvdw0s3jn54khce6mua7lqpzry9x8gf2tvdw0s3jn5";
const base = `http://localhost:${PORT}/?shell=web&wallet=none&network=main&reading=never&diagnostics=http://127.0.0.1:${PORT + 1}`;

let failed = 0;
const check = (what, ok, seen = "") => {
  if (!ok) failed += 1;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${seen === "" ? "" : `: ${seen}`}`);
};
const told = () => posts.map((post) => JSON.parse(post.body));
const rows = (list) => told().flatMap((post) => post[list] ?? []);
/** Reports wait a few seconds for others to go with them */
const sent = (page) => page.waitForTimeout(5200);

const browser = await playwright.chromium.launch();
try {
  const page = await browser.newPage({ viewport: { width: 1100, height: 800 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));

  /* -- a wallet restored -- */
  await page.goto(base);
  await page.getByRole("button", { name: /restore|seed phrase|already have/i }).first().click();
  await page.locator("textarea").fill(PHRASE);
  const passwords = page.locator(".secret input");
  await passwords.nth(0).fill(PASSWORD);
  await passwords.nth(1).fill(PASSWORD);
  await passwords.nth(1).press("Enter");
  await page.locator(".nav.active").waitFor({ timeout: 8000 });

  const pay = async (to, amount, from) => {
    await page.getByRole("button", { name: /^Send/ }).first().click();
    const window = page.locator("dialog[open]");
    await window.waitFor();
    // Send has one balance and a Private switch, which starts on: off unless the private balance is named
    await window.locator(".privacy .switch").setChecked(from === "Private");
    await window.getByPlaceholder("Address").fill(to);
    await window.getByPlaceholder("0").fill(amount);
    return window;
  };
  const go = async (window) => {
    await window.getByRole("button", { name: /^Send/ }).last().click();
    await window.getByText(/^(Sent|Sent privately|Payment sent)/).first().waitFor({ timeout: 15000 });
    await page.keyboard.press("Escape");
    await window.waitFor({ state: "detached" }).catch(() => {});
  };

  /* -- a payment between public addresses, one to a private address, one from the private balance -- */
  await go(await pay(PUBLIC, "12.5"));
  await go(await pay(PRIVATE, "7.25"));
  await go(await pay(PUBLIC, "3.75", "Private"));
  // More than the public balance holds: the private one sends the rest over first, so this one touches it too
  await go(await pay(PUBLIC, "2300.5"));
  // More than there is: the wallet refuses, in words that name the balance
  const short = await pay(PUBLIC, "99999999", "Private");
  await short.getByText(/Not enough funds/).first().waitFor({ timeout: 8000 });
  await page.keyboard.press("Escape");
  await sent(page);

  const events = rows("events");
  const kinds = events.map((row) => row.kind).join(" ");
  check("the app is told as opened, once", events.filter((row) => row.kind === "open").length === 1, kinds);
  // And how the browser runs the engine, which is what a proof's time there comes down to. The stand-in backend has none.
  const opened = events.find((row) => row.kind === "open");
  check("the opening says how the engine runs", /^engine (on several cores|on one core|not started yet), \d+ cores told$/.test(opened?.detail ?? ""), JSON.stringify(opened));
  check("a wallet restored is told as that", events.some((row) => row.kind === "wallet_restored" && row.ok === true), kinds);
  const open = events.find((row) => row.kind === "send" && row.private === false);
  check("a payment between public addresses is told with its amount, receiver and transaction", open?.amount === "12.5" && open.receiver === PUBLIC && typeof open.tx === "string" && open.tx !== "" && open.ok === true && open.ms >= 0, JSON.stringify(open));
  const hidden = events.filter((row) => row.kind === "send" && row.private === true);
  check("the three payments that touch the private balance are told", hidden.length === 3 && hidden.every((row) => row.ok === true), JSON.stringify(hidden));
  check("one of them is the payment from the public balance that took the rest from the private one", hidden.some((row) => /^takes from private too(;|$)/.test(row.detail ?? "")), hidden.map((row) => row.detail).join(" | "));
  // In a browser a private payment says how long its proofs took, which is most of what it waits for
  check(
    "a private payment says what it waited for and how fast proofs are made here, in times alone",
    hidden.every((row) => /^(from private|to a private address|takes from private too); proofs \d+, blocks \d+, key \d+, proof \d+, cores \d+( \d+)*$/.test(row.detail ?? "")),
    hidden.map((row) => row.detail).join(" | "),
  );
  check("a private payment is told without amount and receiver", hidden.every((row) => !("amount" in row) && !("receiver" in row)), JSON.stringify(hidden));
  check("a private payment is told without its transaction", hidden.every((row) => !("tx" in row)) && events.filter((row) => row.kind === "move" || row.kind === "combine").every((row) => !("tx" in row)), JSON.stringify(hidden));
  const refused = rows("errors").find((row) => /Not enough funds/.test(row.message));
  check("what the wallet refused is told as an error, without its figures", refused?.origin === "quote" && !/\d/.test(refused.message), JSON.stringify(refused));

  const everything = posts.map((post) => post.body).join("\n");
  check("no word of the seed phrase was sent", !PHRASE.split(" ").some((word) => everything.includes(word)));
  check("the password was not sent", !everything.includes(PASSWORD));
  check("no private address was sent", !/dahba[a-z]*1z/.test(everything));
  check("no transaction but the public payment's was sent", (everything.match(/\b[0-9a-f]{64}\b/gi) ?? []).every((id) => id === open?.tx), JSON.stringify(everything.match(/\b[0-9a-f]{64}\b/gi)));
  check("the private amounts were not sent", !everything.includes("7.25") && !everything.includes("3.75") && !everything.includes("2300.5") && !everything.includes("99999999"));
  check("a report is sent as plain text, so the browser asks nothing first", posts.every((post) => /^text\/plain/.test(post.type)));
  const first = told()[0];
  check("a report says the app, its version, the system, the language and the network", first.app === "web" && /^\d+\.\d+\.\d+/.test(first.version) && first.system !== "" && first.language !== "" && first.network !== "", JSON.stringify({ ...first, events: undefined, errors: undefined, mining: undefined }));
  const codes = new Set(told().map((post) => post.install));
  check("every report is under one support code", codes.size === 1 && /^[0-9A-HJKMNP-TV-Z]{10}$/.test(first.install), [...codes].join(" "));

  /* -- Settings: the code, and the switch -- */
  await page.locator(".nav", { hasText: "Settings" }).first().click();
  const line = page.locator(".item", { hasText: "Share diagnostics" });
  const shown = (await line.locator(".support-code").innerText()).trim();
  check("Settings show the support code the reports are under", shown.replace("-", "") === first.install, shown);
  const flip = line.getByRole("switch");
  check("the switch is on at first", await flip.isChecked());
  await flip.click();
  check("switched off, the code is not shown", (await line.locator(".support-code").count()) === 0);
  const before = posts.length;
  await page.locator(".nav", { hasText: /Home|Wallet/ }).first().click();
  await go(await pay(PUBLIC, "1.5"));
  await sent(page);
  check("switched off, nothing is sent", posts.length === before, `${posts.length - before} more`);
  // The same browser, with the stand-in's wallet already there and locked
  await page.goto(base.replace("&wallet=none", ""));
  await page.locator("input[type=password]").first().fill("password");
  await page.keyboard.press("Enter");
  await page.locator(".nav.active").waitFor();
  await sent(page);
  check("it stays off when the page is loaded again", posts.length === before, `${posts.length - before} more`);
  await page.locator(".nav", { hasText: "Settings" }).first().click();
  check("and the switch still reads off", !(await line.getByRole("switch").isChecked()));
  await line.getByRole("switch").click();
  check("switched on again, the code is the same", (await line.locator(".support-code").innerText()).trim() === shown);
  await page.locator(".nav", { hasText: /Home|Wallet/ }).first().click();
  await go(await pay(PUBLIC, "2.5"));
  await sent(page);
  check("and reports go out again", rows("events").some((row) => row.kind === "send" && row.amount === "2.5"));
  check("the screens threw no error", errors.length === 0, errors.join(" | "));

  /* -- a browser a test drives, with no place named: nothing is sent -- */
  const quiet = await browser.newPage();
  const asked = [];
  quiet.on("request", (request) => /diagnostics\.dahba\.cash/.test(request.url()) && asked.push(request.url()));
  await quiet.goto(`http://localhost:${PORT}/?shell=web&network=main`);
  await quiet.waitForTimeout(5000);
  check("the screens run for development report nowhere by themselves", asked.length === 0);
} finally {
  await browser.close();
  await server.close();
  door.close();
}
console.log(failed ? `${failed} failed` : "all passed");
process.exit(failed ? 1 : 0);
