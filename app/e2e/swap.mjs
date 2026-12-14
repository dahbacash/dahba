// A swap the pool cannot fill is refused, not made smaller.
//
//   node e2e/swap.mjs
//
// The pool gives no more dollars than were paid into it. Its price for coins past what those cost
// is a price for fewer coins than were typed: the window once showed that smaller swap as if it
// were the one asked for, and "You get" stood still while the amount grew. Now it says "Not enough
// liquidity for this swap", names what the pool holds, shows no figure of the smaller swap, and its button cannot be pressed.
//
// On the stand-in backend (`src/mock.ts`, `&pool=0.2`: twenty cents can be taken out, which cost
// about 1,600 coins) with the stand-in desk beside it, as in e2e/pressable.mjs. No node, no engine,
// some seconds. The release and the screens pack wait for it.

import { spawn } from "node:child_process";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const { createServer } = await import(path.join(app, "node_modules/vite/dist/node/index.js"));
// Its own ports: it runs beside the other checks of a release (pressable has 5450 and 5470)
const PORT = 5500 + (Number(process.env.E2E_PORTS ?? 0) || 0);
const server = await createServer({ root: app, server: { port: PORT, strictPort: true }, logLevel: "error" });
await server.listen();
const DESK = `http://127.0.0.1:${PORT + 20}`;
const desk = spawn(process.execPath, ["test/door.local.ts", String(PORT + 20)], { cwd: path.join(app, "../keeper/dollars"), stdio: ["ignore", "pipe", "ignore"] });
// The desk that answers has to be this run's own, so this waits for the line it prints once it has its port.
// Where one left over from another run holds the port, this run's ends instead, and the checks would be held
// to that one's code: said, and nothing is checked.
const deskIsUp = await new Promise((done) => {
  desk.stdout.once("data", () => done(true));
  desk.once("exit", () => done(false));
  setTimeout(() => done(false), 20_000);
});
desk.stdout.resume();
if (!deskIsUp) {
  console.log(`FAIL the stand-in desk did not take port ${PORT + 20}: another program may hold it (lsof -nP -iTCP:${PORT + 20} -sTCP:LISTEN)`);
  desk.kill();
  process.exit(1);
}
// ...and it ends with this run, however the run ends
process.on("exit", () => desk.kill());
for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(signal, () => process.exit(1));

let failed = 0;
const check = (what, ok, seen = "") => {
  if (!ok) failed += 1;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${seen === "" ? "" : `: ${seen}`}`);
};

const browser = await playwright.chromium.launch();
const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
const errors = [];
page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
try {
  await page.goto(`http://localhost:${PORT}/?password=none&network=main&dollars=250&pool=0.2&dex=${DESK}`);
  // A busy computer takes its time over the first screen: other checks and builds run beside this
  await page.locator(".page .actions.four").waitFor({ timeout: 60000 });
  await page.locator(".page .actions .btn", { hasText: "Swap" }).first().click({ timeout: 20000 });
  const open = page.locator("dialog[open]");
  const box = open.locator(".swap-box input");
  const button = open.locator(".foot button");
  /** The window once the price for `amount` is in: its note, what it says comes back, its lines, its button */
  const answered = () => open.locator(".swap-box output:not(.none), .foot .note:not(:empty)").first().waitFor({ timeout: 20000 }).catch(() => {});
  const priced = async (amount) => {
    await box.fill(amount);
    // The price of the amount before goes at the keystroke; this one's comes a moment after it
    await page.waitForTimeout(150);
    await answered();
    return {
      note: (await open.locator(".foot .note").innerText()).trim(),
      red: await open.locator(".foot .note.error").count(),
      gets: (await open.locator(".swap-box output").innerText()).trim(),
      lines: (await open.locator(".lines .row > :last-child").allInnerTexts()).map((one) => one.trim()),
      off: await button.isDisabled(),
    };
  };

  const fits = await priced("1000");
  check("a swap the pool can fill is priced", Number(fits.gets) > 0 && fits.note === "" && !fits.off, `${fits.gets} USDC, "${fits.note}"`);

  const short = await priced("2000");
  check("one past what the pool holds says so, in red", /^Not enough liquidity for this swap\. The pool has 0\.20 USDC, enough for [\d,.]+ DAH\.$/.test(short.note) && short.red === 1, short.note);
  check("and shows nothing of a smaller swap", short.gets === "0" && short.lines.slice(1).every((one) => one === ""), `${short.gets} | ${short.lines.join(" | ")}`);
  check("its button cannot be pressed", short.off);
  // Enter sends a form whatever its button says
  await box.press("Enter");
  await page.waitForTimeout(1500);
  check("nor does Enter swap", (await open.locator(".done").count()) === 0 && (await button.innerText()).trim() === "Swap");

  // Pressed before the price for the last keystroke is in: the press asks for it, and stops at it
  await priced("1000");
  await box.fill("2500");
  await button.click({ timeout: 10000 });
  await page.waitForTimeout(150);
  await answered();
  await page.waitForTimeout(1500);
  const fast = { done: await open.locator(".done").count(), note: (await open.locator(".foot .note").innerText()).trim() };
  check("a press that is faster than the price swaps nothing", fast.done === 0 && /^Not enough liquidity/.test(fast.note), fast.note);

  const again = await priced("1000");
  check("a smaller amount is priced again", Number(again.gets) > 0 && again.note === "" && !again.off, `${again.gets} USDC`);
  await button.click({ timeout: 10000 });
  const done = await open.locator(".done").waitFor({ timeout: 20000 }).then(() => true, () => false);
  check("and swaps", done);
  // What came, with its coin's mark, and under it what was paid for it, with its own
  const end = await open.evaluate((dialog) => ({
    got: dialog.querySelector(".done .sum")?.textContent.replace(/\s+/g, " ").trim() ?? "",
    gave: dialog.querySelector(".done .on")?.textContent.replace(/\s+/g, " ").trim() ?? "",
    marks: [...dialog.querySelectorAll(".done .sum .coin-logo, .done .on .coin-logo")].filter((mark) => mark.getBoundingClientRect().width > 0).length,
  }));
  check("its end shows what came and what it cost, each with its coin's mark", / USDC$/.test(end.got) && /^for 1,000 DAH$/.test(end.gave) && end.marks === 2, JSON.stringify(end));
  check("no error on the page", errors.length === 0, errors.join(" | "));
} catch (error) {
  check("ran to its end", false, error.message.split("\n")[0].slice(0, 200));
}
await browser.close();
desk.kill();
await server.close();
console.log(failed ? `${failed} failed` : "all passed");
process.exit(failed ? 1 : 0);
