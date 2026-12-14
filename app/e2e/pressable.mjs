// Everything on the screens that is there to be pressed can be pressed: nothing lies over it.
//
//   node e2e/pressable.mjs
//
// A style rule that reaches one element too many can lay a note, a bar or an unseen form over a
// button. The button is still drawn, a test that asks the page to "click the button named X" in
// the page's own code still passes, and nobody can press it. That happened to Start / Stop mining:
// the Send window's rule for two forms in one place had the name the Mining card used.
//
// So this goes through every place and every window on the stand-in backend (`src/mock.ts`), in
// the desktop window's two sizes, at a phone's width and in the extension's popup, and asks the
// browser what is at the middle of each button, box, link and switch. It also starts and stops a
// mining with the mouse. No node, no engine. Each size and each payment is a part of its own, and
// the parts run side by side (E2E_SIDE_BY_SIDE at a time, eight where none is named): the check is
// nearly all waiting for the page, so it takes about as long as its longest part, a quarter of a
// minute, where one part after the other took two minutes. A part says what it found when it is
// through, so its lines stay together. The release and the screens pack wait for it.
//
// A window must also be there whole: nothing of it under its lower edge, to be found only by
// scrolling. The extension's popup is 600 high, as is the app's smallest window, and Send and
// Receive keep the room of their tallest form: "New address" and "Send" once lay under the edge of
// the popup. That button is now a small mark at the end of the line under the address. The stand-in desk (`keeper/dollars/test/door.local.ts`, plain node) runs beside the
// page so that the wallet has dollars, and with them its tallest windows and Swap.
//
// A new place or a new window: add its name below.

import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const { createServer } = await import(path.join(app, "node_modules/vite/dist/node/index.js"));
// Its own ports: it runs beside the other checks of a release (web/diagnostics.mjs has 5410, e2e/estimate.mjs 5430)
const PORT = 5450 + (Number(process.env.E2E_PORTS ?? 0) || 0);
const server = await createServer({ root: app, server: { port: PORT, strictPort: true }, logLevel: "error" });
await server.listen();
const base = `http://localhost:${PORT}/`;
// The desk of the stand-in's dollars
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
const WALLET = `password=none&network=main&dollars=250&private=40&dex=${DESK}`;
const extensionStyles = readFileSync(path.join(app, "ext/ext.css"), "utf8");

let failed = 0;
/** The parts, each `(check) => ...`: they are gathered here and run side by side at the end */
const parts = [];
const part = (run) => parts.push(run);

/**
 * What is there to be pressed and has something else at its middle. With a window open, only the
 * window counts: what is behind it is not to be pressed.
 */
const covered = (page) =>
  page.evaluate(() => {
    const within = document.querySelector("dialog[open]") ?? document;
    const lost = [];
    for (const one of within.querySelectorAll("button, input, textarea, select, a[href], [role=button]")) {
      if (one.disabled || one.closest("[inert], [aria-hidden=true]")) continue;
      const style = getComputedStyle(one);
      if (style.visibility === "hidden" || style.pointerEvents === "none") continue;
      one.scrollIntoView({ block: "center", inline: "center" });
      const box = one.getBoundingClientRect();
      if (box.width === 0 || box.height === 0) continue;
      const at = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
      // A box drawn by its label (a switch, a tick) is pressed through the label
      const label = one.closest("label");
      if (at && (at === one || one.contains(at) || (label && label.contains(at)))) continue;
      const name = (one.innerText || one.getAttribute("aria-label") || one.placeholder || one.className || one.tagName).trim().replace(/\s+/g, " ").slice(0, 24);
      const over = at ? `${at.tagName.toLowerCase()}${at.className && typeof at.className === "string" ? `.${at.className.trim().split(/\s+/).join(".")}` : ""}` : "nothing";
      lost.push(`"${name}" is under ${over}`);
    }
    return lost;
  });

/** How much of the open window lies under its lower edge, and what of it to press is not in sight as it opens */
const under = (page) =>
  page.evaluate(() => {
    const dialog = document.querySelector("dialog[open]");
    if (!dialog) return null;
    dialog.scrollTop = 0;
    const edge = Math.min(dialog.getBoundingClientRect().bottom, innerHeight);
    const lost = [...dialog.querySelectorAll(".foot button")]
      .filter((one) => !one.closest("[inert], [aria-hidden=true]") && one.getBoundingClientRect().height > 0 && one.getBoundingClientRect().bottom > edge + 0.5)
      .map((one) => one.innerText.trim());
    return { hidden: dialog.scrollHeight - dialog.clientHeight, lost };
  });

