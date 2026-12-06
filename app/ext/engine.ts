/**
 * The engine's page: a hidden page of the extension that runs the wallet worker (the same worker
 * as the web wallet's). The popup, the side panel and a tab are only screens; each connects here,
 * so there is one wallet, one connection to the node, and a payment being proven goes on when the
 * popup closes.
 *
 * The page lives while the wallet is unlocked or a screen is open. It locks the wallet after a
 * time without a press or a key, and closes itself when it is locked and nobody looks.
 *
 * A switch to the other network starts the worker again in this page, and an open wallet stays
 * open through it: see `switchNetwork`.
 */
import type { Balance, Overview } from "../src/api";
import { sentNow } from "../src/onway";
import { OVERVIEW, SET_TEST_NETWORK, pickTestNetwork, target, withNetwork } from "../web/network";
import { AUTO_LOCK, lockDue } from "./settings";

type FromWorker =
  | { type: "ready"; threads: boolean }
  | { type: "failed"; error: string }
  | { type: "answer"; id: number; ok: boolean; value: unknown }
  | { type: "event"; event: string; payload: unknown };
type FromScreen = { type: "ask"; id: number; command: string; args?: Record<string, unknown> } | { type: "active" } | { type: "known" };
type Port = chrome.runtime.Port;

/** Told to every screen when the wallet was made, unlocked or locked, by any of them or by the clock */
const STATUS_CHANGED = "status-changed";
/** The background worker's line: it asks for a connected website, and is no screen */
const SITE_LINE = "dahba-wallet-site";
/** What the wallet engine tells when anything it shows changed */
const WALLET_CHANGED = "wallet-changed";
/** Told to every screen when the wallet runs the other network now: each loads itself again, as a page of the web wallet does */
const NETWORK_CHANGED = "network-changed";
/** The pages of connected sites are told of changes at most this often */
const SITES_TOLD_EVERY = 1_000;
/** Something is being sent: the wallet is not locked under these */
const SENDING = ["send", "combine", "trade", "launch", "payout"];
/** A locked wallet with no screen open keeps its page this long, for a popup that is opened again at once */
const LINGER = 20_000;
const CLOCK = 5_000;

const threads = typeof SharedArrayBuffer !== "undefined" && self.crossOriginIsolated === true;

const screens = new Set<Port>();
/** The background worker's lines, each open for one question of a site's */
const siteLines = new Set<Port>();
const waiting = new Map<number, { port?: Port; id: number; command: string; args?: Record<string, unknown>; done?: (ok: boolean) => void }>();
let next = 1;
let started: { type: "ready"; threads: boolean } | { type: "failed"; error: string } | undefined;
let unlocked = false;
/**
 * The password the wallet was opened with, for as long as it is open. It is in this page's memory
 * and nowhere else, and it is gone at a lock: with it the wallet is opened again when the worker
 * starts again on the other network, so that a switch does not ask for it.
 */
let held: string | undefined;
/** The worker is starting again on the other network, for the screen that asked: what is asked meanwhile waits for it */
let switching: { port: Port; id: number } | undefined;
/** The wallet's public address, as the last overview said it. The window that asks before a site is
 *  connected reads it here: the worker can take a long while to answer while it reads the chain. */
let address = "";
let active = Date.now();
/** Payments being proven or sent: the wallet is not locked under them */
let paying = 0;
let closing: ReturnType<typeof setTimeout> | undefined;
/** Whether a page of a connected site is open, as the background worker says. Only then is it told of changes. */
let watched = false;
let tellingSites: ReturnType<typeof setTimeout> | undefined;

function say(port: Port, message: unknown) {
  try {
    port.postMessage(message);
  } catch {
    // The screen closed meanwhile
  }
}

function tell(event: string, payload: unknown = null) {
  for (const port of screens) say(port, { type: "event", event, payload });
}

/** The open pages of connected sites hear that something changed, through the background worker, and read again */
function tellSites() {
  if (!watched || tellingSites) return;
  tellingSites = setTimeout(() => {
    tellingSites = undefined;
    void chrome.runtime.sendMessage({ type: WALLET_CHANGED }).catch(() => undefined);
  }, SITES_TOLD_EVERY);
}

function ask(command: string, args: Record<string, unknown> | undefined, from?: { port: Port; id: number }, done?: (ok: boolean) => void) {
  const id = next++;
  waiting.set(id, { port: from?.port, id: from?.id ?? 0, command, args, done });
  if (SENDING.includes(command)) paying++;
  if (!switching) worker.postMessage({ type: "ask", id, command, args });
}

