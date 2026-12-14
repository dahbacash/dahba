/**
 * What the app tells Dahba about itself while "Share diagnostics" is on in Settings: that it was
 * opened, what was done in it and whether that went through, the errors it showed, and mining as a
 * start, a stop and one line a day. It is what a person's problem is looked up by, under the
 * support code Settings shows.
 *
 * What is never told:
 * - the seed phrase, a password, a key, a balance;
 * - the amount, the receiver or the transaction of a payment that touches the private balance.
 *   Such a payment is told as "a private payment went through" or "failed, and why", with how
 *   long it took, and in a browser how long it waited for its proofs and for blocks and how fast
 *   the device makes a proof. Nothing in a report says which transaction on the chain it was;
 * - an internet address. The server that takes this in keeps the country and the provider's name
 *   and not the address (see its own description).
 *
 * A payment between public addresses is on the chain for anyone to read, and is told as it is
 * there: amount, receiver, transaction.
 *
 * Nothing waits on it and nothing depends on it: a report that cannot be sent is dropped.
 */

import { listen } from "@tauri-apps/api/event";
import { DIAGNOSTICS } from "./desks";

const CODE = "dahba.support-code";
const OFF = "dahba.diagnostics-off";
const OPENED = "dahba.diagnostics-opened";

/** The letters of a support code: no I, L, O or U, so that it is read out without mistakes */
const LETTERS = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

const APP = location.protocol === "chrome-extension:" ? "extension" : __WEB__ ? "web" : /Windows/.test(navigator.userAgent) ? "windows" : "mac";

function kept(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function keep(key: string, value: string | null) {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    // A browser that keeps nothing: the code is a new one at each opening
  }
}

let code = "";

/** The code this install is known by: made at random the first time it is needed, and the same from then on */
export function supportCode(): string {
  if (code) return code;
  const had = kept(CODE);
  if (had && had.length === 10 && [...had].every((letter) => LETTERS.includes(letter))) return (code = had);
  const random = crypto.getRandomValues(new Uint8Array(10));
  code = [...random].map((byte) => LETTERS[byte % 32]).join("");
  keep(CODE, code);
  return code;
}

/** The code as it is shown and read out: K7Q2M-X9PRT */
export function shownCode(): string {
  const all = supportCode();
  return `${all.slice(0, 5)}-${all.slice(5)}`;
}

/** Whether the switch in Settings is on. It is, until it is switched off. */
export function sharing(): boolean {
  return kept(OFF) !== "1";
}

export function setSharing(on: boolean) {
  keep(OFF, on ? null : "1");
  if (!on) drop();
}

/**
 * Where reports go. A released app has one place. The screens run for development or by a test
 * report nowhere, unless the address bar names a place on this computer (`?diagnostics=`).
 */
const DOOR: string | null = (() => {
  if (import.meta.env.DEV) {
    const asked = new URLSearchParams(location.search).get("diagnostics");
    return asked && /^http:\/\/(127\.0\.0\.1|localhost):\d+$/.test(asked) ? asked : null;
  }
  // A browser driven by a test, or the page served from this computer: not a person's wallet
  if (navigator.webdriver || /^(localhost|127\.0\.0\.1)$/.test(location.hostname)) return null;
  return DIAGNOSTICS;
})();

/** The network the wallet is on, once it said so; and whether that is the one that lives on this computer only */
let network = "";
let local = false;

type Row = Record<string, string | number | boolean | null | undefined>;
const waiting: { events: Row[]; errors: Row[]; mining: Row[] } = { events: [], errors: [], mining: [] };
const WAITING_AT_MOST = 120;
/** Rows wait this long for others to go with them */
const TOGETHER = 4000;
let timer: ReturnType<typeof setTimeout> | undefined;

function drop() {
  waiting.events = [];
  waiting.errors = [];
  waiting.mining = [];
}

const telling = () => DOOR !== null && sharing() && !local;

function add(list: keyof typeof waiting, row: Row) {
  if (!telling()) return;
  opened();
  if (waiting[list].length >= WAITING_AT_MOST) waiting[list].shift();
  waiting[list].push({ at: Date.now(), ...row });
  timer ??= setTimeout(post, TOGETHER);
}

