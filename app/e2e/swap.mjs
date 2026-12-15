// A swap the pool cannot fill is refused, not made smaller.
//
//   node e2e/swap.mjs
//
// The pool gives no more dollars than were paid into it. Its price for coins past what those cost
// is a price for fewer coins than were typed: the window once showed that smaller swap as if it
// were the one asked for, and "You get" stood still while the amount grew. Now it says "Not enough
// liquidity for this swap", names what the pool holds, shows no figure of the smaller swap, and its button cannot be pressed.
//
// And a swap straight out of the private balance shows at once where it leaves both balances.
//
// A sale of more dollars than are public is paid by the private ones alone, where they hold all of
// it, and a buy the public coins do not hold by the private coins; what each brings goes into the
// private balance. Home shows a swap before the chain's figures have it: it once took such a sale
// out of the public dollars first and such a buy out of the public coins, and the two parts moved
// a second time when the chain's figures came.
//
// And a swap answers at the press.
//
// Out of the private balance a swap is seconds of proving in a browser, more on a phone, and the
// window once held its button down for all of them. Now it says "Swapping" at the press and can be
// closed, as Send does: the swap is made behind it, Transactions carries it by what it pays, and
// one that could not be made is told at the window to whoever is still there, and in the list
// ("Not swapped", and why) to whoever is not.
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
  const done = await open.locator(".done h1", { hasText: "Swapped" }).waitFor({ timeout: 20000 }).then(() => true, () => false);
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

