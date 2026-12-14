/**
 * The wallet worker: the wallet engine (WebAssembly) and what it keeps, away from the page.
 *
 * What it keeps goes into this browser's own database (IndexedDB), already encrypted with the
 * wallet's password by the engine. Nothing here talks to anything but the node.
 */

import { due, keeper } from "./keep";
import { DATABASE, OWNER, STORE } from "./files";

/**
 * `keep`: the wallet stays open across a refresh, for this many minutes without use (0 is for as
 * long as it is not locked). Left out, a wallet is open only as long as this worker lives, which
 * is what the browser extension wants: its engine page outlives its screens.
 */
type Start = { type: "start"; network: string; node: string; threads: boolean; cores: number; keep?: number; owner?: string };
type Ask = { type: "ask"; id: number; command: string; args?: Record<string, unknown> };
/** The page was pressed or typed in */
type Used = { type: "used" };
/** Another time was picked in Settings */
type Keep = { type: "keep"; minutes: number };
/** Another tab takes the wallet over: what was read is put down and the wallet closed, then `left` is said */
type Leave = { type: "leave" };


function database(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const opening = indexedDB.open(DATABASE, 1);
    opening.onupgradeneeded = () => opening.result.createObjectStore(STORE);
    opening.onsuccess = () => resolve(opening.result);
    opening.onerror = () => reject(opening.error?.message ?? "This browser does not let the wallet save anything.");
  });
}

let opened: Promise<IDBDatabase> | undefined;