/** The system and, in a browser, the browser: "macOS", "Chrome 131 on Android" */
function system(): string {
  const agent = navigator.userAgent;
  const on = /iPhone|iPod/.test(agent) ? "iPhone" : /iPad/.test(agent) ? "iPad" : /Android/.test(agent) ? "Android" : /Windows/.test(agent) ? "Windows" : /CrOS/.test(agent) ? "ChromeOS" : /Mac OS X/.test(agent) ? "macOS" : /Linux/.test(agent) ? "Linux" : "";
  if (APP === "mac" || APP === "windows") return on;
  const [, name, version] = /(Edg|OPR|Firefox|FxiOS|CriOS|Chrome|Version)\/(\d+)/.exec(agent) ?? [];
  const browser = { Edg: "Edge", OPR: "Opera", FxiOS: "Firefox", CriOS: "Chrome", Version: "Safari" }[name ?? ""] ?? name ?? "";
  const brave = "brave" in navigator ? "Brave" : browser;
  return [brave && `${brave} ${version ?? ""}`.trim(), on].filter(Boolean).join(" on ");
}

function zone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone ?? "";
  } catch {
    return "";
  }
}

function post() {
  timer = undefined;
  if (!telling() || !(waiting.events.length || waiting.errors.length || waiting.mining.length)) return drop();
  // The day's first opening says, in a browser, how the wallet's engine runs there
  const events = APP === "web" ? waiting.events.map((row) => (row.kind === "open" && row.detail === undefined ? { ...row, detail: engine() } : row)) : waiting.events;
  const body = JSON.stringify({ install: supportCode(), app: APP, version: __APP_VERSION__, system: system(), language: navigator.language ?? "", zone: zone(), network, ...waiting, events });
  drop();
  // "text/plain" is sent without the browser asking the server first. `keepalive`: it still goes
  // out when the window is closed right after.
  void fetch(DOOR!, { method: "POST", headers: { "content-type": "text/plain" }, body, keepalive: body.length < 60_000, credentials: "omit", referrerPolicy: "no-referrer" }).catch(() => undefined);
}

/**
 * How a browser runs the wallet's engine: proofs on several cores, or on one where the browser
 * would not share memory between workers, which makes each proof take three times as long and
 * nothing proven ahead of the press. With the cores the browser says it has.
 */
function engine(): string {
  const kind = { threads: "on several cores", single: "on one core" }[document.documentElement.dataset.engine ?? ""] ?? "not started yet";
  return `engine ${kind}, ${navigator.hardwareConcurrency || "?"} cores told`;
}

/** Once a day, and once more after a newer version: that the app was opened */
function opened() {
  const mark = `${new Date().toISOString().slice(0, 10)} ${__APP_VERSION__}`;
  if (kept(OPENED) === mark) return;
  keep(OPENED, mark);
  waiting.events.push({ at: Date.now(), kind: "open" });
}

/** An address anyone can look up: the network's word, a 1, and a body that starts with q. Everything else counts as private. */
const isPublic = (address: unknown) => typeof address === "string" && /^dahba[a-z]*1q[a-z0-9]+$/.test(address.trim());

/**
 * What an error says, without what it must not carry: an address becomes "<address>", an internet
 * address "<ip>". `figures`: every number goes too, for an error about a private payment.
 */
export function plain(error: unknown, figures = false, most = 400): string {
  return plainly(error, figures, figures, most);
}

/** `plain`, and with `ids` a transaction's name (64 hex digits) is taken out as well */
function plainly(error: unknown, figures: boolean, ids: boolean, most: number): string {
  let said = typeof error === "string" ? error : error instanceof Error ? `${error.name}: ${error.message}` : String(error);
  said = said
    .replace(/\bdahba[a-z]*1[a-z0-9]{20,}/g, "<address>")
    .replace(/\b[a-z2-7]{56}\.onion\b/g, "<onion>")
    .replace(/\b[0-9a-f]{64}\b/gi, (id) => (ids ? "<id>" : id))
    .replace(/\b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?\b/g, "<ip>")
    .replace(/\[?(?:[0-9a-f]{1,4}:){3,7}[0-9a-f]{1,4}\]?(?::\d+)?|\[[0-9a-f:]*::[0-9a-f:]*\](?::\d+)?/gi, "<ip>");
  if (figures) said = said.replace(/\d[\d,]*(?:\.\d+)?/g, "#");
  return said.slice(0, most);
}

