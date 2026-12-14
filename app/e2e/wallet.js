// Drives the whole app from inside its own window: the real screens on the real backend, on the
// local test network. The test build runs this once the page has loaded (see run.sh beside it).
// The line `const PHASE = ...; const EXPECT = ...;` is put in front of it by run.sh.
//
// Phases: "fresh" (first launch to a locked and reopened wallet), "reopen" (the same data folder
// after the app was quit), "restore" (another folder, the wallet brought back from its words, and
// mining with no end), "network" (the switch to the public test network and back, in the open
// window; it has its own way to be started), "forgot" (a folder of its own: a locked wallet is
// replaced through "Forgot password?").
(async () => {
  // This window is driven by a script: it shows newer screens at the script's press, never by itself (`atRest` in src/App.tsx)
  window.dahbaDriven = true;
  const say = (line) => window.__TAURI_INTERNALS__.invoke("plugin:event|emit", { event: "e2e-report", payload: String(line) });
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const PASSWORD = "correct horse battery";

  /* ---------- watching every frame for blinks ---------- */

  const blinks = [];
  let mark = "start";
  let frames = 0;
  {
    const ids = new WeakMap();
    const history = new Map();
    let next = 0;
    const describe = (element) => {
      const own = [...element.childNodes].filter((node) => node.nodeType === 3).map((node) => node.data.trim()).join(" ");
      const name = typeof element.className === "string" && element.className ? "." + element.className.trim().replace(/\s+/g, ".") : "";
      return `${element.tagName.toLowerCase()}${name}${own ? ` "${own.slice(0, 40)}"` : ""}`;
    };
    const frame = () => {
      frames += 1;
      const now = performance.now();
      for (const element of document.querySelectorAll("#root *, dialog, dialog *")) {
        if (element.closest("svg") && element.tagName !== "svg") continue;
        // The moving part of a running bar, the ring of a button at work, the strip the window is dragged by, and a field that is being pointed at
        if (element.matches(".bar > i, .ring, .titlebar, .missed, .missed *, .check, .check *")) continue;
        let id = ids.get(element);
        if (id === undefined) ids.set(element, (id = next++));
        const style = getComputedStyle(element);
        const rect = element.getBoundingClientRect();
        const hidden = style.visibility !== "visible" || Number(style.opacity) < 0.05 || rect.width === 0;
        const own = [...element.childNodes].filter((node) => node.nodeType === 3).map((node) => node.data).join("|");
        // A soft dip that stays above three fifths is not counted
        const depth = Number(style.opacity) >= 0.6 ? 4 : Math.round(Number(style.opacity) * 4);
        const look = hidden ? "hidden" : `o${depth} ${own} ${style.color} ${style.backgroundColor}`;
        const place = hidden ? "" : `${Math.round(rect.x)},${Math.round(rect.y)},${Math.round(rect.width)},${Math.round(rect.height)}`;
        const past = history.get(id) ?? [];
        const last = past[past.length - 1];
        if (last && last.look === look && last.place === place) continue;
        // Back to a look it had before, after less than 450 ms of looking like anything else
        const index = past.findLastIndex((entry) => entry !== last && entry.look === look && entry.place === place);
        const left = index >= 0 ? past[index + 1] : undefined;
        if (last && left && now - left.t < 450) blinks.push(`${mark}: ${describe(element)} was "${last.look}" at ${last.place} for ${Math.round(now - left.t)} ms`);
        past.push({ t: now, look, place });
        if (past.length > 12) past.shift();
        history.set(id, past);
      }
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  }

  /* ---------- hands and eyes ---------- */

  const until = async (what, test, ms = 30000) => {
    const start = Date.now();
    for (;;) {
      const value = test();
      if (value) return value;
      if (Date.now() - start > ms) throw new Error(`waited ${ms / 1000} s for ${what}`);
      await sleep(40);
    }
  };
  const all = (selector, root = document) => [...root.querySelectorAll(selector)];
  const one = (selector, root = document) => root.querySelector(selector);
  const text = (element) => (element ? element.textContent.replace(/\s+/g, " ").trim() : "");
  const withText = (selector, wanted, root = document) => all(selector, root).find((element) => (wanted instanceof RegExp ? wanted.test(text(element)) : text(element) === wanted));
  // A person does not press twice within half a second. The script does not either: its own haste
  // would read as a blink.
  const PACE = 650;
  const press = async (selector, wanted, root = document) => {
    const element = await until(`${selector} "${wanted}"`, () => withText(selector, wanted, root), 10000);
    if (element.disabled) throw new Error(`"${wanted}" cannot be pressed`);
    element.click();
    await sleep(PACE);
  };
  /** Receive's Private switch, set on or off */
  const receivePrivately = async (on) => {
    const turn = await until("Receive's Private switch", () => one("dialog .private-line .switch"), 10000);
    if (turn.checked !== on) turn.click();
    await sleep(PACE);
  };
  /** Receive's small mark that puts another address in the place of the one shown */
  const newAddress = async () => {
    const mark = await until("the New address mark", () => one('dialog button[aria-label="New address"]:not(:disabled)'), 10000);
    mark.click();
    await sleep(PACE);
  };
  const type = async (input, value) => {
    const kind = input instanceof HTMLTextAreaElement ? HTMLTextAreaElement : HTMLInputElement;
    Object.getOwnPropertyDescriptor(kind.prototype, "value").set.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    await sleep(PACE);
  };
  const sizes = (was, is) => `${was} px became ${is} px`;
  const number = (shown) => Number(String(shown).replace(/,/g, "").replace(/[^\d.]/g, ""));
  const same = (a, b) => Math.abs(a - b) < 1e-7;
  const check = (condition, what) => {
    if (!condition) throw new Error(what);
  };
  const dialog = () => one("dialog[open]");
  const go = async (place) => {
    await press(".nav", place);
    await sleep(600);
  };
  /** Locks the wallet: a row of Settings, and no button among the places */
  const lock = async () => {
    await go("Settings");
    await press(".item .btn", "Lock");
  };
  const fact = (label) => text(one("b", all(".facts .item").find((row) => text(one("span", row)) === label)));
  // The whole figure is written on each, whether the screen shows it whole or in short (8.4B)
  const exact = (element) => Number(element?.dataset.exact ?? "");
  const balance = (index) => exact(all(".balance .amount")[index]);
  const note = (root = document) => text(one(".note", root));
  const mine = async (label, said) => {
    await go("Mining");
    await press(".btn", label);
    await until(`"${said}"`, () => text(one(".card.column .note")) === said, 120000);
  };
  /** Waits for the wallet to have read the chain up to its last block: the figures then stand still. */
  const settled = async () => {
    await go("Settings");
    await until("the wallet to be up to date", () => fact("Wallet") === "Up to date", 60000);
    await sleep(700);
  };

  /**
   * Mines a block at a time until Home shows what `landed` asks for. A payment is in one block and
   * counted by the next, and two private payments sent together go into two blocks, so the number
   * of blocks it takes is not fixed.
   */
  const confirmed = async (what, landed) => {
    for (let blocks = 1; blocks <= 6; blocks++) {
      await mine("Mine 1 block", "Mined 1 block");
      await settled();
      await go("Home");
      if (landed()) return blocks;
    }
    throw new Error(`six blocks later, still no ${what}`);
  };

  // A payment reads "On its way" until a block has it. On the local test network no one mines
  // but this app, so the block is mined here, behind the open window, through the backend.
  const landedAs = async (title) => {
    // The window says "Sending" or "Moving" from the press, while the payment is made behind it
    // (the end the window shows, not the unseen one its form holds for its height)
    await until("the payment to go out", () => one("dialog .sheet > .form > .done") && !["Sending", "Moving"].includes(text(one("dialog h1"))), 180000);
    const reads = () => text(one("dialog h1"));
    for (let blocks = 0; reads() !== title; blocks++) {
      if (reads() !== "On its way") throw new Error(`the window reads "${reads()}", not "On its way" or "${title}"`);
      if (blocks === 12) throw new Error(`twelve blocks later the window still reads "On its way", not "${title}"`);
      await window.__TAURI_INTERNALS__.invoke("mine", { blocks: 1 });
      for (let waited = 0; waited < 5000 && reads() !== title; waited += 100) await sleep(100);
    }
  };

  let failed = false;
  const step = async (name, run) => {
    if (failed) return;
    mark = name;
    try {
      const result = await run();
      await say(`ok   ${name}${result ? `: ${result}` : ""}`);
    } catch (error) {
      failed = true;
      await say(`FAIL ${name}: ${error.message} | on screen: ${text(dialog() ?? one(".content") ?? one(".center")).slice(0, 300)}`);
    }
  };

  const facts = {};
  await say(`phase ${PHASE}`);

  /* ---------- newer screens without a new program ---------- */

  // For a copy that asks a test address for updates, where newer screens for its own version are
  // on offer (see screens.mjs beside this). Screens from a pack carry a mark on the page:
  // <html data-pack="1">. EXPECT = { from, to } names the mark at the start and at the end ("" is
  // the screens the program was built with). When they differ, the sidebar must offer a small
  // update and one press must show the newer screens, with the app running on. A pack whose page
  // never comes up is marked "broken": the app has to drop it by itself for the built-in screens.
  if (PHASE === "screens") {
    const invoke = window.__TAURI_INTERNALS__.invoke;
    const marked = document.documentElement.dataset.pack || "";
    if (marked === "broken") {
      await say("SHOWN the screens that do not come up");
      return;
    }
    if (!(await invoke("status")).has_wallet) {
      await invoke("create_wallet", { phrase: await invoke("new_seed_phrase", { words: 12 }), password: "" });
      await say("ok   a wallet was made");
      location.reload();
      return;
    }
    const pressed = sessionStorage.getItem("e2e-pressed") === "1";
    if (marked === EXPECT.to && (pressed || EXPECT.from === EXPECT.to)) {
      await step(`the screens are "${marked}"${pressed ? " after the press" : " from the start"}`, async () => {
        await until("the open wallet", () => one(".sidebar"), 30000);
        await say("     the wallet is open");
        const now = await invoke("check_for_update");
        await say(`     asked for updates: ${JSON.stringify(now)}`);
        check(!now.small && !now.available, `an update is still on offer: ${JSON.stringify(now)}`);
        await sleep(1500);
        check(!one(".nav.update"), "the sidebar still offers an update");
        return `nothing more on offer, node at block ${(await invoke("overview")).blocks ?? "?"}`;
      });
      await say(failed ? "DONE with a failure" : "DONE all passed");
      return;
    }
    if (pressed || marked !== EXPECT.from) {
      await say(`FAIL the screens are "${marked}", ${pressed ? `after the press they were to be "${EXPECT.to}"` : `at the start they were to be "${EXPECT.from}"`}`);
      await say("DONE with a failure");
      return;
    }
    await step("newer screens are offered", async () => text(await until("Update now in the sidebar", () => withText(".nav.update", "Update now"), 60000)));
    await step("Settings calls it a small update", async () => {
      await go("Settings");
      const row = all(".item").find((item) => text(one(".name", item)) === "Updates");
      check(note(row) === "A small update is ready", `the Updates row says "${note(row)}"`);
      return note(row);
    });
    if (failed) {
      await say("DONE with a failure");
      return;
    }
    // The page is loaded anew right after the press, and this script with it
    sessionStorage.setItem("e2e-pressed", "1");
    await say("PRESSING");
    withText(".nav.update", "Update now").click();
    return;
  }

  /* ---------- a newer version of the app ---------- */

  // For a copy that carries an older version number and asks a test address for updates (see
  // update.sh beside this). The offer shows in the open wallet, so a wallet is made through the
  // backend first. Then the sidebar must offer the newer version, and one press must fetch it,
  // put it in place and reopen the app. The newer app is a normal build that runs no script, so
  // this report ends just before the press: update.sh looks at what is installed afterwards.
  // With EXPECT = { refused: true } the file on offer is one the app must not take, and the
  // sidebar has to say so.
  if (PHASE === "update") {
    const invoke = window.__TAURI_INTERNALS__.invoke;
    if (!(await invoke("status")).has_wallet) {
      await invoke("create_wallet", { phrase: await invoke("new_seed_phrase", { words: 12 }), password: "" });
      await say("ok   a wallet was made");
      location.reload();
      return;
    }
    await step("the newer version is offered", async () => text(await until("Update now in the sidebar", () => withText(".nav.update", "Update now"), 60000)));
    await step("Settings names it", async () => {
      await go("Settings");
      const row = all(".item").find((item) => text(one(".name", item)) === "Updates");
      check(/^Dahba \d+\.\d+\.\d+ is ready$/.test(note(row)), `the Updates row says "${note(row)}"`);
      return note(row);
    });
    if (EXPECT && EXPECT.refused) {
      await step("a file that must not be taken is refused", async () => {
        await press(".nav.update", "Update now");
        const said = await until("the sidebar to say why", () => text(one(".sidebar .note.error")), 120000);
        check(withText(".nav.update", "Update now"), "the offer is not back");
        return said;
      });
      await say(failed ? "DONE with a failure" : "DONE all passed");
      return;
    }
    // Said before the press: a small file is in place and the app closed before anything after it could be said
    await say(failed ? "DONE with a failure" : "PRESSING");
    if (!failed) withText(".nav.update", "Update now").click();
    return;
  }
  // The app takes the newer version without a press (update.sh, `itself`). A wallet without a
  // password is made through the backend and left to mine with no end, and nothing is pressed in
  // the window: update.sh looks for the newer version in the app's place and for its mining.
  // With EXPECT = { password } the wallet has that password, and is shut in the newer app.
  if (PHASE === "itself") {
    const invoke = window.__TAURI_INTERNALS__.invoke;
    if (!(await invoke("status")).has_wallet) {
      await invoke("create_wallet", { phrase: await invoke("new_seed_phrase", { words: 12 }), password: (EXPECT && EXPECT.password) || "" });
      await say("ok   a wallet was made");
      location.reload();
      return;
    }
    void invoke("mine", { blocks: 0 }).catch(() => undefined);
    await say("WAITING");
    return;
  }
  /* ---------- the switch to the test network ---------- */

  // run.sh starts this phase with E2E_NETWORK=settings: the app runs the network its settings
  // name, which in a new data folder is the main one. Nothing of it reaches the real network: the
  // folder's peer.txt names a node nobody answers at, and its peer-testnet.txt a test network's
  // node on this machine. The switch happens in the open window: the app does not start again,
  // and this script, which a new page would end, runs on through every press. (In a folder
  // without those two files the nodes join the real networks through Tor, and the same holds.)
  if (PHASE === "network") {
    const invoke = window.__TAURI_INTERNALS__.invoke;
    if (!(await invoke("status")).has_wallet) {
      // With a password: a wallet that is open stays open through the switch, and nothing below
      // types the password. One that came back locked never shows its screens.
      await invoke("create_wallet", { phrase: await invoke("new_seed_phrase", { words: 12 }), password: "correct horse battery" });
      await say("ok   a wallet was made, with a password");
      location.reload();
      return;
    }
    await until("the wallet's screens", () => one(".total"), 60000);
    // The frame's words, without how far a syncing wallet is ("Syncing 43%, 2 min left")
    const frame = () => text(one(".status")).replace(/ \d+%[\s\S]*$/, "");
    const row = () => all(".item").find((item) => text(one(".name", item)).startsWith("Testnet"));
    const first = (await invoke("overview")).public_address;
    // The open wallet's own screens: put up anew, as after a lock, they would be other elements
    const wallet = one(".sidebar");
    /** After a press: the app is on the network, in the same window, with the wallet open */
    const on = async (name, pressedAt) => {
      const test = name === "Testnet";
      // The backend answers once it is on the network; asked again should it answer from the one it left
      let overview;
      for (const start = Date.now(); ; await sleep(40)) {
        overview = await invoke("overview").catch(() => null);
        if (overview && overview.network === name) break;
        if (Date.now() - start > 90000) throw new Error(`waited 90 s for the app to be on ${name}`);
      }
      const took = Math.round(performance.now() - pressedAt);
      check(overview.test_network === test, `the app says test network: ${overview.test_network}`);
      check((await invoke("status")).unlocked, "the wallet is locked");
      check(wallet && document.contains(wallet), "the wallet's screens were put up anew");
      check(test ? /^dahbatest1/.test(overview.public_address) : overview.public_address === first, `its address is ${overview.public_address}, and was ${first}`);
      await until(`the frame to name ${name}`, () => (test ? /estnet$/ : /^(?!.*estnet)/).test(frame()), 60000);
      return `${took} ms, the frame says "${frame()}"`;
    };
    await step("a new wallet is on the main network", async () => {
      const overview = await invoke("overview");
      check(overview.network === "Mainnet" && overview.test_network === false, `the app says "${overview.network}"`);
      check(/^dahba1/.test(first), `its address is ${first}`);
      return frame();
    });
    // Twice there and back: the second time each network's node starts on files it had open before
    for (const round of [1, 2]) {
      await step(`${round}: the switch in Settings goes to Testnet, in the open window`, async () => {
        await go("Settings");
        const toggle = one("input.switch", await until("the Testnet row", row));
        check(!toggle.checked, "the switch is on");
        await sleep(round === 1 ? 2500 : 0);
        const pressedAt = performance.now();
        toggle.click();
        const said = await on("Testnet", pressedAt);
        await until("Settings to stay the page, its switch on", () => one("input.switch", row())?.checked, 3000);
        return said;
      });
      await step(`${round}: a press on the frame's network word leads back to Mainnet`, async () => {
        one("button.status").click();
        const back = await until("the button of the other network", () => withText(".network-pick button", "Switch to Mainnet"));
        const pressedAt = performance.now();
        back.click();
        const said = await on("Mainnet", pressedAt);
        await until("the pick to close", () => !one(".network-pick"), 5000);
        await until("the switch in Settings to go off", () => row() && !one("input.switch", row()).checked, 3000);
        return said;
      });
    }
    await say(`frames watched: ${frames}`);
    for (const blink of [...new Set(blinks)]) await say(`BLINK ${blink}`);
    await say(failed ? "DONE with a failure" : "DONE all passed");
    return;
  }
  // A password that was forgotten, in a folder of its own: run.sh <app> forgot <folder> <report>.
  // The wallet is made through the backend, with a password, and locked; from there on every
  // press is on the screens.
  if (PHASE === "forgot") {
    const invoke = window.__TAURI_INTERNALS__.invoke;
    const NEW_PASSWORD = "another horse battery";
    if (!(await invoke("status")).has_wallet) {
      await invoke("create_wallet", { phrase: await invoke("new_seed_phrase", { words: 12 }), password: PASSWORD });
      await say("ok   a wallet was made, with a password");
      location.reload();
      return;
    }
    let first;
    await step("the locked screen offers it, and going back leaves the wallet as it was", async () => {
      await until("the wallet's screens", () => one(".total"), 60000);
      first = (await invoke("overview")).public_address;
      await lock();
      await until("the lock screen", () => one(".hero") && !one(".total"), 10000);
      await press(".forgot", "Forgot password?");
      await until("the two ways on", () => withText(".btn", "Restore with seed phrase") && withText(".btn", "Create a new wallet"));
      check(text(one(".hero h1")) === "Forgot password?", `the heading reads "${text(one(".hero h1"))}"`);
      await press(".btn", "Restore with seed phrase");
      await press(".back", "Back");
      await press(".back", "Back");
      await until("the lock screen again", () => withText(".btn", "Unlock"), 10000);
      await type(one("input"), PASSWORD);
      await press(".btn", "Unlock");
      await until("Home", () => one(".total"), 60000);
      check((await invoke("overview")).public_address === first, "going back changed the wallet");
    });
    await step("a new wallet takes its place, once the box says so", async () => {
      await lock();
      await until("the lock screen", () => one(".hero") && !one(".total"), 10000);
      await press(".forgot", "Forgot password?");
      await press(".btn", "Create a new wallet");
      await until("the words", () => all(".words span").length === 12);
      const [password, again] = all(".pair input");
      await type(password, NEW_PASSWORD);
      await type(again, NEW_PASSWORD);
      const [wrote, replace] = all(".check input");
      check(replace && /^Replace the wallet on this computer/.test(text(replace.parentElement)), "there is no box that says the wallet is replaced");
      wrote.click();
      await press(".btn", "Create wallet");
      check(one(".check.missed") && !one(".total"), "the unticked box was let through");
      check((await invoke("status")).has_wallet && !(await invoke("status")).unlocked, "the wallet was touched before the box was ticked");
      // The box that was missed is drawn anew, to move once more: it is another element now
      all(".check input")[1].click();
      await press(".btn", "Create wallet");
      await until("Home", () => one(".total"), 60000);
      const now = (await invoke("overview")).public_address;
      check(now !== first, "the wallet is the one of before");
      return `${first.slice(0, 16)}... gave way to ${now.slice(0, 16)}...`;
    });
    await step("the password of before opens nothing, the new one does", async () => {
      await lock();
      await until("the lock screen", () => one(".hero") && !one(".total"), 10000);
      await type(one("input"), PASSWORD);
      await press(".btn", "Unlock");
      const wrong = await until("a refusal", () => one(".note.error") && note(), 20000);
      await type(one("input"), NEW_PASSWORD);
      await press(".btn", "Unlock");
      await until("Home", () => one(".total"), 60000);
      return `"${wrong}"`;
    });
    await say(failed ? "DONE with a failure" : "DONE all passed");
    return;
  }
  // The web view's storage is shared with the owner's own copy of the app: put the remembered
  // Receive pick back at the end, whatever the steps set it to. Two more picks are set aside for
  // the run and put back at the end: the kinds the owner left out of his Transactions list (the
  // steps count on a list that shows every kind but the quiet one), and whether his Send starts
  // on Private (the steps count on a switch that starts on, and a run that fails leaves it off).
  const receivePick = localStorage.getItem("dahba.receive");
  const SET_ASIDE = ["dahba.transactions.2", "dahba.transactions", "dahba.send.private"];
  const asidePicks = SET_ASIDE.map((key) => localStorage.getItem(key));
  for (const key of SET_ASIDE) localStorage.removeItem(key);
  // (said, so that a run that is stopped before its end leaves what to put back by hand)
  if (asidePicks.some((pick) => pick !== null)) await say(`     picks set aside for the run: ${JSON.stringify(asidePicks)}`);
  await until("the first screen", () => one(".hero") || one(".total"), 60000);

  /* ---------- first launch ---------- */

  if (PHASE === "fresh" || PHASE === "restore") {
    await step("first screen", async () => {
      check(text(one(".hero h1")) === "DAHBA", "no name on the first screen");
      check(all(".box .btn").length === 2, "two buttons expected");
      return all(".box .btn").map(text).join(" / ");
    });
  }

  if (PHASE === "restore") {
    await step("restore from the words, no password", async () => {
      await press(".btn", "I already have a wallet");
      // A phrase of another length is turned away before anything is asked of the wallet
      await type(await until("the words box", () => one("textarea")), `${EXPECT.phrase} ${EXPECT.phrase}`);
      await press(".btn", "Restore wallet");
      await until("a refusal of 24 words", () => one(".note.error") && note() === "A seed phrase has 12 words.", 10000);
      // (twelve words, none of them a seed phrase's: one more or less would be the refusal above)
      await type(one("textarea"), "not a real phrase at all but twelve words long it is");
      await press(".btn", "Restore wallet");
      const refused = await until("a refusal of wrong words", () => one(".note.error") && note() !== "A seed phrase has 12 words." && note(), 10000);
      await type(one("textarea"), EXPECT.phrase);
      await press(".btn", "Restore wallet");
      await until("Home", () => one(".total"), 60000);
      await go("Settings");
      check(!withText(".item .name", "Lock wallet"), "a wallet without a password shows no Lock");
      await go("Home");
      return `wrong words say "${refused}"`;
    });
    await step("the restored wallet has the same first addresses", async () => {
      await press(".actions .btn", "Receive");
      await until("the Receive window", dialog);
      await receivePrivately(false);
      const open = text(one(".address"));
      await receivePrivately(true);
      const hidden = text(one(".address"));
      one(".close").click();
      check(open === EXPECT.publicAddress, `public address ${open} is not ${EXPECT.publicAddress}`);
      check(hidden === EXPECT.privateAddress, `private address ${hidden} is not ${EXPECT.privateAddress}`);
    });
    await step("seed phrase shows without a password", async () => {
      await go("Settings");
      check(!one(".item input[type=password]"), "no password field expected");
      await press(".item .btn", "Show");
      await until("the words", () => one(".words"));
      check(all(".words span").map(text).join(" ") === EXPECT.phrase, "the words shown are not the ones restored from");
    });
    // Mining with no end, the way "Start mining" runs on the main network. For as long as it
    // lasts the computer is asked not to go to sleep by itself. What the system has is read from
    // outside at the two AWAKE lines (run.ps1 asks Windows; on a Mac the backend's own test of
    // starting and stopping does).
    await step("mining with no end, then stopped", async () => {
      const mining = window.__TAURI_INTERNALS__.invoke("mine", { blocks: 0 });
      await sleep(500);
      await say("AWAKE mining");
      await sleep(5000);
      await window.__TAURI_INTERNALS__.invoke("stop_mining");
      const found = await mining;
      await say("AWAKE stopped");
      await sleep(4000);
      check(found > 0, "no block was found");
      return `${found} blocks`;
    });
  }

  if (PHASE === "fresh") {
    await step("create: 12 words, the same ones after going back, the box must be ticked", async () => {
      await press(".btn", "Create a new wallet");
      await until("the words", () => all(".words span").length === 12);
      const first = all(".words span").map(text).join(" ");
      check(!one(".setup .segments"), "the words come in more than one length");
      // Words already written down stay the wallet's words: going back makes no new ones
      await press(".back", "Back");
      await press(".btn", "Create a new wallet");
      await until("the words again", () => all(".words span").length === 12);
      facts.phrase = all(".words span").map(text).join(" ");
      check(facts.phrase === first, "going back made new words");
      check(new Set(facts.phrase.split(" ")).size > 8, "words repeat");
      await press(".btn", "Create wallet");
      check(one(".check.missed") && !one(".total"), "the unticked box was let through");
    });
    await step("create: password rules", async () => {
      one(".check input").click();
      const [password, again] = all(".pair input");
      await type(password, "short");
      await type(again, "short");
      await press(".btn", "Create wallet");
      const short = await until("a refusal of a short password", () => one(".note.error") && note());
      await type(password, PASSWORD);
      await type(again, PASSWORD + "x");
      await press(".btn", "Create wallet");
      const different = await until("a refusal of two different passwords", () => one(".note.error") && note() !== short && note());
      await type(again, PASSWORD);
      await press(".btn", "Create wallet");
      // Home stands before the wallet's first figures are there, with nothing in their place: a
      // slow machine takes longer than a moment for them, so the figure itself is waited for
      await until("Home with its figures", () => one(".total.figure"), 60000);
      await sleep(600);
      return `"${short}" / "${different}"`;
    });
    await step("empty wallet", async () => {
      // The figures of Home keep their two decimals, so that they hold still while mining
      check(/^0(\.00)? ?DAH$/.test(text(one(".total"))), `total reads ${text(one(".total"))}`);
      check(!one(".tr") && !one(".empty"), "Home lists transactions");
      await go("Transactions");
      check(text(one(".empty")) === "No transactions yet", "the empty list of transactions says something else");
      await go("Home");
      check(all(".nav").map(text).join(",") === "Home,Transactions,Mining,Settings", `sidebar: ${all(".nav").map(text)}`);
      return `network line: ${text(one(".status"))}`;
    });
    await step("first addresses", async () => {
      await press(".actions .btn", "Receive");
      await until("the Receive window", dialog);
      // The remembered pick lives in the web view's storage, which every copy of the app on this
      // Mac shares, the owner's own copy included. So it may start on either, and is left as found.
      const startedPrivate = one("dialog .private-line .switch").checked;
      check(!one("dialog .segments"), "Receive has a pick of Public and Private beside its switch");
      await receivePrivately(false);
      facts.publicAddress = text(one(".address"));
      check(/^dahbasim1q/.test(facts.publicAddress), `public address: ${facts.publicAddress}`);
      check(one(".qr svg"), "no QR code");
      const height = dialog().getBoundingClientRect().height;
      await receivePrivately(true);
      facts.privateAddress = text(one(".address"));
      check(/^dahbasim1z/.test(facts.privateAddress), `private address: ${facts.privateAddress}`);
      check(Math.abs(dialog().getBoundingClientRect().height - height) < 0.01, "the window changed size between the two addresses");
      await receivePrivately(startedPrivate);
      one(".close").click();
      await until("the window to close", () => !dialog());
    });
    await step("send with nothing in the wallet", async () => {
      await press(".actions .btn", "Send");
      await until("the Send window", dialog);
      await press("dialog .btn", "Send");
      check(all("dialog input.missed").length === 2, "the two empty fields are not marked");
      await type(one("dialog input.mono"), facts.privateAddress);
      await type(one("dialog .amount-input input"), "5");
      const refused = await until("a refusal", () => one("dialog .note.error") && note(dialog()), 10000);
      dialog().dispatchEvent(new Event("cancel", { cancelable: true }));
      await until("Escape to close the window", () => !dialog());
      return `"${refused}"`;
    });
    await step("mine 200 blocks", async () => {
      // The chain's figures are in Settings, the mining in its own place
      await go("Settings");
      const before = number(fact("Blocks"));
      await go("Mining");
      const flips = [];
      const watcher = new MutationObserver(() => flips.push(text(one(".status"))));
      watcher.observe(one(".status"), { childList: true, subtree: true, characterData: true });
      const start = Date.now();
      withText(".btn", "Mine 200 blocks").click();
      await sleep(0);
      check(withText(".btn", "Mine 1 block").disabled, "a second mining can be started while one runs");
      await until("Mined 200 blocks", () => text(one(".card.column .note")) === "Mined 200 blocks", 180000);
      const took = Date.now() - start;
      await settled();
      watcher.disconnect();
      check(number(fact("Blocks")) >= before + 200, `blocks: ${fact("Blocks")}`);
      const changes = flips.filter((value, index) => value !== flips[index - 1]);
      check(changes.length <= 2, `the network line changed ${changes.length} times: ${changes.join(" > ")}`);
      return `${took} ms, blocks ${fact("Blocks")}, network line changes: ${changes.length}`;
    });
    await step("mine 1 block", async () => {
      const before = number(fact("Blocks"));
      await go("Mining");
      await press(".btn", "Mine 1 block");
      await until("Mined 1 block", () => text(one(".card.column .note")) === "Mined 1 block", 60000);
      await go("Settings");
      await until("one more block", () => number(fact("Blocks")) === before + 1, 10000);
    });
    await step("home after mining", async () => {
      await settled();
      await go("Transactions");
      facts.reward = exact(one(".tr .amt"));
      check(text(one(".tr .what")) === "Mined", "rows of Mined expected");
      check(all(".tr").length >= 198, `${all(".tr").length} rows in Transactions`);
      const rows = all(".tr").length;
      await go("Home");
      check(!one(".tr"), "Home lists transactions");
      check(balance(0) === 0, `public balance: ${balance(0)}`);
      check(balance(1) >= 198 * facts.reward, `private balance ${balance(1)} is under 198 rewards of ${facts.reward}`);
      check(same(exact(one(".total")), balance(1)), "the total is not the private balance");
      return `reward ${facts.reward}, ${rows} rows`;
    });
    await step("move 250 from private to public", async () => {
      await go("Home");
      const before = balance(1);
      await press(".actions .btn", "Move");
      await until("the Move window", dialog);
      check(/^Private.*Public/.test(text(one("dialog .segments button.on"))), `starts on: ${text(one("dialog .segments button.on"))}`);
      const height = dialog().getBoundingClientRect().height;
      await press("dialog .btn", "Move");
      check(one("dialog input.missed"), "the empty amount is not marked");
      await type(one("dialog .amount-input input"), "250");
      const rows = () => all("dialog .lines .row").map((row) => text(row.lastElementChild));
      await until("the fee", () => rows()[0], 10000);
      const [fee, total] = rows().map(number);
      check(same(total, 250 + fee), `total ${total} is not 250 + ${fee}`);
      await press("dialog .btn", "Move");
      await landedAs("Moved");
      check(text(one("dialog h1")) === "Moved" && text(one("dialog .sum")) === "250 DAH", `says: ${text(one("dialog h1"))} ${text(one("dialog .sum"))}`);
      check(Math.abs(dialog().getBoundingClientRect().height - height) < 0.01, `the window changed size when the payment went out: ${sizes(height, dialog().getBoundingClientRect().height)}`);
      check(text(one("dialog .copy")).length > 10, "no transaction id");
      await press("dialog .btn", "Done");
      await until("the window to close", () => !dialog());
      const blocks = await confirmed("250 in the public balance", () => balance(0) === 250);
      await go("Transactions");
      const row = all(".tr").find((each) => text(one(".what", each)) === "Moved to public");
      check(row && exact(one(".amt", row)) === 250, "no Moved to public row of 250");
      // Picked by its kind, it is the list: the mined blocks are out of the way
      await press(".picks .segments button", "Moved");
      await until("only what was moved", () => all(".tr").length === 1 && text(one(".tr .what")) === "Moved to public");
      check(text(one(".picks .segments button.on")) === "Moved", "the pick is not lit");
      await press(".picks .segments button", "Sent");
      await until("nothing sent yet", () => text(one(".table .empty")) === "No transactions of this kind");
      await press(".picks .segments button", "All");
      await until("every kind again", () => all(".tr").some((each) => text(one(".what", each)) === "Mined"));
      await go("Home");
      return `fee ${fee}, counted after ${blocks} blocks`;
    });
    await step("send 40 from public to a private address, with its refusals", async () => {
      const before = balance(0);
      await press(".actions .btn", "Send");
      await until("the Send window", dialog);
      // One balance and one switch: no pick of which balance pays. Private is on until it is switched off.
      check(!one("dialog .segments") && one("dialog .privacy .switch")?.checked === true, "Send has no Private switch that starts on");
      one("dialog .privacy .switch").click();
      await until("private switched off", () => one("dialog .privacy .switch").checked === false);
      const height = dialog().getBoundingClientRect().height;
      const [address, amount] = [one("dialog input.mono"), one("dialog .amount-input input")];
      await type(address, "nonsense");
      await type(amount, "40");
      const invalid = await until("a refusal of a wrong address", () => one("dialog .note.error") && note(dialog()), 10000);
      await sleep(PACE);
      await type(address, facts.privateAddress);
      await until("the fee", () => !one("dialog .note.error") && text(all("dialog .lines .row")[0].lastElementChild), 10000);
      check(text(one("dialog .field .kind-name")) === "Private", "a private address is not marked as one");
      // More than both balances hold: an amount the public one lacks is no refusal, the private one sends it over
      await type(amount, "99999999999");
      const short = await until("a refusal of too much", () => one("dialog .note.error") && note(dialog()), 10000);
      await sleep(PACE);
      await type(amount, "40");
      await until("the fee", () => !one("dialog .note.error") && text(all("dialog .lines .row")[0].lastElementChild), 10000);
      const fee = number(text(all("dialog .lines .row")[0].lastElementChild));
      check(Math.abs(dialog().getBoundingClientRect().height - height) < 0.01, `the window changed size while it was filled in: ${sizes(height, dialog().getBoundingClientRect().height)}`);
      await press("dialog .btn", "Send");
      await landedAs("Sent");
      check(text(one("dialog h1")) === "Sent" && text(one("dialog .sum")) === "40 DAH", `says: ${text(one("dialog h1"))} ${text(one("dialog .sum"))}`);
      check(Math.abs(dialog().getBoundingClientRect().height - height) < 0.01, `the window changed size when the payment went out: ${sizes(height, dialog().getBoundingClientRect().height)}`);
      await press("dialog .btn", "Done");
      const blocks = await confirmed(`public balance of ${before} - 40 - ${fee}`, () => same(balance(0), before - 40 - fee));
      return `fee ${fee}, counted after ${blocks} blocks; "${invalid}" / "${short}"`;
    });
    await step("send 10 from private to a public address, Enter straight after typing", async () => {
      const before = balance(0);
      await press(".actions .btn", "Send");
      await until("the Send window", dialog);
      // The switch is as it was left, off, and goes back on
      check(one("dialog .privacy .switch").checked === false, "the Private switch did not stay off");
      one("dialog .privacy .switch").click();
      await until("private switched on", () => one("dialog .privacy .switch").checked === true);
      await type(one("dialog input.mono"), facts.publicAddress);
      await type(one("dialog .amount-input input"), "10");
      one("dialog form").requestSubmit();
      await landedAs("Sent");
      // A press beside the window closes it too
      dialog().dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
      await until("the window to close", () => !dialog());
      const blocks = await confirmed(`public balance of ${before} + 10`, () => same(balance(0), before + 10));
      return `counted after ${blocks} blocks`;
    });
    await step("new addresses", async () => {
      await press(".actions .btn", "Receive");
      await until("the Receive window", dialog);
      await receivePrivately(false);
      const publicBefore = text(one(".address"));
      // The word says how it is private and switches nothing
      one("dialog .private-line .info").click();
      await sleep(PACE);
      check(one("dialog .private-line .switch").checked === false && text(one(".address")) === publicBefore, "the word Private switched the address");
      check(/private address/.test(text(one("dialog .info-text"))), "the word Private says nothing of itself");
      await newAddress();
      await until("another public address", () => text(one(".address")) !== publicBefore, 10000);
      await receivePrivately(true);
      const privateBefore = text(one(".address"));
      await newAddress();
      await until("another private address", () => text(one(".address")) !== privateBefore, 10000);
      one(".close").click();
      await sleep(300);
      // The window opens again on the address it showed last
      await press(".actions .btn", "Receive");
      await until("the Receive window", dialog);
      check(one("dialog .private-line .switch").checked === true, "Receive did not remember Private");
      await receivePrivately(false);
      one(".close").click();
      await until("the window to close", () => !dialog());
    });
    await step("settings: seed phrase and mining key", async () => {
      await go("Settings");
      const height = one(".list").getBoundingClientRect().height;
      await press(".item .btn", "Show");
      check(one(".item .secret.missed"), "the empty password is not marked");
      await type(one(".item input"), "a wrong password");
      await press(".item .btn", "Show");
      const wrong = await until("a refusal", () => text(one(".item .note.error")), 10000);
      check(one(".list").getBoundingClientRect().height === height, "the list changed size when the password was refused");
      await type(one(".item input"), PASSWORD);
      await press(".item .btn", "Show");
      await until("the words", () => one(".words"), 10000);
      check(all(".words span").map(text).join(" ") === facts.phrase, "the words shown are not the ones the wallet was made with");
      await press(".item .btn", "Hide");
      check(!one(".words"), "the words are still there");
      await press(".item .btn", "Show", all(".item")[1]);
      const key = await until("the mining key", () => text(one(".item .copy")), 10000);
      check(/^dahbaminesim1/.test(key), `mining key: ${key}`);
      await press(".item .btn", "Hide");
      return `"${wrong}"`;
    });
    await step("settings: combining is off, as this folder's settings say, and is done by hand", async () => {
      check(!one(".switch").checked, "combining is switched on");
      const pieces = () => number(text(one(".note", withText(".item", /^Mined coins/))));
      await until("the row for combining by hand", () => withText(".item", /^Mined coins/), 5000);
      const before = pieces();
      check(before > 11, `${before} pieces`);
      await press(".item .btn", /^Combine \d+$/);
      await until("the combining to be sent", () => !withText(".item .btn", /^Combine \d+$/).disabled, 180000);
      check(!text(one(".item .note.error")), `combining said: ${text(one(".item .note.error"))}`);
      // Eleven pieces become one, and every block mined meanwhile is a new piece
      for (let blocks = 1; ; blocks++) {
        await mine("Mine 1 block", "Mined 1 block");
        await settled();
        await go("Settings");
        if (pieces() <= before - 10 + blocks) break;
        check(blocks < 6, `six blocks later there are ${pieces()} pieces, there were ${before}`);
      }
      check(!one(".switch").checked, "the switch went on by itself");
      return `${before} pieces became ${pieces()}`;
    });
    await step("lock and unlock", async () => {
      await go("Home");
      const [open, hidden, rows] = [balance(0), balance(1), all(".tr").length];
      await lock();
      await until("the lock screen", () => one(".hero") && !one(".total"), 10000);
      await press(".btn", "Unlock");
      check(one(".secret.missed"), "the empty password is not marked");
      await type(one("input"), "a wrong password");
      await press(".btn", "Unlock");
      const wrong = await until("a refusal", () => one(".note.error") && note(), 20000);
      await type(one("input"), PASSWORD);
      await press(".btn", "Unlock");
      await until("Home with its figures", () => one(".total.figure"), 60000);
      await sleep(800);
      check(balance(0) === open && balance(1) === hidden && all(".tr").length === rows, "the figures changed across the lock");
      facts.public = open;
      facts.private = hidden;
      return `"${wrong}", public ${open}, private ${hidden}`;
    });
    await step("what the next launch must show", async () => {
      await settled();
      await go("Home");
      facts.public = balance(0);
      facts.private = balance(1);
      await go("Settings");
      facts.blocks = number(fact("Blocks"));
      await say(`FACTS ${JSON.stringify(facts)}`);
    });
  }

  if (PHASE === "reopen") {
    await step("unlock after the app was quit", async () => {
      check(one(".hero") && text(one(".hero h1")) === "Welcome back", "the app did not open on its lock screen");
      await type(one("input"), PASSWORD);
      await press(".btn", "Unlock");
      await until("Home", () => one(".total"), 60000);
      await settled();
      check(number(fact("Blocks")) === EXPECT.blocks, `blocks ${fact("Blocks")}, not ${EXPECT.blocks}`);
      await go("Home");
      check(same(balance(0), EXPECT.public) && same(balance(1), EXPECT.private), `balances ${balance(0)} / ${balance(1)}, not ${EXPECT.public} / ${EXPECT.private}`);
      await go("Settings");
      check(!one(".switch").checked, "combining was switched on by a restart");
      return `public ${EXPECT.public}, private ${EXPECT.private}, blocks ${EXPECT.blocks}`;
    });
    await step("a payment after the restart", async () => {
      await go("Home");
      const before = balance(0);
      await press(".actions .btn", "Move");
      await until("the Move window", dialog);
      await press("dialog .segments button", /^Public.*Private/);
      await type(one("dialog .amount-input input"), "25");
      await press("dialog .btn", "Move");
      await landedAs("Moved");
      await press("dialog .btn", "Done");
      const blocks = await confirmed(`25 gone from the public balance of ${before}`, () => balance(0) < before - 25 && balance(0) > before - 26);
      return `counted after ${blocks} blocks`;
    });
  }

  mark = "end";
  await sleep(1200);
  if (receivePick === null) localStorage.removeItem("dahba.receive");
  else localStorage.setItem("dahba.receive", receivePick);
  SET_ASIDE.forEach((key, i) => (asidePicks[i] === null ? localStorage.removeItem(key) : localStorage.setItem(key, asidePicks[i])));
  await say(`frames watched: ${frames}`);
  for (const blink of [...new Set(blinks)]) await say(`BLINK ${blink}`);
  await say(failed ? "DONE with a failure" : "DONE all passed");
})();