function store<T>(mode: IDBTransactionMode, work: (files: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  opened ??= database();
  return opened.then(
    (db) =>
      new Promise<T>((resolve, reject) => {
        const transaction = db.transaction(STORE, mode);
        const request = work(transaction.objectStore(STORE));
        // A write counts once the browser has put it down, not when it was asked for
        transaction.oncomplete = () => resolve(request.result);
        transaction.onerror = transaction.onabort = () => reject(transaction.error?.message ?? "The browser could not save the wallet.");
      }),
  );
}

/**
 * This engine's name among the tabs of the web wallet, where one runs at a time (bridge.ts). Two
 * engines over one saved wallet would write over each other's files, which have to agree with
 * each other. The browser's lock keeps them apart, and this makes sure of it whatever the timing:
 * the engine that started last put its name under `OWNER`, and every write looks, in the same
 * step of the database as the write itself, whether the name is still its own.
 */
let owner: string | undefined;

/** A write of the engine's: nothing is written once another engine has started */
function write<T>(work: (files: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  if (owner === undefined) return store("readwrite", work);
  opened ??= database();
  return opened.then(
    (db) =>
      new Promise<T>((resolve, reject) => {
        const transaction = db.transaction(STORE, "readwrite");
        const files = transaction.objectStore(STORE);
        let request: IDBRequest<T> | undefined;
        const named = files.get(OWNER);
        named.onsuccess = () => {
          if (named.result === owner) request = work(files);
          else transaction.abort();
        };
        transaction.oncomplete = () => resolve(request!.result);
        transaction.onerror = transaction.onabort = () => reject(transaction.error?.message ?? "The wallet is open in another tab.");
      }),
  );
}

/** What the engine is given to save with and to speak through */
const host = {
  load: (key: string) => store<Uint8Array | undefined>("readonly", (files) => files.get(key)),
  save: (key: string, bytes: Uint8Array) => write((files) => files.put(bytes, key)),
  remove: (key: string) => write((files) => files.delete(key)),
  emit: (event: string, payload: unknown) => postMessage({ type: "event", event, payload }),
};

type Backend = { start(): Promise<void>; invoke(command: string, args: unknown): Promise<unknown>; warm_up(): void };
let backend: Backend | undefined;

/* ---------- staying open ---------- */

const kept = keeper(store);
/** Minutes without use after which the wallet locks; 0 never; nothing where it is not kept open */
let keep: number | undefined;
/** Whether the wallet is open, as far as this worker opened or locked it */
let open = false;
let lastUsed = Date.now();
/** Every page of this wallet in the browser hears of a lock, and locks too */
const locks = typeof BroadcastChannel === "undefined" ? undefined : new BroadcastChannel("dahba-wallet-lock");

/** Opens the wallet that was left open, before the first screen asks whether it is */
async function reopen() {
  if (keep === undefined) return;
  const password = await kept.recall(keep).catch(() => undefined);
  if (password === undefined) return;
  try {
    await backend!.invoke("unlock", { password });
    open = true;
    lastUsed = Date.now();
  } catch {
    // Not this wallet's password any more: it is asked for again
    await kept.forget().catch(() => undefined);
  }
}

/** After a command went through: what it means for staying open */
async function note(command: string, args: Record<string, unknown>) {
  if (keep === undefined) return;
  if (command === "unlock" || command === "create_wallet") {
    open = true;
    lastUsed = Date.now();
    if (typeof args.password === "string") await kept.remember(args.password).catch(() => undefined);
    // A wallet that took the place of another: a page that still has the other one open locks,
    // and asks for this one's password
    if (command === "create_wallet" && args.replace === true) locks?.postMessage("lock");
  } else if (command === "lock") {
    open = false;
    await kept.forget().catch(() => undefined);
    locks?.postMessage("lock");
  }
}

/** Locks a wallet that was locked elsewhere, or that nobody used for the time picked, and tells the screen */
async function lockHere(forget: boolean) {
  if (!open || !backend) return;
  open = false;
  if (forget) await kept.forget().catch(() => undefined);
  await backend.invoke("lock", {}).catch(() => undefined);
  postMessage({ type: "event", event: "status-changed", payload: null });
}

locks?.addEventListener("message", () => void lockHere(false));
setInterval(() => {
  if (keep !== undefined && open && due(lastUsed, keep)) {
    locks?.postMessage("lock");
    void lockHere(true);
  }
}, 5_000);

type Engine = {
  default(): Promise<unknown>;
  initThreadPool?(count: number): Promise<void>;
  Backend: new (host: unknown, network: string, node: string, threads: boolean) => Backend;
};

// Two builds of the same engine: one that needs nothing special from the browser, and one that
// makes proofs on several cores. The second is only there if it was built (see build-engine.sh).
const single = Object.values(import.meta.glob("./pkg/dahba_web_wallet.js"))[0] as (() => Promise<Engine>) | undefined;
const several = Object.values(import.meta.glob("./pkg-threads/dahba_web_wallet.js"))[0] as (() => Promise<Engine>) | undefined;

/**
 * How many threads proofs are made on, for the cores the browser tells of. One core is left to
 * the page. Never fewer than four threads: some browsers (Brave) tell a page fewer cores than
 * there are, down to two, and a proof on one thread takes three times as long as on eight. On a
 * processor that does have two cores the four share them.
 *
 * An iPhone tells a page of four cores whatever it has. Every iPhone that runs iOS 16 or later
 * has six, two fast ones and four slower: there proofs are made on six threads.
 */
function threadsFor(cores: number, agent: string) {
  const iphone = /iPhone OS (\d+)_/.exec(agent);
  if (iphone && Number(iphone[1]) >= 16) return 6;
  return Math.min(Math.max(cores - 1, 4), 8);
}

async function begin({ network, node, cores, keep: minutes }: Start, withThreads: boolean) {
  const load = withThreads ? several : single;
  if (!load) throw new Error("This page was built without the wallet engine.");
  const engine = await load();
  await engine.default();
  if (withThreads) await engine.initThreadPool!(threadsFor(cores, navigator.userAgent));
  backend = new engine.Backend(host, network, node, withThreads);
  await backend.start();
  keep = minutes;
  await reopen();
  postMessage({ type: "ready", threads: withThreads });
}

async function start(asked: Start) {
  // Ask the browser not to throw the wallet's data away when it runs short of room
  void navigator.storage?.persist?.().catch(() => false);
  if (asked.owner !== undefined) {
    // From here on this is the engine that writes, and one that ran before it no longer is
    await store("readwrite", (files) => files.put(asked.owner, OWNER));
    owner = asked.owner;
  }
  if (asked.threads && several) {
    try {
      return await begin(asked, true);
    } catch (error) {
      // A browser that will not share memory after all (some phones) still runs the other engine
      console.warn("The wallet engine for several cores did not start; using one core.", error);
    }
  }
  await begin(asked, false);
}

addEventListener("message", ({ data }: MessageEvent<Start | Ask | Used | Keep | Leave>) => {
  if (data.type === "leave") {
    // As at a lock, the engine saves what it has read. The password kept for a refresh stays,
    // and no other page is told to lock: the tab that takes over opens the wallet with it.
    const closed = backend ? backend.invoke("lock", {}).catch(() => undefined) : Promise.resolve();
    void closed.then(() => postMessage({ type: "left" }));
    return;
  }
  if (data.type === "start") {
    start(data).catch((error) => postMessage({ type: "failed", error: typeof error === "string" ? error : String(error?.message ?? error) }));
    return;
  }
  if (data.type === "used") {
    lastUsed = Date.now();
    if (keep !== undefined && open) void kept.used().catch(() => undefined);
    return;
  }
  if (data.type === "keep") {
    if (keep !== undefined) keep = data.minutes;
    return;
  }
  const { id, command, args } = data;
  if (command === "warm_up") {
    backend?.warm_up();
    postMessage({ type: "answer", id, ok: true, value: null });
    return;
  }
  backend!.invoke(command, args ?? {}).then(
    // What the command means for staying open is settled before the screen hears the answer
    async (value) => {
      await note(command, args ?? {});
      postMessage({ type: "answer", id, ok: true, value });
    },
    (error) => postMessage({ type: "answer", id, ok: false, value: typeof error === "string" ? error : String(error?.message ?? error) }),
  );
});