// Straight out of the private balance. The chain's figures have a swap four seconds after the node
// (`land=4000`): what Home shows before that is what it shows after.
const LANDS = 4000;
for (const [what, query, dollars, turned, amount, before, after] of [
  // 10 dollars public and 40 private: a sale of 30 leaves the 10 and takes the private ones to 10.
  // What it sells for goes into the private coins.
  ["a sale of more dollars than are public", "dollars=50&private=40", true, true, "30", [10, 40], [10, 10]],
  // 150 coins public and 480 private: a buy for 300 pays them and its fee out of the private
  // coins. What it buys goes into the private dollars.
  ["a buy the public coins do not hold", "public=150&dollars=50", false, false, "300", [150, 480], [150, 179.99969]],
]) {
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  try {
    await page.goto(`http://localhost:${PORT}/?password=none&network=main&${query}&land=${LANDS}&dex=${DESK}`);
    await page.locator(".page .actions.four").waitFor({ timeout: 60000 });
    // The two parts show under the coin's line at a press: the dollars' with what they hold,
    // the coins' with their whole figure for whoever reads the screen from outside. Both lines
    // are open: what the swap pays is the one, and what it brings the other.
    await page.locator('.coin.press[data-coin="dollar"]').click({ timeout: 20000 });
    await page.locator(".coin.press:not([data-coin])").click({ timeout: 20000 });
    const part = (ofDollars, kind) =>
      ofDollars
        ? page.locator(`.balance[data-part="dollar-${kind.toLowerCase()}"] .muted`).innerText({ timeout: 10000 })
        : page.locator(".balance:not([data-part])", { has: page.locator(".kind-name", { hasText: kind }) }).locator("[data-exact]").first().getAttribute("data-exact", { timeout: 10000 });
    const partsOf = async (ofDollars) => [Number((await part(ofDollars, "Public")).replace(/[^\d.]/g, "")), Number((await part(ofDollars, "Private")).replace(/[^\d.]/g, ""))];
    const parts = () => partsOf(dollars);
    // What it brings: into the private part, and the public part as it was
    const brought = () => partsOf(!dollars);
    const same = (one, two) => one.length === two.length && one.every((figure, at) => Math.abs(figure - two[at]) < 1e-6);
    const had = await parts();
    const hadOther = await brought();
    check(`${what}: the wallet holds what the check takes it to`, same(had, before), had.join(" and "));
    await page.locator(".page .actions .btn", { hasText: "Swap" }).first().click({ timeout: 20000 });
    const open = page.locator("dialog[open]");
    if (turned) await open.locator(".turn").click({ timeout: 10000 });
    await open.locator(".swap-box input").fill(amount);
    await open.locator(".swap-box output:not(.none)").first().waitFor({ timeout: 20000 });
    await open.locator(".foot button").click({ timeout: 10000 });
    await open.locator(".done h1", { hasText: "Swapped" }).waitFor({ timeout: 20000 });
    const swapped = Date.now();
    await open.locator(".foot .btn", { hasText: "Done" }).click({ timeout: 10000 });
    await open.waitFor({ state: "detached", timeout: 10000 }).catch(() => {});
    const atOnce = await parts();
    const otherAtOnce = await brought();
    const early = Date.now() - swapped < LANDS - 500;
    check(`${what}: read before the chain's figures had it`, early, `${Date.now() - swapped} ms after it went`);
    check(`${what}: Home shows at once where it leaves the two parts`, same(atOnce, after), `${atOnce.join(" and ")}, for ${after.join(" and ")}`);
    check(`${what}: and that what it brings is private`, otherAtOnce[0] === hadOther[0] && otherAtOnce[1] > hadOther[1], `${hadOther.join(" and ")}, then ${otherAtOnce.join(" and ")}`);
    await page.waitForTimeout(Math.max(0, swapped + LANDS + 1500 - Date.now()));
    const landed = await parts();
    const otherLanded = await brought();
    check(`${what}: and they stand there when the chain's figures have it`, same(landed, after), `${landed.join(" and ")}, for ${after.join(" and ")}`);
    check(`${what}: what it brings too`, same(otherLanded, otherAtOnce), `${otherLanded.join(" and ")}, for ${otherAtOnce.join(" and ")}`);
    check(`${what}: no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${what}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
}

// At the press. The swap takes three seconds to make (`making=3000`), and the chain's figures have
// it four seconds after that.
const MAKES = 3000;
/** Opens Swap on a wallet with 250 dollars, types a sale of 100 of them, and presses once it is priced */
const sells = async (page, query = "") => {
  await page.goto(`http://localhost:${PORT}/?password=none&network=main&dollars=250&making=${MAKES}&land=${LANDS}${query}&dex=${DESK}`);
  await page.locator(".page .actions.four").waitFor({ timeout: 60000 });
  const held = await holds(page);
  await page.locator(".page .actions .btn", { hasText: "Swap" }).first().click({ timeout: 20000 });
  const open = page.locator("dialog[open]");
  await open.locator(".turn").click({ timeout: 10000 });
  await open.locator(".swap-box input").fill("100");
  await open.locator(".swap-box output:not(.none)").first().waitFor({ timeout: 20000 });
  const gets = (await open.locator(".swap-box output").getAttribute("title")) ?? "";
  await open.locator(".foot button").click({ timeout: 10000 });
  return { open, held, gets, pressed: Date.now() };
};
/** What Home says the wallet holds of dollars */
const holds = async (page) => (await page.locator('.coin.press[data-coin="dollar"]').innerText({ timeout: 10000 })).replace(/\s+/g, " ").trim();
/** The rows at the top of Transactions: what each is, what it says of itself and why, and its amount */
const rows = (page) =>
  page.locator(".table .tr").evaluateAll((all) =>
    all.slice(0, 3).map((row) => ({
      what: row.querySelector(".what")?.firstChild?.textContent.trim() ?? "",
      says: row.querySelector(".pending")?.textContent.trim() ?? "",
      why: row.querySelector(".pending")?.getAttribute("title") ?? "",
      amount: row.querySelector(".amt")?.textContent.replace(/\s+/g, " ").trim() ?? "",
    })),
  );
const transactions = (page) => page.locator(".nav", { hasText: "Transactions" }).first().click({ timeout: 10000 });

{
  const said = "a swap at whose window somebody stays";
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  try {
    const { open, gets, pressed } = await sells(page);
    await open.locator(".done h1", { hasText: "Swapping" }).waitFor({ timeout: MAKES - 1000 });
    const answered = Date.now() - pressed;
    const read = () =>
      open.evaluate((dialog) => ({
        title: dialog.querySelector(".done h1")?.textContent.trim() ?? "",
        got: dialog.querySelector(".done .sum")?.textContent.replace(/\s+/g, " ").trim() ?? "",
        gave: dialog.querySelector(".done .on")?.textContent.replace(/\s+/g, " ").trim() ?? "",
        id: dialog.querySelector(".lines .row:last-child .mono")?.textContent.trim() ?? "",
        button: dialog.querySelector(".foot .btn")?.textContent.trim() ?? "",
        off: dialog.querySelector(".foot .btn")?.disabled ?? true,
        tall: dialog.getBoundingClientRect().height,
      }));
    const early = await read();
    check(`${said}: the window says "Swapping" at the press, long before the swap is made`, answered < MAKES - 1000, `${answered} ms after the press, of ${MAKES}`);
    check(`${said}: with what its price said comes, what it pays, no transaction yet, and a Done that can be pressed`, early.got === `${gets.replace(" DAH", "")} DAH` && early.gave === "for 100 USDC" && early.id === "" && early.button === "Done" && !early.off, JSON.stringify(early));
    await open.locator(".done h1", { hasText: "Swapped" }).waitFor({ timeout: MAKES + 15000 });
    const made = Date.now() - pressed;
    const late = await read();
    check(`${said}: it says "Swapped" once the swap is made, with its transaction`, made >= MAKES - 200 && late.id !== "" && / DAH$/.test(late.got) && late.gave === "for 100 USDC", `${made} ms after the press, ${JSON.stringify(late)}`);
    check(`${said}: and is as tall as it was`, Math.abs(late.tall - early.tall) < 1, `${early.tall}px then ${late.tall}px`);
    // Its price had just come when it was pressed. The proof that is asked for a moment after a
    // price is not asked for now, nor once the swap is made: it would be of a second swap like it
    await page.waitForTimeout(1200);
    const asked = await page.evaluate(() => window.swapsAhead ?? 0);
    check(`${said}: no proof is asked for ahead of a swap that was pressed, then or after`, asked === 0, `${asked} asked`);
    check(`${said}: no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
}

{
  const said = "a swap whose window is closed at the press";
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  try {
    const { open, held, pressed } = await sells(page);
    await open.locator(".foot .btn", { hasText: "Done" }).click({ timeout: MAKES - 1000 });
    await open.waitFor({ state: "detached", timeout: 5000 });
    const closed = Date.now() - pressed;
    const during = await holds(page);
    check(`${said}: it closes while the swap is still being made`, closed < MAKES - 500, `${closed} ms after the press, of ${MAKES}`);
    check(`${said}: Home holds what it held: nothing was traded yet`, during === held, `${held} then ${during}`);
    await transactions(page);
    const [first] = await rows(page);
    check(`${said}: Transactions has it by what it pays, and says "Swapping"`, first.what === "Swap" && first.says === "Swapping" && first.amount === "-100.00 USDC", JSON.stringify(first));
    await page.locator(".table .tr .pending", { hasText: "On its way" }).first().waitFor({ timeout: MAKES + 15000 });
    const made = Date.now() - pressed;
    const [onWay] = await rows(page);
    check(`${said}: made, the same line says "On its way"`, made >= MAKES - 200 && onWay.what === "Swap" && onWay.says === "On its way" && onWay.amount === "-100.00 USDC", `${made} ms after the press, ${JSON.stringify(onWay)}`);
    await page.locator(".nav", { hasText: "Home" }).first().click({ timeout: 10000 });
    const after = await holds(page);
    check(`${said}: and Home shows the swap at once, before the chain's figures have it`, after !== held && Date.now() - pressed < MAKES + LANDS - 500, `${held} then ${after}, ${Date.now() - pressed} ms after the press`);
    await transactions(page);
    // The line that is on its way goes when the chain's comes
    await page.locator(".table .tr .pending").first().waitFor({ state: "detached", timeout: LANDS + 15000 });
    await page.waitForTimeout(300);
    const landed = await rows(page);
    check(`${said}: a block has it, and the chain's line stands in its place, alone`, landed[0].what === "Swapped" && landed[0].says === "" && /^\+[\d,.]+ DAH ?-100\.00 USDC$/.test(landed[0].amount) && landed.every((row) => row.what !== "Swap"), JSON.stringify(landed));
    check(`${said}: no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
}

// A proof is made ahead of the press, while the price is read: seconds of all the cores. One is
// asked for where it will be used, and nowhere else.
{
  const said = "the proof made ahead of a swap";
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  const asked = () => page.evaluate(() => window.swapsAhead ?? 0);
  try {
    // Pressed the moment its price shows, before a proof was asked for: the press makes it
    const { open, pressed } = await sells(page);
    await open.locator(".foot .btn", { hasText: "Done" }).click({ timeout: MAKES - 1000 });
    await open.waitFor({ state: "detached", timeout: 5000 });
    // The next one is typed while that one is still being made
    await page.locator(".page .actions .btn", { hasText: "Swap" }).first().click({ timeout: 5000 });
    await open.locator(".turn").click({ timeout: 5000 });
    await open.locator(".swap-box input").fill("50");
    await open.locator(".swap-box output:not(.none)").first().waitFor({ timeout: 5000 });
    await page.waitForTimeout(900);
    const beside = { asked: await asked(), after: Date.now() - pressed };
    check(`${said}: none is asked for beside a swap that is being made, for that one or for the next`, beside.asked === 0 && beside.after < MAKES - 300, `${beside.asked} asked, ${beside.after} ms after the press, of ${MAKES}`);
    await page.waitForTimeout(Math.max(0, pressed + MAKES + 900 - Date.now()));
    const then = await asked();
    check(`${said}: the next one's is asked for once that swap is made, and that is all`, then === 1, `${then} asked`);
    await page.waitForTimeout(1500);
    const later = await asked();
    check(`${said}: and none after`, later === 1, `${later} asked`);
    check(`${said}: no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
}

{
  const said = "a swap that could not be made";
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  try {
    const { open } = await sells(page, "&swap=refused");
    await open.locator(".done h1", { hasText: "Swapping" }).waitFor({ timeout: MAKES - 1000 });
    const tall = (await open.boundingBox()).height;
    await open.locator(".done").waitFor({ state: "detached", timeout: MAKES + 15000 });
    await page.waitForTimeout(400);
    const back = await open.evaluate((dialog) => ({ note: dialog.querySelector(".foot .note")?.textContent.trim() ?? "", red: !!dialog.querySelector(".foot .note.error"), amount: dialog.querySelector(".swap-box input")?.value ?? "", button: dialog.querySelector(".foot .btn")?.textContent.trim() ?? "", tall: dialog.getBoundingClientRect().height }));
    check(`${said}: with the window open, the form is back with the reason, in red, and what was typed`, back.note === "The price moved past your limit. Nothing was traded." && back.red && back.amount === "100" && back.button === "Swap" && Math.abs(back.tall - tall) < 1, JSON.stringify(back));
    await page.keyboard.press("Escape");
    await open.waitFor({ state: "detached", timeout: 5000 });
    await transactions(page);
    const none = await rows(page);
    check(`${said}: and Transactions has no line of it`, none.every((row) => row.what !== "Swap"), JSON.stringify(none));
    check(`${said}: no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
}

{
  const said = "a swap that could not be made, its window closed at the press";
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  try {
    const { open, held } = await sells(page, "&swap=refused");
    await open.locator(".foot .btn", { hasText: "Done" }).click({ timeout: MAKES - 1000 });
    await open.waitFor({ state: "detached", timeout: 5000 });
    await transactions(page);
    await page.locator(".table .tr .pending.failed").first().waitFor({ timeout: MAKES + 15000 });
    const [line] = await rows(page);
    check(`${said}: Transactions says "Not swapped" and why`, line.what === "Swap" && line.says === "Not swapped" && line.why === "The price moved past your limit. Nothing was traded." && line.amount === "-100.00 USDC", JSON.stringify(line));
    check(`${said}: and no window came back by itself`, (await page.locator("dialog[open]").count()) === 0);
    await page.locator(".nav", { hasText: "Home" }).first().click({ timeout: 10000 });
    const after = await holds(page);
    check(`${said}: and Home holds what it held`, after === held, `${held} then ${after}`);
    check(`${said}: no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
}
await browser.close();
desk.kill();
await server.close();
console.log(failed ? `${failed} failed` : "all passed");
process.exit(failed ? 1 : 0);