const browser = await playwright.chromium.launch();
for (const [name, width, height, query, surface] of [
  ["window", 1080, 720, WALLET],
  ["smallest window", 860, 600, WALLET],
  ["phone", 390, 780, `shell=web&${WALLET}`],
  ["popup", 380, 600, `shell=web&${WALLET}`, "popup"],
  // Shorter than any window is made for: the rest scrolls, and the main button stays in sight
  ["short panel", 390, 480, `shell=web&${WALLET}`, "panel"],
]) part(async (check) => {
  const page = await browser.newPage({ viewport: { width, height } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  const settle = () => page.waitForTimeout(300);
  const look = async (where) => {
    await settle();
    const lost = await covered(page);
    check(`${name}: ${where}: nothing lies over what is pressed`, lost.length === 0, lost.join(", "));
    const cut = await under(page);
    if (!cut) return;
    if (height >= 600) check(`${name}: ${where}: the window is there whole`, cut.hidden <= 0, `${cut.hidden}px under its lower edge`);
    check(`${name}: ${where}: its main button is in sight`, cut.lost.length === 0, cut.lost.join(", "));
  };
  let where = "the first screen";
  try {
    await page.goto(`${base}?${query}`);
    await page.locator(".nav.active").waitFor();
    // The extension's own style sheet, and the size its popup page gives itself
    if (surface) {
      await page.evaluate(
        ([styles, surface]) => {
          document.documentElement.dataset.surface = surface;
          document.head.appendChild(Object.assign(document.createElement("style"), { textContent: styles }));
        },
        [extensionStyles, surface],
      );
    }
    // The desk has answered: Home lists the dollars, and Swap stands with the other windows
    const dollars = await page.locator(".page .actions.four").waitFor({ timeout: 8000 }).then(() => true, () => false);
    check(`${name}: the wallet has its dollars`, dollars);
    const places = await page.locator(".nav").allInnerTexts();
    check(`${name}: the places are there`, places.length >= 3, places.join(", "));
    for (const place of places.map((one) => one.trim())) {
      where = place;
      await page.locator(".nav", { hasText: place }).first().click();
      await look(place);
      if (place !== "Mining") continue;
      // The press itself, with the mouse, where the button is
      for (const [from, to] of [["Start mining", "Stop mining"], ["Stop mining", "Start mining"]]) {
        where = `Mining, ${from}`;
        await page.getByRole("button", { name: from }).click({ timeout: 5000 });
        const turned = await page.getByRole("button", { name: to }).waitFor({ timeout: 10000 }).then(() => true, () => false);
        check(`${name}: ${from} is pressed with the mouse`, turned);
        await page.waitForTimeout(1200);
        await look(`Mining after ${from}`);
      }
    }
    // The windows over Home, each as it opens
    where = "Home";
    await page.locator(".nav", { hasText: "Home" }).first().click();
    await settle();
    const windows = (await page.locator(".page .actions .btn").allInnerTexts()).map((one) => one.trim()).filter(Boolean);
    check(`${name}: Home has its windows`, windows.length >= 3, windows.join(", "));
    for (const one of windows) {
      where = `the ${one} window`;
      await page.locator(".page .actions .btn", { hasText: one }).first().click({ timeout: 5000 });
      await page.locator("dialog[open]").waitFor({ timeout: 5000 });
      await look(where);
      // Every pick in the window (coin, network, balance) shows another form
      const picks = page.locator("dialog[open] .segments button");
      for (let turn = 0, count = await picks.count(); turn < count; turn += 1) {
        const pick = picks.nth(turn);
        if (!(await pick.isVisible().catch(() => false))) continue;
        const said = (await pick.innerText()).trim().replace(/\s+/g, " ");
        await pick.click({ timeout: 5000 });
        await look(`${where}, ${said}`);
      }
      await page.keyboard.press("Escape");
      await page.locator("dialog[open]").waitFor({ state: "detached", timeout: 5000 }).catch(() => {});
      await settle();
    }
    // Receive, for each coin: the word Private says how it is private and switches nothing, its
    // switch stands right after it, and the small mark at the line's end makes another address
    for (const coin of ["DAH", "USDC"]) {
      where = `Receive ${coin}, the line under the address`;
      await page.locator(".page .actions .btn", { hasText: "Receive" }).first().click({ timeout: 5000 });
      const open = page.locator("dialog[open]");
      await open.locator(".segments button", { hasText: coin }).first().click({ timeout: 5000 });
      if (coin === "USDC") await open.locator(".segments button", { hasText: "Dahba" }).first().click({ timeout: 5000 });
      await settle();
      const line = open.locator(".private-line:not(.spare)");
      const turn = line.locator(".switch");
      const was = await turn.isChecked();
      const address = (await open.locator(".address").innerText()).trim();
      // Brought into sight first: what the word says goes when the window moves under it
      await line.scrollIntoViewIfNeeded();
      await settle();
      await line.locator(".info").click({ timeout: 5000 });
      await settle();
      const said = await open.locator(".info-text").innerText({ timeout: 2000 }).catch(() => "");
      const told = await open.locator(".info-text").evaluate((words) => {
        const box = words.getBoundingClientRect();
        const at = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
        return box.left >= 0 && box.right <= innerWidth && box.top >= 0 && box.bottom <= innerHeight && (at === words || words.contains(at));
      }).catch(() => false);
      check(`${name}: ${where}: the word Private says how, in sight`, /private address/.test(said) && told, said.slice(0, 40));
      check(`${name}: ${where}: the word switches nothing`, (await turn.isChecked()) === was && (await open.locator(".address").innerText()).trim() === address);
      const gap = await line.evaluate((line) => line.querySelector(".switch").getBoundingClientRect().left - line.querySelector(".info").getBoundingClientRect().right);
      check(`${name}: ${where}: the switch stands right after the word`, gap >= 0 && gap <= 16, `${gap}px`);
      await open.locator("h1").first().click();
      await turn.click({ timeout: 5000 });
      await settle();
      const other = (await open.locator(".address").innerText()).trim();
      check(`${name}: ${where}: the switch shows the other address`, (await turn.isChecked()) !== was && other !== address);
      await open.getByRole("button", { name: "New address", exact: true }).click({ timeout: 5000 });
      await page.waitForTimeout(600);
      check(`${name}: ${where}: the small mark makes another address`, (await open.locator(".address").innerText()).trim() !== other);
      check(`${name}: ${where}: no wide New address button`, (await open.locator(".btn", { hasText: "New address" }).count()) === 0);
      await turn.setChecked(was);
      // Dollars from another chain for the private address: the switch is there on that chain too,
      // and with it on the deposit address shown is another one, the private address's own
      if (coin === "USDC") {
        await open.locator(".segments button", { hasText: "Solana" }).first().click({ timeout: 5000 });
        const there = open.locator(".private-line:not(.spare) .switch");
        check(`${name}: ${where}: the Private switch is there on Solana`, (await there.count()) === 1);
        await there.setChecked(false);
        await page.waitForTimeout(500);
        const openly = (await open.locator(".address").innerText()).trim();
        await there.setChecked(true);
        await page.waitForTimeout(700);
        const hidden = (await open.locator(".address").innerText()).trim();
        check(`${name}: ${where}: a private deposit has a Solana address of its own`, /^So/.test(openly) && /^So/.test(hidden) && hidden !== openly, `${openly} / ${hidden}`);
        const size = await open.evaluate((dialog) => dialog.getBoundingClientRect().height);
        await there.setChecked(false);
        await page.waitForTimeout(300);
        check(`${name}: ${where}: the window keeps its size`, Math.abs((await open.evaluate((dialog) => dialog.getBoundingClientRect().height)) - size) < 0.5);
        await open.locator(".segments button", { hasText: "Dahba" }).first().click({ timeout: 5000 });
        await there.setChecked(was);
      }
      await page.keyboard.press("Escape");
      await open.waitFor({ state: "detached", timeout: 5000 }).catch(() => {});
      await settle();
    }
    check(`${name}: no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${name}: ran to its end`, false, `${error.message.split("\n")[0].slice(0, 200)} (at ${where})`);
  }
  await page.close();
});

/* ---------- the end of a payment ---------- */

// A payment says where it is in the middle of its window, from the moment Send is pressed: a ring
// that turns while it is being made and while it is on its way, and closes around a tick when a
// block has it, the word for it, the amount, and a card of lines over Done. The window does not
// wait for the payment to be made: it reads "Sending" at the press, with Done there to close it.
// From "Sending" to "On its way" to "Sent" only the ring, the word and the id change: nothing moves,
// no line breaks in two, the window's own heading says nothing. The explorer's mark once came in
// late and broke the id's line, which pushed the tick and the amount up; the heading changed twice.
for (const [name, width, height, query, surface] of [
  ["window", 1080, 720, WALLET],
  ["phone", 390, 780, `shell=web&${WALLET}`],
  ["popup", 380, 600, `shell=web&${WALLET}`, "popup"],
  ["narrowest panel", 320, 600, `shell=web&${WALLET}`, "panel"],
]) {
  for (const [what, coin, network, to, amount, ends] of [
    ["a payment of coins", "DAH", "", "dahba1qr0lr4ml9fn3chekrqmjdkergxl93l4wrk3dankcgvjq776s9wn9jkdskewva", "1250", "Sent"],
    ["dollars paid out on Solana", "USDC", "Solana", "So11111111111111111111111111111111111111112", "20", ""],
  ]) part(async (check) => {
    const page = await browser.newPage({ viewport: { width, height } });
    const said = `${name}: the end of ${what}`;
    try {
      await page.goto(`${base}?${query}&land=1500`);
      await page.locator(".nav.active").waitFor();
      if (surface) {
        await page.evaluate(
          ([styles, surface]) => {
            document.documentElement.dataset.surface = surface;
            document.head.appendChild(Object.assign(document.createElement("style"), { textContent: styles }));
          },
          [extensionStyles, surface],
        );
      }
      await page.locator(".page .actions.four").waitFor({ timeout: 8000 });
      await page.locator(".page .actions .btn", { hasText: "Send" }).first().click({ timeout: 5000 });
      const open = page.locator("dialog[open]");
      await open.locator(".segments button", { hasText: coin }).first().click({ timeout: 5000 });
      if (network) await open.locator(".segments button", { hasText: network }).first().click({ timeout: 5000 });
      const form = open.locator(".stack > .form");
      await form.locator("input.mono").fill(to);
      await form.locator(".amount-input input").fill(amount);
      await page.waitForTimeout(700);
      const tall = (await open.boundingBox()).height;
      const pressed = Date.now();
      await form.locator(".foot .btn").click({ timeout: 5000 });
      await open.locator(SHOWN_END).waitFor({ timeout: 15000 });
      const turned = Date.now() - pressed;
      // Where everything stands, once what comes in softly has come in
      const places = () =>
        open.evaluate((dialog) => {
          const from = dialog.getBoundingClientRect();
          const card = dialog.querySelector(".done + .lines");
          return {
            said: dialog.querySelector(".done h1")?.textContent.trim() ?? "",
            heading: dialog.querySelector("header h1")?.textContent.trim() ?? "",
            there: !!dialog.querySelector(".tick:not(.coming)"),
            window: Math.round(from.height),
            under: dialog.scrollHeight - dialog.clientHeight,
            stands: [...dialog.querySelectorAll(".tick, .done h1, .done .sum, .done + .lines, .done + .lines .row, .foot .btn")]
              .map((one) => `${Math.round(one.getBoundingClientRect().top - from.top)}+${Math.round(one.getBoundingClientRect().height)}`)
              .join(" "),
            broken: [...card.querySelectorAll(".row")].filter((row) => row.getBoundingClientRect().height > 26).map((row) => row.textContent.trim().slice(0, 20)),
            over: [...card.querySelectorAll(".row > *")].filter((one) => one.getBoundingClientRect().right > card.getBoundingClientRect().right - 8).map((one) => one.textContent.trim().slice(0, 20)),
            gap: Math.round(dialog.querySelector(".foot").getBoundingClientRect().top - card.getBoundingClientRect().bottom),
          };
        });
      // What comes in softly is put where it ends, to see where things stand while it still says "Sending"
      await page.evaluate(() => {
        for (const one of document.getAnimations()) if (one.effect?.getComputedTiming().iterations !== Infinity) one.finish();
      });
      const first = await places();
      check(`${said}: the window says "Sending" at the press, with Done to close it`, first.said === "Sending" && turned < 600 && (await open.locator(".foot .btn", { hasText: "Done" }).isEnabled()), `"${first.said}" ${turned}ms after the press`);
      await open.locator(".done h1", { hasText: "On its way" }).waitFor({ timeout: 15000 });
      await page.waitForTimeout(600);
      const way = await places();
      check(`${said}: nothing moved when the payment was made`, first.stands === way.stands && first.window === way.window, `${first.stands} then ${way.stands}`);
      check(`${said}: it says "On its way" in its middle, and the window's heading says nothing`, way.said === "On its way" && way.heading === "" && !way.there, `${way.said} / ${way.heading}`);
      check(`${said}: the window is as tall as the form was, and there whole`, Math.abs(way.window - tall) <= 1 && way.under <= 0, `${tall} then ${way.window}, ${way.under}px under its edge`);
      check(`${said}: each line of the card is one line, inside the card`, way.broken.length === 0 && way.over.length === 0, [...way.broken, ...way.over].join(", "));
      check(`${said}: the card stands right over Done`, way.gap >= 0 && way.gap <= 16, `${way.gap}px`);
      if (ends) {
        await open.locator(".tick:not(.coming)").waitFor({ timeout: 8000 });
        await page.waitForTimeout(900);
        const end = await places();
        check(`${said}: it ends on "${ends}" with its tick`, end.said === ends && end.there && end.heading === "", end.said);
        check(`${said}: nothing moved when it landed`, end.stands === way.stands && end.window === way.window, `${way.stands} then ${end.stands}`);
        check(`${said}: the explorer's mark came in on the id's line`, (await open.locator(".done + .lines .explore").evaluate((mark) => getComputedStyle(mark).visibility === "visible" && mark.getBoundingClientRect().width > 20).catch(() => false)) && end.broken.length === 0 && end.over.length === 0, [...end.broken, ...end.over].join(", "));
      }
      await open.locator(".foot .btn", { hasText: "Done" }).click({ timeout: 5000 });
      check(`${said}: Done closes it`, await open.waitFor({ state: "detached", timeout: 5000 }).then(() => true, () => false));
    } catch (error) {
      check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
    }
    await page.close();
  });
}

/* ---------- a payment is made behind its window ---------- */

// Send does not hold the window while the payment is made. Closed at once, the payment is still
// made: Transactions has its line from the press, "Sending" until the node has it. One the node
// turns down brings the form back with the reason while the window is open, and with the window
// closed its line says "Not sent" and why.
const PAID = "dahba1qr0lr4ml9fn3chekrqmjdkergxl93l4wrk3dankcgvjq776s9wn9jkdskewva";
// The end a paying window shows once it was pressed. (Its form holds the same end unseen, and
// that of its other coin, for the window to be as tall as them from the start: `.done` alone
// finds those too.)
const SHOWN_END = ".sheet > .form > .done";
const sends = async (page, query) => {
  await page.goto(`${base}?${WALLET}&${query}`);
  await page.locator(".page .actions.four").waitFor({ timeout: 8000 });
  await page.locator(".page .actions .btn", { hasText: "Send" }).first().click({ timeout: 5000 });
  const open = page.locator("dialog[open]");
  const form = open.locator(".stack > .form");
  await form.locator("input.mono").fill(PAID);
  await form.locator(".amount-input input").fill("1250");
  await page.waitForTimeout(700);
  await form.locator(".foot .btn").click({ timeout: 5000 });
  return open;
};
const firstLine = (page) =>
  page.locator(".table .tr").first().evaluate((row) => ({ what: row.querySelector(".what")?.textContent.trim() ?? "", says: row.querySelector(".pending")?.textContent.trim() ?? "", why: row.querySelector(".pending")?.getAttribute("title") ?? "" }));
part(async (check) => {
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const said = "a payment made behind its window";
  try {
    const open = await sends(page, "making=2500&land=1500");
    await open.locator(".foot .btn", { hasText: "Done" }).click({ timeout: 2000 });
    await open.waitFor({ state: "detached", timeout: 2000 });
    await page.locator(".nav", { hasText: "Transactions" }).first().click();
    const line = await firstLine(page);
    check(`${said}: closed at once, Transactions has its line and says "Sending"`, line.what.startsWith("Private payment") && line.says === "Sending", `${line.what} / ${line.says}`);
    await page.locator(".table .tr .pending", { hasText: "On its way" }).first().waitFor({ timeout: 6000 });
    check(`${said}: made, the line says "On its way"`, (await page.locator(".table .tr .pending", { hasText: "Sending" }).count()) === 0);
    await page.locator(".table .tr .pending").first().waitFor({ state: "detached", timeout: 6000 });
    const end = await page.locator(".table .tr").first().evaluate((row) => row.querySelector(".what")?.textContent.trim() ?? "");
    check(`${said}: and a block later it is the payment's own line`, end === "Sent privately", end);
  } catch (error) {
    check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
});
part(async (check) => {
  // The stand-in wallet holds 480 privately: a private payment of 1250 takes the rest from the public balance first
  const said = "a payment the other balance sends coins over for";
  for (const [name, width, query] of [["the window", 1080, ""], ["the popup", 380, "shell=web&"]]) {
    const page = await browser.newPage({ viewport: { width, height: name === "the popup" ? 600 : 720 } });
    try {
      await page.goto(`${base}?${query}${WALLET}`);
      await page.locator(".page .actions .btn", { hasText: "Send" }).first().click({ timeout: 8000 });
      const form = page.locator("dialog[open] .stack > .form");
      await form.locator("input.mono").fill(PAID);
      await form.locator(".amount-input input").fill("1250");
      await page.waitForTimeout(900);
      const note = await form.locator(".foot .note").evaluate((line) => ({ text: line.textContent.trim(), tall: line.getBoundingClientRect().height }));
      check(`${said}: ${name} says how much is taken from which balance first, on one line`, /^Takes [\d,.]+ DAH from your public balance first$/.test(note.text) && note.tall <= 21, `${note.text} / ${note.tall} px`);
      // The same of dollars: 40 of the 250 are private, and a private payment of 100 takes 60 from the public part first
      await page.keyboard.press("Escape");
      await page.locator(".page .actions .btn", { hasText: "Send" }).first().click({ timeout: 8000 });
      const open = page.locator("dialog[open]");
      await open.locator(".segments button", { hasText: "USDC" }).first().click({ timeout: 5000 });
      await open.locator("input.mono:visible").first().fill(PAID);
      await open.locator(".amount-input input:visible").first().fill("100");
      await page.waitForTimeout(900);
      const line = await open.locator(".foot .note:visible").first().evaluate((line) => ({ text: line.textContent.trim(), tall: line.getBoundingClientRect().height }));
      check(`${said}: ${name} says the same of dollars`, line.text === "Takes 60 USDC from your public balance first" && line.tall <= 21, `${line.text} / ${line.tall} px`);
    } catch (err) {
      check(`${said}: ${name}`, false, String(err).split("\n")[0]);
    }
    await page.close();
  }
});
part(async (check) => {
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const said = "a payment in several transactions that stops part of the way";
  try {
    let open = await sends(page, "making=1200&send=partly");
    await open.locator(SHOWN_END).waitFor({ timeout: 2000 });
    await open.locator(SHOWN_END).waitFor({ state: "detached", timeout: 5000 });
    await page.waitForTimeout(700);
    const back = await open.evaluate((dialog) => ({ text: dialog.innerText, amount: dialog.querySelector(".amount-input input")?.value ?? "" }));
    check(`${said}: with the window open, the form is back with what is left as its amount and says how much went`, back.amount.replaceAll(",", "") === "833.33333334" && back.text.includes("416.66666666 DAH of 1250 DAH was sent") && back.text.includes("833.33333334 DAH was not sent"), `${back.amount} / ${back.text.replaceAll("\n", " | ")}`);
    await page.locator(".nav", { hasText: "Transactions" }).first().click({ force: true }).catch(() => {});
    open = await sends(page, "making=1200&send=partly");
    await open.locator(".foot .btn", { hasText: "Done" }).click({ timeout: 2000 });
    await page.locator(".nav", { hasText: "Transactions" }).first().click();
    await page.locator(".table .tr .pending.failed").first().waitFor({ timeout: 6000 });
    const lines = await page.locator(".table .tr").evaluateAll((rows) => rows.slice(0, 4).map((row) => ({ text: row.innerText.replaceAll("\n", " "), failed: !!row.querySelector(".pending.failed"), why: row.querySelector(".pending")?.getAttribute("title") ?? "" })));
    const rest = lines.find((line) => line.failed);
    const went = lines.find((line) => !line.failed && line.text.includes("-416.66 DAH"));
    check(`${said}: with the window closed, Transactions has what went, and the rest as "Not sent" with why`, !!went && !!rest && rest.text.includes("-833.33 DAH") && rest.text.includes("Not sent") && rest.why.includes("was not sent"), JSON.stringify(lines));
  } catch (err) {
    check(said, false, String(err).split("\n")[0]);
  }
  await page.close();
});
part(async (check) => {
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const said = "a payment the node turns down";
  try {
    let open = await sends(page, "making=1200&send=refused");
    await open.locator(SHOWN_END).waitFor({ timeout: 2000 });
    const tall = (await open.boundingBox()).height;
    await open.locator(SHOWN_END).waitFor({ state: "detached", timeout: 5000 });
    await page.waitForTimeout(400);
    const back = await open.evaluate((dialog) => ({ text: dialog.innerText, done: !!dialog.querySelector(".sheet > .form > .done"), tall: dialog.getBoundingClientRect().height, amount: dialog.querySelector(".amount-input input")?.value ?? "" }));
    check(`${said}: with the window open, the form is back with the reason and what was typed`, !back.done && back.text.includes("The node did not take the payment") && back.amount.replaceAll(",", "") === "1250" && Math.abs(back.tall - tall) <= 1, `${back.amount} / ${tall} then ${back.tall}`);
    await page.locator(".nav", { hasText: "Transactions" }).first().click({ force: true }).catch(() => {});
    open = await sends(page, "making=1200&send=refused");
    await open.locator(".foot .btn", { hasText: "Done" }).click({ timeout: 2000 });
    await page.locator(".nav", { hasText: "Transactions" }).first().click();
    await page.locator(".table .tr .pending.failed").first().waitFor({ timeout: 6000 });
    const line = await firstLine(page);
    check(`${said}: with the window closed, Transactions says "Not sent" and why`, line.what.startsWith("Private payment") && line.says === "Not sent" && line.why.includes("The node did not take the payment"), `${line.what} / ${line.says} / ${line.why}`);
    check(`${said}: and no window came back by itself`, (await page.locator("dialog[open]").count()) === 0);
  } catch (error) {
    check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
});

/* ---------- a window keeps the shape it opened with ---------- */

// What the wallet holds of dollars can come a moment after the app opened. A window opened before
// that stays as it opened: the coin pick's row once came into the open Move window and made it
// 66px taller under the hand. Opened again, it has the pick.
for (const action of ["Move", "Send", "Receive"]) part(async (check) => {
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const said = `${action} opened before the dollars are known`;
  try {
    await page.goto(`${base}?${WALLET}&holds=3000`);
    await page.locator(".page .actions .btn", { hasText: action }).first().click({ timeout: 2500 });
    const open = page.locator("dialog[open]");
    await page.waitForTimeout(500);
    const was = { tall: (await open.boundingBox()).height, picks: await open.locator(".segments button", { hasText: "USDC" }).count() };
    await page.waitForTimeout(4000);
    const now = { tall: (await open.boundingBox()).height, picks: await open.locator(".segments button", { hasText: "USDC" }).count() };
    check(`${said}: it opened without the coin pick`, was.picks === 0, `${was.picks}`);
    check(`${said}: it stays as it opened when they come`, now.picks === 0 && Math.abs(now.tall - was.tall) < 0.5, `${was.tall}px then ${now.tall}px, ${now.picks} picks`);
    await page.keyboard.press("Escape");
    await open.waitFor({ state: "detached", timeout: 3000 });
    await page.locator(".page .actions .btn", { hasText: action }).first().click({ timeout: 2500 });
    check(`${said}: opened again, it has the pick`, await page.locator("dialog[open] .segments button", { hasText: "USDC" }).first().waitFor({ timeout: 3000 }).then(() => true, () => false));
  } catch (error) {
    check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
});

// At the press the form gives way to the window's end (a ring, the amount, what it cost, the
// transaction), which has more lines than a short form: Send once grew by 50px and Move by 66px
// under the hand, in a wallet with no dollars beside its coins, and Move by 2px in one with them.
// The window is as tall as its end from the moment it opens.
for (const [wallet, query] of [["a wallet without dollars", "password=none&network=main"], ["a wallet with dollars", WALLET]]) part(async (check) => {
  for (const [where, width, height, shell] of [["the window", 1080, 720, ""], ["the popup", 380, 600, "shell=web&"]]) {
    for (const [action, coin] of [["Send", "DAH"], ["Move", "DAH"], ["Send", "USDC"], ["Move", "USDC"]]) {
      if (coin === "USDC" && wallet === "a wallet without dollars") continue;
      const said = `${wallet}, ${where}: ${action} of ${coin} is as tall at the press and at its end as it opened`;
      const page = await browser.newPage({ viewport: { width, height } });
      try {
        await page.goto(`${base}?${shell}${query}&making=900`);
        await page.locator(".page .actions .btn", { hasText: action }).first().click({ timeout: 8000 });
        const open = page.locator("dialog[open]");
        const tall = () => open.evaluate((dialog) => dialog.getBoundingClientRect().height);
        await page.waitForTimeout(600);
        if (coin === "USDC") {
          await open.locator(".segments button", { hasText: "USDC" }).first().click({ timeout: 5000 });
          await page.waitForTimeout(300);
        }
        const opened = await tall();
        if (action === "Send") await open.locator("input.mono:visible").first().fill(PAID);
        await open.locator(".amount-input input:visible").first().fill("5");
        await page.waitForTimeout(1200);
        const filled = await tall();
        await open.locator("form:visible .foot .btn").first().click({ timeout: 5000 });
        await open.locator(SHOWN_END).waitFor({ timeout: 4000 });
        const pressed = await tall();
        await open.locator(".done h1", { hasText: action === "Send" ? "Sent" : "Moved" }).waitFor({ timeout: 15000 });
        await page.waitForTimeout(600);
        const ended = await tall();
        check(said, [filled, pressed, ended].every((now) => Math.abs(now - opened) < 0.5), `${opened}px, filled in ${filled}px, at the press ${pressed}px, at its end ${ended}px`);
      } catch (error) {
        check(`${said}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
      }
      await page.close();
    }
  }
});

/* ---------- a button says its own work ---------- */

// Unlock, Send, Move, Swap and the wallet's first buttons show their work in themselves (`Button`):
// a little darker, a ring where the words were, and no bar above them. The password screen stays
// where it is meanwhile, and the wallet behind it opens with its figures, not with empty lines.
part(async (check) => {
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const name = "a button at work";
  try {
    await page.goto(`${base}?network=main&unlock=1500`);
    const form = page.locator("form.box");
    await form.locator("input[type=password]").fill("password");
    const before = JSON.stringify(await form.boundingBox());
    // What Home shows in the first moment it is there
    await page.evaluate(() => {
      const seen = new MutationObserver(() => {
        if (!document.querySelector(".actions")) return;
        window.firstSight = document.querySelector(".total, .balance")?.textContent ?? "";
        seen.disconnect();
      });
      seen.observe(document.body, { childList: true, subtree: true });
    });
    await form.getByRole("button", { name: "Unlock" }).click();
    await page.waitForTimeout(700);
    const look = await form.locator(".btn.working").evaluate((button) => ({
      ring: getComputedStyle(button.querySelector(".ring")).opacity,
      words: getComputedStyle(button.querySelector(".says")).opacity,
      button: getComputedStyle(button).opacity,
      off: button.disabled,
    })).catch(() => null);
    check(`${name}: Unlock turns into a ring while the wallet opens`, look !== null && look.ring === "1" && look.words === "0" && look.button === "1" && look.off, JSON.stringify(look));
    check(`${name}: no bar above the button`, (await form.locator(".bar").count()) === 0);
    check(`${name}: the password screen stays where it is`, JSON.stringify(await form.boundingBox()) === before);
    await page.locator(".actions").waitFor({ timeout: 8000 });
    const first = await page.evaluate(() => window.firstSight);
    check(`${name}: the wallet opens with its figures`, /\d/.test(first ?? ""), JSON.stringify(first));
    check(`${name}: Settings has the gear`, (await page.locator(".nav", { hasText: "Settings" }).locator("svg circle").count()) === 1);
  } catch (error) {
    check(`${name}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
});

/* ---------- newer screens, as soon as the window is at rest ---------- */

// Newer screens for the version that is out reach an open desktop app within a minute, and the
// window shows them as soon as it is at rest: no window open over it, nothing pressed in the last
// seconds. Not while somebody is in a window: what they typed would be gone. The page is loaded
// anew for them, and whoever was at Settings is at Settings after it.
part(async (check) => {
  const page = await browser.newPage({ viewport: { width: 1080, height: 720 } });
  const name = "newer screens";
  const taken = () => page.evaluate(() => window.smallTaken ?? 0);
  const takenIs = (count, within) => page.waitForFunction((count) => (window.smallTaken ?? 0) === count, count, { timeout: within }).then(() => true, () => false);
  try {
    await page.goto(`${base}?${WALLET}&update=small`);
    await page.locator(".nav.active").waitFor();
    check(`${name}: a window at rest shows them by itself`, await takenIs(1, 6000));
    await page.locator(".nav", { hasText: "Settings" }).first().click();
    await page.reload();
    await page.locator(".nav.active").waitFor();
    check(`${name}: the place is kept when the page is loaded anew`, (await page.locator(".nav.active").innerText()).trim() === "Settings");
    // The stand-in offers them again after the reload: a window that just took some waits a minute
    await page.waitForTimeout(4500);
    check(`${name}: not again within a minute of the last ones`, (await taken()) === 0, `taken ${await taken()} times`);
    const minuteOver = () => page.evaluate(() => sessionStorage.removeItem("dahba.took-screens"));
    await minuteOver();
    check(`${name}: and again after it`, await takenIs(1, 6000));
    await minuteOver();
    await page.locator(".nav", { hasText: "Home" }).first().click();
    await page.locator(".page .actions .btn", { hasText: "Send" }).first().click({ timeout: 5000 });
    await page.locator("dialog[open]").waitFor({ timeout: 5000 });
    await page.evaluate(() => window.offerScreens());
    await page.waitForTimeout(5000);
    check(`${name}: not while a window is open`, (await taken()) === 1, `taken ${await taken()} times`);
    await page.keyboard.press("Escape");
    await page.locator("dialog[open]").waitFor({ state: "detached", timeout: 5000 }).catch(() => {});
    await page.waitForTimeout(1500);
    check(`${name}: not in the seconds after a press`, (await taken()) === 1, `taken ${await taken()} times`);
    check(`${name}: and once the window is closed and at rest`, await takenIs(2, 8000));
  } catch (error) {
    check(`${name}: ran to its end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await page.close();
});

/* ---------- the parts, side by side ---------- */

let next = 0;
const hands = Math.min(parts.length, Number(process.env.E2E_SIDE_BY_SIDE) || 8);
await Promise.all(
  Array.from({ length: hands }, async () => {
    while (next < parts.length) {
      const run = parts[next++];
      const lines = [];
      const check = (what, ok, seen = "") => {
        if (!ok) failed += 1;
        lines.push(`${ok ? "ok  " : "FAIL"} ${what}${seen === "" ? "" : `: ${seen}`}`);
      };
      await run(check).catch((error) => check("a part ran to its end", false, error.message.split("\n")[0].slice(0, 200)));
      console.log(lines.join("\n"));
    }
  }),
);
await browser.close();
await server.close();
desk.kill();
console.log(failed ? `${failed} FAILED` : "ALL OK");
process.exit(failed ? 1 : 0);