/** The same error from the same place is told once in ten minutes, with how often it came */
const AGAIN_AFTER = 600_000;
const errorsTold = new Map<string, { at: number; times: number }>();

function tellError(origin: string, message: string, more: Row = {}) {
  const key = `${origin}\n${message}`;
  const now = Date.now();
  const told = errorsTold.get(key);
  if (told && now - told.at < AGAIN_AFTER) {
    told.times += 1;
    return;
  }
  if (errorsTold.size > 200) errorsTold.clear();
  errorsTold.set(key, { at: now, times: 0 });
  add("errors", { origin, message, times: 1 + (told?.times ?? 0), ...more });
}

/** The last lines of the app's own log of warnings, where the app has one (on a computer): for a thing that failed */
let tail: (<T>(command: string) => Promise<T>) | null = null;
async function logTail(hidden: boolean): Promise<string | undefined> {
  if (__WEB__ || !tail) return undefined;
  try {
    const lines = await tail<string>("log_tail");
    // The node's warnings can name the transaction it refused: not beside a private payment
    return typeof lines === "string" && lines ? plainly(lines, false, hidden, 4000) : undefined;
  } catch {
    // A program from before it had this
    return undefined;
  }
}

/**
 * How long the parts of the private payment that was just sent took in this browser, as its
 * engine counted them: what it waited for after the press (its proofs, and blocks between its
 * transactions), how long the key and one proof take to make here, and how fast each core is.
 * Times alone.
 */
async function took(): Promise<string | undefined> {
  if (!tail) return undefined;
  try {
    const times = await tail<{ proofs?: number; blocks?: number; key?: number | null; proof?: number | null; cores?: number[] } | null>("took");
    if (!times) return undefined;
    const whole = (time: unknown) => (typeof time === "number" && Number.isFinite(time) ? Math.round(time) : undefined);
    const said: [string, number | string | undefined][] = [
      ["proofs", whole(times.proofs)],
      ["blocks", whole(times.blocks)],
      ["key", whole(times.key)],
      ["proof", whole(times.proof)],
      ["cores", Array.isArray(times.cores) && times.cores.length ? times.cores.slice(0, 16).map(whole).join(" ") : undefined],
    ];
    const told = said
      .filter(([, time]) => time !== undefined)
      .map(([name, time]) => `${name} ${time}`)
      .join(", ");
    // Beside how the engine runs (`dataset.engine`): what a test of the page reads
    document.documentElement.dataset.took = told;
    return told;
  } catch {
    // An engine from before it counted
    return undefined;
  }
}

/**
 * The commands whose refusals are a person's own slip (a wrong password) or say words of a seed
 * phrase, and the ones that only get work done ahead, which an app from before them refuses: never told
 */
const SILENT = new Set(["unlock", "seed_phrase", "new_seed_phrase", "log_tail", "touched", "screens_ready", "warm_up", "token_coins_ahead", "swap_ahead", "took"]);
/** The commands that are done for a person, as against asked over and over: each is one row */
const DONE = new Set(["send", "token_send", "swap", "combine", "create_wallet", "install_update", "set_test_network"]);

type Args = Record<string, unknown> | undefined;

/**
 * How many transactions each payment that was priced takes, by the payment's own fields: a
 * payment is priced (`quote`, `token_quote`) before it is sent
 */
const priced = new Map<string, number>();
const paymentKey = (args: Args) => [args?.token, args?.from, args?.to, args?.amount].map((field) => (typeof field === "string" ? field : "")).join("\n");
/** Of each swap priced lately, whether what it takes comes out of the private balance too (its price says what it brings over first, and from where) */
const swapsPrivately = new Map<string, boolean>();
const swapKey = (args: Args) => [args?.token, args?.side, args?.amount].map((field) => (typeof field === "string" ? field : "")).join("\n");

/** Whether the wallet being made is one restored from its seed phrase: said by the screen right before it is made */
let restoring = false;
export function walletIs(restored: boolean) {
  restoring = restored;
}

/** Telling never gets in the way of the app: what goes wrong in it is let go */
function quietly(tell: () => void) {
  try {
    tell();
  } catch {
    // Nothing is told
  }
}