/** With the wallet locked and no screen open there is nothing to run */
function settle() {
  clearTimeout(closing);
  if (screens.size > 0 || unlocked) return;
  closing = setTimeout(() => {
    if (screens.size === 0 && !unlocked) window.close();
  }, LINGER);
}

function lock() {
  ask("lock", undefined, undefined, () => undefined);
}

/** The worker started, or could not */
function begun(data: { type: "ready"; threads: boolean } | { type: "failed"; error: string }) {
  started = data;
  for (const port of [...screens, ...siteLines]) say(port, data);
}

/**
 * The worker runs the other network (or could not start on it), and the wallet is open on it if
 * `opened`. What was asked meanwhile is asked now, the screen that pressed the switch gets its
 * answer, and every screen loads itself again.
 */
function switched(data: { type: "ready"; threads: boolean } | { type: "failed"; error: string }, opened: boolean) {
  const asker = switching;
  switching = undefined;
  if (!opened) {
    unlocked = false;
    held = undefined;
  }
  begun(data);
  for (const [id, asked] of waiting) {
    if (data.type === "ready") worker.postMessage({ type: "ask", id, command: asked.command, args: asked.args });
    else {
      waiting.delete(id);
      if (asked.port) say(asked.port, { type: "answer", id: asked.id, ok: false, value: data.error });
    }
  }
  if (asker) say(asker.port, { type: "answer", id: asker.id, ok: true, value: null });
  tell(NETWORK_CHANGED);
  tellSites();
  settle();
}

function heard({ data }: MessageEvent<FromWorker>) {
  if (data.type === "ready" || data.type === "failed") {
    if (!switching) return begun(data);
    if (data.type === "failed" || held === undefined) return switched(data, false);
    // Opened with the password it was open with, before any screen hears that it started
    const id = next++;
    const args = { password: held };
    waiting.set(id, { id: 0, command: "unlock", args, done: (ok) => switched(data, ok) });
    worker.postMessage({ type: "ask", id, command: "unlock", args });
    return;
  }
  if (data.type === "event") {
    if (data.event === WALLET_CHANGED) tellSites();
    return tell(data.event, data.payload);
  }
  const asked = waiting.get(data.id);
  if (!asked) return;
  waiting.delete(data.id);
  if (SENDING.includes(asked.command)) paying--;
  // The screens say "On its way" until a block has it. Noted here as well, for a payment whose
  // popup was closed while it was proven: the screen that asked is then not there to note it.
  if (data.ok && asked.command === "send" && typeof data.value === "string" && asked.args) {
    sentNow({ id: data.value, amount: String(asked.args.amount), from: asked.args.from as Balance, own: asked.args.to === undefined, time: Date.now() });
  }
  if (data.ok && asked.command === "overview") address = (data.value as Overview).public_address;
  if (data.ok && asked.command === "create_wallet") address = "";
  if (data.ok && (asked.command === "create_wallet" || asked.command === "unlock" || asked.command === "lock")) {
    unlocked = asked.command !== "lock";
    held = unlocked && typeof asked.args?.password === "string" ? asked.args.password : undefined;
    active = Date.now();
    if (asked.command === "create_wallet") void chrome.runtime.sendMessage({ type: "wallet-made" }).catch(() => undefined);
    tell(STATUS_CHANGED);
    tellSites();
    settle();
  }
  asked.done?.(data.ok);
  const value = data.ok && asked.command === OVERVIEW ? withNetwork(data.value, running) : data.value;
  if (asked.port) say(asked.port, { type: "answer", id: asked.id, ok: data.ok, value });
}

function broke(event: ErrorEvent) {
  const failed = { type: "failed" as const, error: event.message || "The wallet could not start." };
  if (switching) return switched(failed, false);
  started = failed;
  for (const port of screens) say(port, started);
}

/** The network this page's wallet runs: the one picked when the page or its worker last started */
let running = target();

/** A worker with the wallet engine, on the network that is run */
function launch(): Worker {
  const made = new Worker(new URL("../web/worker.ts", import.meta.url), { type: "module", name: "dahba-wallet" });
  made.addEventListener("message", heard);
  made.addEventListener("error", broke);
  made.postMessage({ type: "start", ...running, threads, cores: navigator.hardwareConcurrency || 1 });
  return made;
}

let worker = launch();

/**
 * Goes to the other network: the pick is kept, and the wallet starts again on it.
 *
 * An open wallet stays open. Its worker is ended and a new one started in this same page, on the
 * picked network, and opened with the password this page holds while the wallet is open. The
 * screens are told when that is done and load themselves again; what they ask meanwhile waits.
 *
 * A locked wallet has nothing to keep open: this page closes, the screens hear that the wallet is
 * gone, and their next question makes a new page, which runs the picked network.
 */
