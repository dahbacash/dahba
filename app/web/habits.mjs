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
// A private address, to which a payment can carry a note
const PRIVATE = "dahba1zw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4qw508d6qejxtdg4y5r3zarvary0c5xw7kpz6h2m9";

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

// Added to a phone's home screen, the web wallet is an app of its own: the page names what a
// phone asks for, and every file named is there at its size
{
  const page = readFileSync(path.join(app, "web.html"), "utf8");
  const named = ['<link rel="manifest" href="/manifest.webmanifest"', '<link rel="apple-touch-icon" href="/apple-touch-icon.png"', '<meta name="apple-mobile-web-app-capable" content="yes"', '<meta name="mobile-web-app-capable" content="yes"'];
  check("web.html names what a home screen asks for", named.every((one) => page.includes(one)));
  const size = (file) => {
    const png = readFileSync(path.join(app, "web/public", file));
    return `${png.readUInt32BE(16)}x${png.readUInt32BE(20)}`;
  };
  let seen = "";
  let whole = false;
  try {
    const manifest = JSON.parse(readFileSync(path.join(app, "web/public/manifest.webmanifest"), "utf8"));
    const wrong = manifest.icons.filter((icon) => size(icon.src) !== icon.sizes).map((icon) => icon.src);
    const has = (sizes, purpose) => manifest.icons.some((icon) => icon.sizes === sizes && icon.purpose === purpose);
    whole = manifest.display === "standalone" && manifest.start_url === "/" && Boolean(manifest.name && manifest.short_name) && wrong.length === 0 && has("192x192", "any") && has("512x512", "any") && has("512x512", "maskable") && size("apple-touch-icon.png") === "180x180";
    seen = wrong.join(", ");
  } catch (error) {
    seen = error.message;
  }
  check("the home screen's manifest is whole and its icons are their size", whole, seen);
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

/**
 * The camera in Send. A phone's browser has the button and a computer's has none; the camera's
 * picture takes the form's place and the window keeps its size; the address in a QR code held up
 * to it goes into the box; Back, Escape and Cancel give the camera up and leave the window; a
 * camera that is refused says so in the picture's place; and the camera is off whenever its
 * picture is not on screen. The camera is a stand-in that shows the wallet's own Receive code.
 * `own`: with the browser's reader of codes taken away, so the page's reader is the one tried
 * (Safari has none to take away).
 */
async function scans(browser, name, phone, own = false) {
  const tag = `${name}${phone ? ", phone" : ""}${own ? ", the page's own reader" : ""}:`;
  const context = await browser.newContext({ viewport: phone ? { width: 390, height: 780 } : { width: 1100, height: 800 }, hasTouch: phone });
  if (own) await context.addInitScript(() => delete window.BarcodeDetector);
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  const settle = () => page.waitForTimeout(250);
  try {
    await page.goto(`${base}?shell=web&network=main&reading=never`);
    await page.locator("input[type=password]").first().fill(PASSWORD);
    await page.keyboard.press("Enter");
    await page.locator(".nav.active").waitFor();
    await settle();
    const button = page.locator("dialog[open] .form:not([inert] *) .address-input .scan");
    if (!phone) {
      await page.getByRole("button", { name: /^Send/ }).first().click();
      await page.locator("dialog[open] .address-input input").first().waitFor();
      check(`${tag} Send has no camera button where there is no touch screen`, (await button.count()) === 0);
      await context.close();
      return;
    }
    // The code the camera will be shown, and the address in it
    await page.getByRole("button", { name: /^Receive/ }).first().click();
    const code = page.locator("dialog[open] .qr svg").last();
    await code.waitFor();
    await settle();
    const png = (await code.screenshot()).toString("base64");
    const address = "dahba1qrxf48dgrdkjxllxczek3uweuldtan9nanzjsavk0ak9ynwn0zsayjjh7upez";
    await page.locator("dialog[open] .close").click();
    await settle();
    await page.evaluate(async (png) => {
      const code = await createImageBitmap(await (await fetch(`data:image/png;base64,${png}`)).blob());
      const canvas = document.createElement("canvas");
      canvas.width = 640;
      canvas.height = 480;
      const context = canvas.getContext("2d");
      let turn = 0;
      // A picture that changes a little each time, as a camera's does: a still one sends no frames
      const draw = () => {
        context.fillStyle = (turn += 1) % 2 ? "#6f7072" : "#707173";
        context.fillRect(0, 0, 640, 480);
        if (window.cameraSees === "nothing") return;
        context.fillStyle = "#fff";
        context.fillRect(150, 70, 340, 340);
        context.imageSmoothingEnabled = false;
        context.drawImage(code, 170, 90, 300, 300);
      };
      draw();
      setInterval(draw, 60);
      // What the camera sees changes at once: a picture that still held the code a moment after
      // it was taken away was read, and the camera was gone before Back was pressed
      window.cameraShows = (what) => {
        window.cameraSees = what;
        draw();
      };
      window.cameras = [];
      navigator.mediaDevices.getUserMedia = async () => {
        const camera = canvas.captureStream(15);
        window.cameras.push(camera);
        return camera;
      };
    }, png);
    const camerasOff = () => page.evaluate(() => window.cameras.length > 0 && window.cameras.every((camera) => camera.getTracks().every((track) => track.readyState === "ended")));
    const windowSize = async () => {
      const box = await page.locator("dialog[open]").boundingBox();
      return `${Math.round(box.width)}x${Math.round(box.height)}`;
    };
    const picture = page.locator("dialog[open] .scan-view");
    const box = page.locator("dialog[open] .form:not([inert] *) .address-input input");

    // A place to come back to, to see at the end what Back finds
    await page.locator(".nav", { hasText: "Transactions" }).first().click();
    await settle();
    await page.locator(".nav", { hasText: "Home" }).first().click();
    await settle();
    await page.getByRole("button", { name: /^Send/ }).first().click();
    await box.waitFor();
    await settle();
    check(`${tag} Send has the camera button`, (await button.count()) === 1 && (await button.isVisible()));
    const before = await windowSize();
    await page.evaluate(() => window.cameraShows("nothing"));
    await button.click();
    await picture.locator("video").waitFor();
    await settle();
    check(`${tag} the camera's picture takes the form's place and the window keeps its size`, (await windowSize()) === before && !(await box.isVisible()), `${before} then ${await windowSize()}`);
    const lost = await outOfReach(page);
    check(`${tag} with the camera on, nothing is cut off`, lost.length === 0, lost.join(", "));
    await page.evaluate(() => window.cameraShows("code"));
    await picture.waitFor({ state: "detached", timeout: 10000 }).catch(() => {});
    check(`${tag} the address in the code goes into the box`, (await box.inputValue()) === address, await box.inputValue().catch(() => "no box"));
    check(`${tag} and the camera is off`, await camerasOff());
    check(`${tag} the window is the size it was`, (await windowSize()) === before, `${before} then ${await windowSize()}`);

    await page.evaluate(() => window.cameraShows("nothing"));
    await button.click();
    await picture.locator("video").waitFor();
    await settle();
    await page.goBack();
    await settle();
    const after = async () => `${await page.locator("dialog[open]").count()} window, ${await picture.count()} picture, the box ${(await box.isVisible()) ? "seen" : "unseen"}, cameras ${(await camerasOff()) ? "off" : "on"}`;
    const GIVEN_UP = "1 window, 0 picture, the box seen, cameras off";
    check(`${tag} Back gives up the camera and the window stays`, (await after()) === GIVEN_UP, await after());
    await button.click();
    await picture.locator("video").waitFor();
    await settle();
    await page.keyboard.press("Escape");
    await settle();
    check(`${tag} so does Escape`, (await after()) === GIVEN_UP, await after());
    await button.click();
    await picture.locator("video").waitFor();
    await page.locator("dialog[open] > .sheet > header .close").click();
    await settle();
    check(`${tag} the window's cross closes the window, and the camera is off`, (await page.locator("dialog[open]").count()) === 0 && (await camerasOff()));
    await page.goBack();
    await settle();
    const at = await page.evaluate(() => `${document.querySelector(".nav.active")?.innerText.trim() ?? "?"}${location.hash}${document.querySelector("dialog[open]") ? " +window" : ""}`);
    check(`${tag} and none of it leaves a step behind`, at === "Transactions#transactions", at);

    await page.goto(`${base}?shell=web&network=main&reading=never`);
    await page.locator("input[type=password]").first().fill(PASSWORD);
    await page.keyboard.press("Enter");
    await page.locator(".nav.active").waitFor();
    await settle();
    await page.evaluate(() => {
      navigator.mediaDevices.getUserMedia = async () => {
        throw new DOMException("refused", "NotAllowedError");
      };
    });
    await page.getByRole("button", { name: /^Send/ }).first().click();
    await box.waitFor();
    await settle();
    await button.click();
    const said = picture.locator(".note.error");
    await said.waitFor({ timeout: 4000 }).catch(() => {});
    check(`${tag} a camera that is refused says so in the picture's place`, /camera/i.test(await said.innerText().catch(() => "")), await said.innerText().catch(() => "nothing said"));
    await picture.getByRole("button", { name: "Cancel" }).click();
    await settle();
    check(`${tag} and Cancel goes back to the form`, (await picture.count()) === 0 && (await box.isVisible()));
    check(`${tag} no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${tag} the camera's checks ran to their end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await context.close();
}

/**
 * A phone's browser zooms the page in when a box with letters under 16px takes the keyboard, and
 * leaves it zoomed. On a touch screen no box to type into, and no pick, has smaller letters: on
 * the first screens, the locked screen, Send for each coin, Swap and Settings.
 */
async function zooms(browser, name) {
  const tag = `${name}, phone:`;
  const context = await browser.newContext({ viewport: { width: 390, height: 780 }, hasTouch: true });
  const page = await context.newPage();
  const small = () =>
    page.evaluate(() =>
      [...document.querySelectorAll("input:not([type=checkbox]):not([type=radio]), textarea, select")]
        .filter((box) => !box.closest("[inert]") && box.getBoundingClientRect().width > 0)
        .filter((box) => parseFloat(getComputedStyle(box).fontSize) < 16)
        .map((box) => `${box.placeholder || box.getAttribute("aria-label") || box.tagName} ${getComputedStyle(box).fontSize}`),
    );
  const seen = [];
  let at = "the first screen";
  const look = async (where) => {
    at = where;
    seen.push(...(await small()).map((box) => `${where}: ${box}`));
  };
  try {
    await page.goto(`${base}?shell=web&wallet=none&network=main&reading=never`);
    await page.getByRole("button", { name: "Create a new wallet" }).click();
    await page.locator(".secret input").first().waitFor();
    await look("a new wallet");
    await page.goto(`${base}?shell=web&wallet=none&network=main&reading=never`);
    await page.getByRole("button", { name: /restore|seed phrase|already have/i }).first().click();
    await page.locator("textarea").waitFor();
    await look("Restore");
    await page.goto(`${base}?shell=web&network=main&reading=never`);
    await page.locator("input[type=password]").first().waitFor();
    await look("the locked screen");
    await page.locator("input[type=password]").first().fill(PASSWORD);
    await page.keyboard.press("Enter");
    await page.locator(".nav.active").waitFor();
    await page.waitForTimeout(250);
    for (const window of ["Send", "Swap"]) {
      const opens = page.locator(".actions .btn", { hasText: window }).first();
      if (!(await opens.count())) continue;
      at = `opening ${window}`;
      await opens.click();
      await page.locator("dialog[open] .sheet").waitFor();
      await page.waitForTimeout(250);
      await look(window);
      // The note a payment to a private address can carry: its box is there once pressed
      if (window === "Send") {
        at = "opening a note in Send";
        await page.locator("dialog[open] .form:not([inert] *) .address-input input").first().fill(PRIVATE);
        await page.locator("dialog[open] .add-memo").click();
        await page.locator("dialog[open] .memo-input").waitFor();
        await look("Send, a note");
      }
      // The window's other coin, where it has a pick of coins
      const other = page.locator('dialog[open] [aria-label="Coin"] button:not(.on)').first();
      if (await other.isVisible().catch(() => false)) {
        await other.click();
        await page.waitForTimeout(250);
        await look(`${window}, the other coin`);
      }
      await page.keyboard.press("Escape");
      await page.locator("dialog[open]").waitFor({ state: "detached" });
    }
    at = "opening Settings";
    await page.locator(".nav", { hasText: "Settings" }).first().click();
    await page.locator(".item").first().waitFor();
    await look("Settings");
    check(`${tag} no box to type into makes a phone zoom in (letters of 16px or more)`, seen.length === 0, seen.join(" | "));
  } catch (error) {
    check(`${tag} the boxes' letters were all looked at`, false, `after ${at}: ${error.message.split("\n")[0].slice(0, 200)}`);
  }
  await context.close();
}

/**
 * The page and its windows end at the screen's bottom edge, and not past it. Added to an iPhone's
 * home screen the page reaches under the status bar, and iOS often starts it with that strip left
 * out of the height it gives: the bottom bar and every window would stand a status bar's height
 * above the edge, over an empty strip, so the page adds the strip back (`--tall` in web.css). No
 * browser these tests run does what iOS does. What is checked is the
 * other side: in a browser that counts the whole screen, also with a strip under a status bar
 * (Chromium draws one where it is told to), nothing ends above the edge or below it.
 */
async function fills(browser, name) {
  for (const strip of name === "chromium" ? [false, true] : [false]) {
    const what = `${name}, phone${strip ? ", a strip under a status bar" : ""}:`;
    const context = await browser.newContext({ viewport: { width: 390, height: 780 }, hasTouch: true });
    const page = await context.newPage();
    if (strip) await (await context.newCDPSession(page)).send("Emulation.setSafeAreaInsetsOverride", { insets: { top: 62, bottom: 34 } });
    const ends = () =>
      page.evaluate(() => {
        const end = (selector) => Math.round(document.querySelector(selector)?.getBoundingClientRect().bottom ?? -1);
        return `page ${end("html")}, bottom bar ${end(".sidebar")}, window ${end("dialog[open]")}, screen ${innerHeight}`;
      });
    const edge = (seen) => new Set(seen.match(/\d+/g)).size === 1;
    try {
      await page.goto(`${base}?shell=web&network=main&password=none&reading=never`);
      await page.locator(".nav.active").waitFor();
      await page.locator(".actions .btn", { hasText: "Receive" }).first().click();
      await page.locator("dialog[open] .sheet").waitFor();
      await page.waitForTimeout(400);
      const seen = await ends();
      check(`${what} the page, the bottom bar and a window end at the screen's bottom edge`, edge(seen), seen);
    } catch (error) {
      check(`${what} the bottom edge was looked at`, false, error.message.split("\n")[0].slice(0, 200));
    }
    await context.close();
  }
}

/**
 * Pull down to refresh. On a touch screen a finger that drags down from the top of the page
 * brings the coin with it, and letting go past the mark loads the page again, at the place it
 * was: on the wallet's screens and on the locked one. A short pull, a drag upward, a pull in a
 * window over the page and a pull on a list that was scrolled down load nothing. Without a touch
 * screen there is no such thing.
 */
async function pulls(browser, name, phone) {
  const tag = `${name}${phone ? ", phone" : ""}:`;
  const context = await browser.newContext({ viewport: phone ? { width: 390, height: 780 } : { width: 1100, height: 800 }, hasTouch: phone });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  /** A finger down at `from`, dragged to `to` (heights on the screen) on `on`, and lifted: whether the page under it was held still */
  const drag = (from, to, on = ".content") =>
    page.evaluate(
      ([from, to, on]) => {
        const target = document.querySelector(on) ?? document.body;
        const send = (type, y) => {
          const event = new Event(type, { bubbles: true, cancelable: true });
          Object.defineProperty(event, "touches", { value: type === "touchend" ? [] : [{ clientX: 195, clientY: y }] });
          target.dispatchEvent(event);
          return event.defaultPrevented;
        };
        let held = false;
        send("touchstart", from);
        const step = to > from ? 10 : -10;
        for (let y = from + step; step > 0 ? y <= to : y >= to; y += step) held = send("touchmove", y) || held;
        send("touchend", to);
        return held;
      },
      [from, to, on],
    );
  /** Whether the page was loaded again since `stays` */
  const stays = () => page.evaluate(() => (window.stayed = true));
  const loadedAgain = async (within = 900) => {
    await page.waitForFunction(() => !window.stayed, null, { timeout: within }).catch(() => {});
    return !(await page.evaluate(() => window.stayed).catch(() => false));
  };
  const open = async () => {
    await page.locator("input[type=password]").first().fill(PASSWORD);
    await page.keyboard.press("Enter");
    await page.locator(".nav.active").waitFor();
    await page.waitForTimeout(250);
  };
  try {
    await page.goto(`${base}?shell=web&network=main&reading=never`);
    await open();
    if (!phone) {
      await stays();
      await drag(300, 520);
      check(`${tag} without a touch screen a drag down loads nothing`, !(await loadedAgain()) && (await page.locator(".pull").count()) === 0);
      await context.close();
      return;
    }
    await stays();
    await drag(300, 370);
    check(`${tag} a short pull loads nothing, and the coin goes back`, !(await loadedAgain()) && (await page.locator(".pull").evaluate((mark) => mark.style.getPropertyValue("--pulled"))) === "0px");
    check(`${tag} a drag upward is the page's own`, !(await drag(420, 300)) && !(await loadedAgain(400)));
    await page.locator(".actions .btn", { hasText: "Send" }).first().click();
    await page.locator("dialog[open] .sheet").waitFor();
    check(`${tag} a pull in a window over the page loads nothing`, !(await drag(300, 520, "dialog[open] .sheet")) && !(await loadedAgain(400)) && (await page.locator("dialog[open]").count()) === 1);
    await page.keyboard.press("Escape");
    await page.locator("dialog[open]").waitFor({ state: "detached" });
    await page.locator(".nav", { hasText: "Settings" }).first().click();
    await page.waitForTimeout(250);
    await page.setViewportSize({ width: 390, height: 480 });
    const scrolled = await page.evaluate(() => {
      const list = document.querySelector(".content");
      list.scrollTop = 60;
      return list.scrollTop;
    });
    check(`${tag} a list that was scrolled down scrolls back first`, scrolled > 0 && !(await drag(200, 420)) && !(await loadedAgain(400)), `scrolled ${scrolled}`);
    await page.setViewportSize({ width: 390, height: 780 });
    await page.evaluate(() => (document.querySelector(".content").scrollTop = 0));
    await stays();
    const held = await drag(300, 520);
    const again = await loadedAgain(5000);
    check(`${tag} a pull down from the top holds the page still and loads it again`, held && again, `${held ? "held" : "not held"}, ${again ? "loaded" : "not loaded"}`);
    await page.locator("input[type=password]").first().waitFor();
    check(`${tag} at the place it was`, (await page.evaluate(() => location.hash)) === "#settings", await page.evaluate(() => location.hash));
    await stays();
    await drag(300, 520, "body");
    check(`${tag} the locked screen is pulled as well`, await loadedAgain(5000));
    check(`${tag} no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${tag} the pull's checks ran to their end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await context.close();
}

/**
 * A payment's note in Transactions: somebody's own words, so no link however they read, marked
 * with the mouse as any text is (and that leaves it as it was), cut at the line's end, and whole
 * at a press, for a phone has no pointer to rest on it. The stand-in's first row has one.
 */
async function notes(browser, name, phone) {
  const tag = `${name}${phone ? ", phone" : ""}, a payment's note:`;
  const context = await browser.newContext({ viewport: phone ? { width: 390, height: 780 } : { width: 1100, height: 800 }, hasTouch: phone });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message.slice(0, 140)));
  try {
    await page.goto(`${base}?shell=web&network=main&reading=never&memos=shown#transactions`);
    await page.locator("input[type=password]").first().fill(PASSWORD);
    await page.keyboard.press("Enter");
    const note = page.locator(".table .memo .memo-said").first();
    await note.waitFor();
    await page.waitForTimeout(250);
    const whole = () => note.evaluate((one) => one.classList.contains("whole"));
    const cut = () => note.evaluate((one) => one.scrollWidth > one.clientWidth + 1);
    const lines = async () => Math.round((await note.boundingBox()).height / parseFloat(await note.evaluate((one) => getComputedStyle(one).lineHeight)));
    check(`${tag} its words are no link`, (await page.locator(".table .memo a").count()) === 0 && (await note.innerText()).includes("https://"));
    check(`${tag} its words are marked with the mouse`, (await marked(page, note)).startsWith("For the pizza"));
    check(`${tag} and marking them leaves it as it was`, !(await whole()));
    if (phone) check(`${tag} a long one is cut at the line's end`, (await cut()) && (await lines()) === 1);
    await note.click();
    check(`${tag} a press shows it whole`, (await whole()) && !(await cut()) && (await lines()) >= (phone ? 2 : 1), `${await lines()} lines`);
    const wider = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth);
    check(`${tag} and the page is no wider for it`, !wider);
    await note.click();
    check(`${tag} a press again, one line`, !(await whole()) && (await lines()) === 1);
    check(`${tag} no error on the page`, errors.length === 0, errors.join(" | "));
  } catch (error) {
    check(`${tag} its checks ran to their end`, false, error.message.split("\n")[0].slice(0, 200));
  }
  await context.close();
}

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
    /* -- locking: a row of Settings, and no button among the places -- */
    {
      const places = (await page.locator(".nav").allInnerTexts()).map((one) => one.trim()).join(",");
      check(`${tag} no Lock among the places`, places === "Home,Transactions,Settings", places);
      await page.locator(".item", { hasText: "Lock wallet" }).getByRole("button", { name: "Lock" }).click();
      await page.locator(".secret input").first().waitFor({ timeout: 5000 }).catch(() => {});
      check(`${tag} Lock wallet in Settings locks`, (await page.locator(".secret input").count()) === 1 && (await page.locator(".nav").count()) === 0);
      await page.locator(".secret input").first().fill(PASSWORD);
      await page.keyboard.press("Enter");
      await page.locator(".nav.active").waitFor({ timeout: 8000 }).catch(() => {});
      await settle();
      check(`${tag} and the wallet opened again is at Home`, (await at()) === "Home", await at());
      await press("Settings");
      await settle();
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
  await scans(browser, name, phone);
  if (phone) await zooms(browser, name);
  if (phone) await fills(browser, name);
  await pulls(browser, name, phone);
  await notes(browser, name, phone);
  // Chromium reads codes itself: the page's own reader, which an iPhone gets, is tried there too
  if (phone && name === "chromium") await scans(browser, name, phone, true);
  await browser.close();
}

const named = ["chromium", "webkit"].filter((one) => process.argv.includes(one));
// Each browser at each size is a run of its own, and they go side by side: nearly all of a run is
// waiting for the page, so the four take about as long as one. Every line names its run
await Promise.all((named.length ? named : ["chromium", "webkit"]).flatMap((name) => [run(name, false), run(name, true)]));
await server.close();
console.log(failed ? `${failed} FAILED` : "ALL OK");
process.exit(failed ? 1 : 0);
