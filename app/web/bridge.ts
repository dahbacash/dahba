/**
 * The page's side of the wallet worker. The worker holds the seed phrase and the keys; the page
 * only ever gets what the screens show.
 */

import { DATABASE, STORE, WALLET } from "./files";
import { autoLockMinutes } from "./lock-time";
import { OVERVIEW, SET_TEST_NETWORK, type Target, pickTestNetwork, target as pickedTarget, withNetwork } from "./network";

type Waiting = { resolve: (value: unknown) => void; reject: (reason: unknown) => void };
type FromWorker =
  | { type: "ready"; threads: boolean }
  | { type: "failed"; error: string }
  | { type: "answer"; id: number; ok: boolean; value: unknown }
  | { type: "event"; event: string; payload: unknown };

/** The node this page's wallet talks to and its network, for as long as the page is open */
function target(): Target {
  const picked = pickedTarget();
  // A development build takes another node from the address bar, for trying it on a test network.
  // A released page never does: a link must not be able to point a wallet at somebody's node.
  if (import.meta.env.DEV) {
    const asked = new URLSearchParams(location.search);
    return { network: asked.get("network") ?? picked.network, node: asked.get("node") ?? picked.node };
  }
  return picked;
}

const running = target();

/** What the first screen asks */
const STATUS = "status";

const waiting = new Map<number, Waiting>();
const listeners = new Map<string, Set<(payload: unknown) => void>>();
let next = 1;

// Several cores are used for proofs only where the page is isolated from other sites (the server
// sends the two headers for it), which is what lets a browser share memory between workers
const threads = typeof SharedArrayBuffer !== "undefined" && self.crossOriginIsolated === true && !new URLSearchParams(location.search).has("single");

const worker = new Worker(new URL("./worker.ts", import.meta.url), { type: "module", name: "dahba-wallet" });

const ready = new Promise<void>((resolve, reject) => {
  worker.addEventListener("message", ({ data }: MessageEvent<FromWorker>) => {
    if (data.type === "ready") {
      // Which engine runs, for whoever looks at the page from outside (the end-to-end test)
      document.documentElement.dataset.engine = data.threads ? "threads" : "single";
      resolve();
    }
    else if (data.type === "failed") reject(data.error);
    else if (data.type === "answer") {
      const asked = waiting.get(data.id);
      waiting.delete(data.id);
      if (data.ok) asked?.resolve(data.value);
      else asked?.reject(data.value);
    } else if (data.type === "event") {
      for (const handler of listeners.get(data.event) ?? []) handler(data.payload);
    }
  });
  worker.addEventListener("error", (event) => reject(event.message || "The wallet could not start."));
});
// Whoever asks first hears of a failed start; nothing is thrown at nobody
ready.catch(() => undefined);

// The engine is five megabytes and takes a second to arrive on a fast line, several on a phone.
// The first screen asks one thing, whether this browser has a wallet, and for a newcomer the page
// can say no by itself: it looks whether the wallet file is there. So "Create a new wallet" stands
// at once, and the engine arrives while it is read. Anything else, and anything unsure, waits for
// the engine as before.
let started = false;
ready.then(() => void (started = true)).catch(() => undefined);
const noWallet = new Promise<boolean>((resolve) => {
  try {
    const opening = indexedDB.open(DATABASE, 1);
    // Whichever of the page and the worker opens the database first makes the store
    opening.onupgradeneeded = () => opening.result.createObjectStore(STORE);
    opening.onerror = () => resolve(false);
    opening.onsuccess = () => {
      const db = opening.result;
      try {
        const asked = db.transaction(STORE, "readonly").objectStore(STORE).getKey(WALLET);
        asked.onsuccess = () => resolve(asked.result === undefined);
        asked.onerror = () => resolve(false);
      } catch {
        resolve(false);
      }
      db.close();
    };
  } catch {
    resolve(false);
  }
});

worker.postMessage({ type: "start", ...running, threads, cores: navigator.hardwareConcurrency || 1, keep: autoLockMinutes() });

// The wallet stays open for a time without use (./lock): a press or a key is use
let told = 0;
function used() {
  const now = Date.now();
  if (now - told < 10_000) return;
  told = now;
  worker.postMessage({ type: "used" });
}
addEventListener("pointerdown", used, { capture: true, passive: true });
addEventListener("keydown", used, { capture: true, passive: true });

/** Another time was picked in Settings */
export function keepOpenFor(minutes: number) {
  worker.postMessage({ type: "keep", minutes });
}

export async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (command === SET_TEST_NETWORK) {
    // The page starts again on the other network, and asks for the password as at every start.
    // Nothing is answered: the screen that asked is gone in a moment.
    pickTestNetwork(Boolean(args?.on));
    location.reload();
    return new Promise<T>(() => undefined);
  }
  if (command === STATUS && !started && (await noWallet) && !started) {
    return { has_wallet: false, unlocked: false, has_password: true } as T;
  }
  await ready;
  const answer = await new Promise<T>((resolve, reject) => {
    const id = next++;
    waiting.set(id, { resolve: resolve as (value: unknown) => void, reject });
    worker.postMessage({ type: "ask", id, command, args });
  });
  return command === OVERVIEW ? (withNetwork(answer, running) as T) : answer;
}

export function on(event: string, handler: (payload: unknown) => void): () => void {
  let set = listeners.get(event);
  if (!set) listeners.set(event, (set = new Set()));
  set.add(handler);
  return () => void set.delete(handler);
}