function switchNetwork(port: Port, id: number, on: boolean) {
  if (paying > 0) return say(port, { type: "answer", id, ok: false, value: "A payment is being sent. Switch when it is done." });
  if (switching) return say(port, { type: "answer", id, ok: false, value: "The wallet is switching already." });
  try {
    pickTestNetwork(on);
  } catch (error) {
    return say(port, { type: "answer", id, ok: false, value: String((error as Error)?.message ?? error) });
  }
  if (target().network === running.network) return say(port, { type: "answer", id, ok: true, value: null });
  if (!unlocked || held === undefined) {
    say(port, { type: "answer", id, ok: true, value: null });
    // After the answer is on its way: a page that closes at once takes it along
    setTimeout(() => window.close(), 50);
    return;
  }
  switching = { port, id };
  worker.terminate();
  started = undefined;
  address = "";
  running = target();
  worker = launch();
}

/** One of the extension's own pages or its background worker, and not its file in a website's page */
function own(sender: chrome.runtime.Sender | undefined): boolean {
  const home = chrome.runtime.getURL("");
  return sender?.id === chrome.runtime.id && sender.tab?.id === undefined && [sender.url, sender.origin && `${sender.origin}/`].some((from) => from?.startsWith(home));
}

/** The background worker asks for a connected site. It is no screen: it does not keep the wallet open or its page alive. */
function siteLine(port: Port) {
  say(port, { type: "hello" });
  if (started) say(port, started);
  port.onMessage.addListener((message: FromScreen) => {
    if (message.type !== "ask") return;
    if (started?.type === "failed") return say(port, { type: "answer", id: message.id, ok: false, value: started.error });
    ask(message.command, message.args, { port, id: message.id });
  });
  port.onDisconnect.addListener(() => {
    siteLines.delete(port);
    for (const asked of waiting.values()) if (asked.port === port) asked.port = undefined;
  });
}

chrome.runtime.onConnect.addListener((port) => {
  if (port.name !== "dahba-wallet" && port.name !== SITE_LINE) return;
  // Only the extension's own pages. Its file in a website's page (`site.ts`) is the extension too,
  // as the browser counts it, and nothing in a website's page gets to ask the engine.
  if (port.name === SITE_LINE) {
    if (!own(port.sender)) return port.disconnect();
    siteLines.add(port);
    return siteLine(port);
  }
  if (port.sender?.id !== chrome.runtime.id || !(port.sender.url ?? "").startsWith(chrome.runtime.getURL(""))) return port.disconnect();
  screens.add(port);
  clearTimeout(closing);
  // Opening the wallet counts as using it
  active = Date.now();
  say(port, { type: "hello" });
  if (started) say(port, started);
  port.onMessage.addListener((message: FromScreen) => {
    if (message.type === "active") {
      active = Date.now();
      return;
    }
    // What this page knows without asking the worker
    if (message.type === "known") return say(port, { type: "known", unlocked, address });
    if (message.type !== "ask") return;
    // Before the look at whether the engine started: a test network that cannot be reached must not keep the wallet on it
    if (message.command === SET_TEST_NETWORK) return switchNetwork(port, message.id, Boolean(message.args?.on));
    if (started?.type === "failed") return say(port, { type: "answer", id: message.id, ok: false, value: started.error });
    ask(message.command, message.args, { port, id: message.id });
  });
  port.onDisconnect.addListener(() => {
    screens.delete(port);
    for (const asked of waiting.values()) if (asked.port === port) asked.port = undefined;
    settle();
  });
});

// The clock on the wall, and not a timer of the full length: a timer stands still while the
// computer sleeps, and the wallet would stay open that much longer after it wakes
setInterval(() => {
  if (!unlocked || paying > 0) return;
  if (lockDue(active)) lock();
}, CLOCK);

// A shorter time picked in Settings counts from the last press, at once
window.addEventListener("storage", (event: StorageEvent) => {
  if (event.key === AUTO_LOCK && unlocked && paying === 0 && lockDue(active)) lock();
});

// The background worker says when the first page of a connected site opens and when the last is gone
chrome.runtime.onMessage.addListener((message, sender) => {
  if (own(sender) && message?.type === "site-watch") watched = message.on === true;
});
void chrome.runtime.sendMessage<{ on?: boolean }>({ type: "site-watching" }).then(
  (answer) => (watched = answer?.on === true),
  () => undefined,
);

// Should every screen be gone before the engine ever started
settle();