function done(command: string, args: Args, ms: number, ok: boolean, result: unknown) {
  const text = (value: unknown) => (typeof value === "string" || typeof value === "number" ? String(value) : undefined);
  let row: Row;
  switch (command) {
    case "send":
    case "token_send": {
      const own = args?.to === undefined || args?.to === null;
      // A payment from the public balance takes what that lacks out of the private one first, as
      // a transaction of its own: then it touches the private balance too. Its price said so
      // (more than one transaction); a payment whose price was not seen counts as one that did.
      const brings = priced.get(paymentKey(args)) !== 1;
      // A token names the balance it is paid from only when that is the private one, or a move
      const hidden = own || args?.from === "private" || !isPublic(args?.to) || brings;
      row = { kind: own ? "move" : "send", private: hidden, asset: command === "send" ? "DAH" : text(args?.token) };
      // Which transaction it was is told of a payment between public addresses alone: a private
      // one's would tie this install to it
      if (!hidden) Object.assign(row, { tx: ok ? text(result) : undefined, amount: text(args?.amount), receiver: text(args?.to), detail: text(args?.note) });
      else row.detail = own ? (args?.from === "private" ? "to public" : "to private") : args?.from === "private" ? "from private" : !isPublic(args?.to) ? "to a private address" : "takes from private too";
      break;
    }
    case "swap": {
      const traded = (ok ? result : null) as { id?: string; tokens?: string; coins?: string } | null;
      // As with a payment: one that takes out of the private balance too says no amount and no
      // transaction, and one whose price was not seen counts as one that does
      const hidden = swapsPrivately.get(swapKey(args)) !== false;
      row = { kind: "swap", private: hidden, side: text(args?.side), asset: text(args?.token) };
      if (!hidden) Object.assign(row, { amount: text(args?.amount), tx: text(traded?.id), detail: traded ? `tokens ${traded.tokens}, coins ${traded.coins}` : `least ${text(args?.least) ?? ""}` });
      else row.detail = "takes from private";
      break;
    }
    case "combine":
      row = { kind: "combine", private: true };
      break;
    case "create_wallet":
      // The phrase and the password are never looked at here
      row = { kind: restoring ? "wallet_restored" : "wallet_new", detail: args?.replace ? "in place of the one that was here" : undefined };
      break;
    case "install_update":
      row = { kind: "update" };
      break;
    default:
      row = { kind: "network_switch", detail: args?.on ? "to Testnet" : "to Mainnet" };
  }
  // The words of a phrase that was mistyped could be in what a wallet's making says: only that it failed
  const why = ok ? undefined : command === "create_wallet" ? plain(result).replace(/["'“‘].*$/, "…") : plain(result, row.private === true);
  const at = Date.now();
  // A private payment is mostly its proofs, which a browser makes far slower than a computer's
  // own program does: how long this one waited for them is told beside it
  const proofs = __WEB__ && row.private === true && (row.kind === "send" || row.kind === "move" || row.kind === "swap");
  void (proofs ? took() : Promise.resolve(undefined)).then((times) =>
    quietly(() => add("events", { ...row, at, detail: [row.detail, times].filter(Boolean).join("; ") || undefined, ok, ms: Math.round(ms), error: why })),
  );
  // What failed is an error too, with the app's last warnings where it keeps them
  if (!ok) void logTail(row.private === true).then((log) => tellError(command, why ?? "", { log }));
}

/**
 * The app's commands, each watched: what is done for a person is told as one row with how long it
 * took, and a command that fails is told as an error. The answer and the failure pass through as
 * they are.
 */
export function watched(call: <T>(command: string, args?: Record<string, unknown>) => Promise<T>): <T>(command: string, args?: Record<string, unknown>) => Promise<T> {
  tail = call;
  return <T>(command: string, args?: Record<string, unknown>) => {
    const start = performance.now();
    const answer = call<T>(command, args);
    if (!SILENT.has(command)) {
      answer.then(
        (result) => {
          if (DONE.has(command)) quietly(() => done(command, args, performance.now() - start, true, result));
          else if (command === "quote" || command === "token_quote") {
            quietly(() => {
              if (priced.size > 50) priced.clear();
              priced.set(paymentKey(args), Number((result as { transactions?: number } | null)?.transactions));
            });
          } else if (command === "swap_quote") {
            quietly(() => {
              if (swapsPrivately.size > 50) swapsPrivately.clear();
              swapsPrivately.set(swapKey(args), (result as { brings?: { from?: string } } | null)?.brings?.from === "private");
            });
          }
        },
        (error) => {
          quietly(() => (DONE.has(command) ? done(command, args, performance.now() - start, false, error) : tellError(command, plain(error, true))));
        },
      );
    }
    return answer;
  };
}

/** A call to a server other than the node (the desk dollars come in at) that failed */
export function toldOf(origin: string, error: unknown) {
  tellError(origin, plain(error));
}

/* ---------- how long reading the chain took ---------- */

let readingSince: number | null = null;
let readingFrom = 0;
let searchingSince: number | null = null;

/** What the wallet says of itself, each time it does: the network it is on, and how far it has read */
export function walletSays(told: { network: string; test: boolean; up_to_date: boolean; read_part?: number | null; checking_part?: number | null }) {
  network = told.network;
  if (told.test && !local) drop();
  local = told.test;
  const now = Date.now();
  if (!told.up_to_date) {
    if (readingSince === null) [readingSince, readingFrom] = [now, told.read_part ?? 0];
  } else if (readingSince !== null) {
    // A moment behind is not worth a row
    if (now - readingSince > 10_000) add("events", { kind: "sync", ok: true, ms: now - readingSince, detail: `from ${Math.round(readingFrom * 100)}%` });
    readingSince = null;
  }
  const searching = typeof told.checking_part === "number";
  if (searching && searchingSince === null) searchingSince = now;
  if (!searching && searchingSince !== null) {
    if (now - searchingSince > 10_000) add("events", { kind: "mined_search", ok: true, ms: now - searchingSince });
    searchingSince = null;
  }
}

/* ---------- mining: a start, a stop, one line a day ---------- */

const QUIET_MEANS_STOPPED = 90_000;
const DAY = 86_400_000;
let run: { since: number; told: number; sum: number; count: number; device: string; found: number; last: number } | null = null;
let watch: ReturnType<typeof setInterval> | undefined;

function miningLine(what: "start" | "stop" | "day") {
  if (!run) return;
  add("mining", { what, device: run.device, hashrate: run.count ? Math.round(run.sum / run.count) : undefined, found: run.found, ms: run.last - run.since });
}

function miningEnded() {
  if (!run) return;
  miningLine("stop");
  run = null;
  clearInterval(watch);
}

function start() {
  if (DOOR === null) return;
  if (!__WEB__) {
    void listen<{ hashrate: number; card?: string | null }>("mining-stats", ({ payload }) => {
      const now = Date.now();
      if (!run) {
        run = { since: now, told: now, sum: 0, count: 0, device: payload.card ?? "processor", found: 0, last: now };
        miningLine("start");
        // Figures come once a second while it mines: none for a while means it stopped
        watch = setInterval(() => run && Date.now() - run.last > QUIET_MEANS_STOPPED && miningEnded(), 30_000);
      }
      run.last = now;
      run.sum += payload.hashrate;
      run.count += 1;
      run.device = payload.card ?? "processor";
      if (now - run.told >= DAY) {
        run.told = now;
        miningLine("day");
      }
    });
    void listen<{ done: number }>("mining-progress", ({ payload }) => {
      if (run) run.found = payload.done;
    });
    void listen("mining-ended", miningEnded);
  }
  addEventListener("error", (event) => tellError("screen", plain(event.message || event.error), { stack: plain(event.error?.stack ?? `${event.filename}:${event.lineno}`, false, 1500) }));
  addEventListener("unhandledrejection", (event) => {
    // What the wallet refuses is thrown as text and shown by the screen that asked: told where it was asked
    if (typeof event.reason === "string") return;
    tellError("screen", plain(event.reason), { stack: plain(event.reason?.stack ?? "", false, 1500) });
  });
  // What still waits goes out when the window is put away or closed
  addEventListener("pagehide", post);
  document.addEventListener("visibilitychange", () => document.visibilityState === "hidden" && post());
  // An app that is only opened and looked at is told too
  setTimeout(() => telling() && (opened(), (timer ??= setTimeout(post, TOGETHER))), 3000);
}

start();
