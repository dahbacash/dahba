// What somebody in a browser expects of any page, checked on the wallet's screens.
//
//   node web/habits.mjs [chromium|webkit]        (both when none is named)
//
// The screens were made for the desktop window first, and a window's habits came with them into
// the browser wallet and the extension: text that could not be marked, a Back button that left the
// page. A desktop window never meets these, so nothing else tests them. This does, in real
// browsers, on the stand-in backend (`src/mock.ts`) with the web wallet's switch on: no node, no
// engine, a quarter of a minute. Run it before the web wallet or the extension goes out.
//
// When a screen gets something new that a browser treats in its own way (a box to type into, a
// link, a place, a window, a thing to press that is not a <button>), add its check here.

import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const { createServer } = await import(path.join(app, "node_modules/vite/dist/node/index.js"));
const PORT = 5390 + (Number(process.env.E2E_PORTS ?? 0) || 0);
const server = await createServer({ root: app, server: { port: PORT, strictPort: true }, logLevel: "error", define: { __WEB__: "true" } });
await server.listen();
const base = `http://localhost:${PORT}/`;
const PASSWORD = "password";
const PHRASE = "legal winner thank year wave sausage worth useful legal winner thank yellow";

let failed = 0;
const check = (what, ok, seen = "") => {
  if (!ok) failed += 1;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${seen === "" ? "" : `: ${seen}`}`);
};

/* ---------- the pages themselves ---------- */

// A browser that offers to translate the page would rewrite seed words and addresses
for (const file of ["web.html", "ext/popup.html", "ext/panel.html", "ext/tab.html", "ext/approve.html"]) {
  const page = readFileSync(path.join(app, file), "utf8");
  check(`${file} is not offered for translation`, /<html[^>]* translate="no"/.test(page) && /<meta name="google" content="notranslate"/.test(page));
}

/* ---------- the screens, in a browser ---------- */

async function marked(page, locator) {
  const box = await locator.boundingBox();
  const y = box.y + Math.min(box.height / 2, 22);
  await page.mouse.move(box.x + 3, y);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 3, y, { steps: 8 });
  await page.mouse.up();
  const text = await page.evaluate(() => getSelection().toString());
  await page.evaluate(() => getSelection().removeAllRanges());
  return text.trim();
}

/** Everything that can be pressed or typed into is on the screen, or can be scrolled to */
const outOfReach = (page) =>
  page.evaluate(() => {
    const scrolls = (from) => {
      for (let node = from; node; node = node.parentElement) {
        if (/(auto|scroll)/.test(getComputedStyle(node).overflowY) && node.scrollHeight > node.clientHeight + 1) return true;
      }
      return false;
    };
    const lost = [];
    for (const one of document.querySelectorAll("button, input, textarea, a")) {
      const box = one.getBoundingClientRect();
      if (box.width === 0 || box.height === 0) continue;
      if ((box.bottom > innerHeight + 1 || box.top < -1) && !scrolls(one)) lost.push((one.innerText || one.placeholder || one.tagName).trim().slice(0, 20));
    }
    return lost;
  });

async function run(name, phone) {
  const browser = await playwright[name].launch(name === "webkit" && process.env.WEBKIT ? { executablePath: process.env.WEBKIT } : {});
  const page = await browser.newPage({ viewport: phone ? { width: 390, height: 780 } : { width: 1100, height: 800 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  const tag = `${name}${phone ? ", phone" : ""}:`;
  const settle = () => page.waitForTimeout(250);
  const at = () => page.evaluate(() => `${document.querySelector(".nav.active")?.innerText.trim() ?? "?"}${location.hash}${document.querySelector("dialog[open]") ? " +window" : ""}`);
  const press = (place) => page.locator(".nav", { hasText: place }).first().click();
  // The stand-in is locked again after every load
  const opened = async () => {
    await page.locator(".nav.active, input[type=password]").first().waitFor();
    if (await page.locator("input[type=password]").count()) {
      await page.locator("input[type=password]").first().fill(PASSWORD);
      await page.keyboard.press("Enter");
      await page.locator(".nav.active").waitFor();
    }
    await settle();
  };
  try {
    /* -- the first screens: a wallet restored -- */
    await page.goto("about:blank");
    await page.goto(`${base}?shell=web&wallet=none&network=main&reading=never`);
    await page.getByRole("button", { name: /restore|seed phrase|already have/i }).first().click();
    const heading = page.locator("h1").filter({ hasText: "Restore your wallet" });
    await heading.waitFor();
    check(`${tag} text is marked with the mouse`, (await marked(page, heading)) === "Restore your wallet");
    check(`${tag} text shows the text cursor, a button the hand`, (await heading.evaluate((h) => getComputedStyle(h).cursor)) === "auto" && (await page.getByRole("button", { name: "Restore wallet" }).evaluate((b) => getComputedStyle(b).cursor)) === "pointer");
    const seed = page.locator("textarea");
    await seed.fill(PHRASE);
    check(`${tag} the seed phrase box is marked with the mouse`, (await marked(page, seed)) !== "" || (await seed.evaluate((a) => a.selectionEnd - a.selectionStart)) > 5);
    const hints = await seed.evaluate((a) => [a.getAttribute("autocapitalize"), a.getAttribute("autocorrect"), a.getAttribute("autocomplete"), a.getAttribute("spellcheck")].join(" "));
    check(`${tag} a phone's keyboard leaves seed words alone, the browser keeps none`, hints === "off off off false", hints);
    const passwords = page.locator(".secret input");
    const kinds = await passwords.evaluateAll((all) => all.map((one) => one.getAttribute("autocomplete")).join(" "));
    check(`${tag} a new password is told to the browser as new`, kinds === "new-password new-password", kinds);
    for (const [width, height] of phone ? [[390, 480]] : [[1100, 420], [900, 340], [550, 400]]) {
      await page.setViewportSize({ width, height });
      await settle();
      const lost = await outOfReach(page);
      check(`${tag} a window of ${width}x${height} (or a page zoomed in) cuts nothing off`, lost.length === 0, lost.join(", "));
    }
    await page.setViewportSize(phone ? { width: 390, height: 780 } : { width: 1100, height: 800 });
    const menu = await page.evaluate(() => {
      const asked = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
      document.querySelector("h1").dispatchEvent(asked);
      return asked.defaultPrevented;
    });
    check(`${tag} the right-click menu is the browser's`, !menu);
    await passwords.nth(0).fill("a password"); // the stand-in takes any
    await passwords.nth(1).fill("a password");
    await passwords.nth(1).press("Enter");
    await page.locator(".nav.active").waitFor({ timeout: 8000 }).catch(() => {});
    check(`${tag} Enter in the last box does what the button does`, (await page.locator(".nav.active").count()) === 1);

    /* -- the wallet: places, windows, Back and Forward -- */
    // The wallet restored above would still be reading the chain, with bars for figures
    await page.evaluate(() => localStorage.clear());
    await page.goto(`${base}?shell=web&network=main&reading=never`);
    await page.locator(".secret input").first().waitFor();
    const asked = await page.locator(".secret input").first().getAttribute("autocomplete");
    check(`${tag} the password asked for is told to the browser as the one it has`, asked === "current-password", asked);
    await opened();
    check(`${tag} a figure is marked with the mouse`, /\d/.test(await marked(page, page.locator(".total").first())));
    {
      // From inside the button to beside it, so that it is no press
      const send = await page.getByRole("button", { name: /^Send/ }).first().boundingBox();
      await page.mouse.move(send.x + 4, send.y + send.height / 2);
      await page.mouse.down();
      await page.mouse.move(send.x + send.width + 30, send.y + send.height / 2, { steps: 8 });
      await page.mouse.up();
      const words = await page.evaluate(() => getSelection().toString());
      await page.evaluate(() => getSelection().removeAllRanges());
      check(`${tag} a button's words are not marked`, !/Send/.test(words), words.trim());
    }
    await press("Transactions");
    await settle();
    check(`${tag} a place is a step of the address`, (await at()) === "Transactions#transactions", await at());
    await press("Settings");
    await settle();
    await page.goBack();
    await settle();
    check(`${tag} Back goes to the place before`, (await at()) === "Transactions#transactions", await at());
    await page.goBack();
    await settle();
    check(`${tag} Back again, Home`, (await at()) === "Home", await at());
    await page.goForward();
    await settle();
    check(`${tag} Forward`, (await at()) === "Transactions#transactions", await at());
    await page.reload();
    await opened();
    check(`${tag} a refresh keeps the place`, (await at()) === "Transactions#transactions", await at());
    await press("Home");
    await settle();
    await page.getByRole("button", { name: /^Send/ }).first().click();
    await settle();
    await page.goBack();
    await settle();
    check(`${tag} Back closes a window and stays at the place`, (await at()) === "Home", await at());
    await page.getByRole("button", { name: /^Receive/ }).first().click();
    await settle();
    await page.locator("dialog[open] .close").click();
    await settle();
    await page.goBack();
    await settle();
    check(`${tag} a window that was closed leaves no step behind`, (await at()) === "Transactions#transactions", await at());
    await press("Home");
    await settle();
    for (let turn = 0; turn < 6; turn += 1) {
      await page.getByRole("button", { name: turn % 2 ? /^Receive/ : /^Send/ }).first().click();
      await page.waitForTimeout(120);
      await page.keyboard.press("Escape");
      await page.waitForTimeout(120);
    }
    await settle();
    await page.goBack();
    await settle();
    check(`${tag} nor do six of them`, (await at()) === "Transactions#transactions", await at());
    await press("Home");
    await settle();
    await page.getByRole("button", { name: /^Send/ }).first().click();
    await settle();
    await page.keyboard.press("Escape");
    await press("Settings");
    await settle();
    await page.goBack();
    await settle();
    check(`${tag} a window closed and a place pressed at once`, (await at()) === "Home", await at());
    await page.getByRole("button", { name: /^Send/ }).first().click();
    await settle();
    await page.reload();
    await opened();
    await page.goBack();
    await settle();
    check(`${tag} a refresh with a window open leaves no step behind`, (await at()) === "Transactions#transactions", await at());
    await page.goto(`${base}?shell=web&network=main&reading=never#settings`);
    await opened();
    check(`${tag} an address that names a place opens there`, (await at()) === "Settings#settings", await at());
    // Safari's Tab passes buttons by unless its owner set it otherwise
    if (!phone && name === "chromium") {
      const rings = [];
      for (let turn = 0; turn < 6; turn += 1) {
        await page.keyboard.press("Tab");
        rings.push(await page.evaluate(() => { const on = getComputedStyle(document.activeElement); return on.outlineStyle !== "none" && parseFloat(on.outlineWidth) > 0; }));
      }
      check(`${tag} what the keyboard is on is outlined`, rings.every(Boolean), rings.join(" "));
    }
    /* -- a page whose engine is still starting: the locked screen is whole from its first moment -- */
    {
      await page.evaluate(() => localStorage.setItem("dahba.was", "locked"));
      const from = Date.now();
      await page.goto(`${base}?shell=web&network=main&reading=never&engine=slow`);
      await page.locator(".secret input").first().waitFor();
      const link = page.getByRole("button", { name: "Forgot password?" });
      const there = (await link.count()) === 1 && (await link.isVisible());
      const after = Date.now() - from;
      check(`${tag} "Forgot password?" stands with the password box, before the wallet has answered`, there && after < 2500, `${there ? "there" : "not there"} after ${after} ms`);
      const stood = there ? (await link.boundingBox()).y : 0;
      if (there) await link.click();
      const steps = (await page.locator("h1", { hasText: "Forgot password?" }).count()) === 1;
      check(`${tag} and its press opens the steps at once`, steps && Date.now() - from < 2500, `${Date.now() - from} ms`);
      await page.getByRole("button", { name: "Back" }).click();
      await link.waitFor();
      // The wallet answers now: nothing on the screen may move or leave for it
      await page.waitForTimeout(Math.max(0, 3600 - (Date.now() - from)));
      const stays = (await link.count()) === 1 ? (await link.boundingBox()).y : -1;
      check(`${tag} nothing moves when the wallet answers`, stays === stood, `${stood} then ${stays}`);
    }
    check(`${tag} no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${tag} ran to its end`, false, `${error.message.split("\n")[0].slice(0, 200)} (at ${await at().catch(() => "?")})`);
  }
  await browser.close();
}

const named = ["chromium", "webkit"].filter((one) => process.argv.includes(one));
// Each browser at each size is a run of its own, and they go side by side: nearly all of a run is
// waiting for the page, so the four take about as long as one. Every line names its run
await Promise.all((named.length ? named : ["chromium", "webkit"]).flatMap((name) => [run(name, false), run(name, true)]));
await server.close();
console.log(failed ? `${failed} FAILED` : "ALL OK");
process.exit(failed ? 1 : 0);
