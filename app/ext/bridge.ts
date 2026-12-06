/**
 * A screen's side of the wallet: the popup, the side panel or a tab. The wallet engine runs in
 * the engine's page (`engine.ts`); a screen only ever gets what it shows.
 */

type Waiting = { resolve: (value: unknown) => void; reject: (reason: unknown) => void };
type FromEngine =
  | { type: "hello" }
  | { type: "ready"; threads: boolean }
  | { type: "failed"; error: string }
  | { type: "answer"; id: number; ok: boolean; value: unknown }
  | { type: "known"; unlocked: boolean; address: string }
  | { type: "event"; event: string; payload: unknown };
type Port = chrome.runtime.Port;
/** What the engine's page knows at once: whether the wallet is open, and its public address if it has shown one */
export type Known = { unlocked: boolean; address: string };
type Line = { port: Port; ready: Promise<void> };

const GONE = "The wallet stopped. Try again.";
/** A press or a key is told to the engine at most this often; it locks the wallet when none comes */
const ACTIVE_EVERY = 10_000;

const waiting = new Map<number, Waiting>();
const wondering: ((known: Known) => void)[] = [];
const listeners = new Map<string, Set<(payload: unknown) => void>>();
let next = 1;
let line: Promise<Line> | undefined;

function hear(event: string, payload: unknown) {
  for (const handler of listeners.get(event) ?? []) handler(payload);
}

/** One try at reaching the engine's page: the background worker makes it if it is not there */
function reach(): Promise<Line> {
  return new Promise<Line>((resolve, reject) => {
    chrome.runtime.sendMessage<{ ok: boolean; error?: string }>({ type: "engine" }).then((made) => {
      if (!made?.ok) return reject(made?.error ?? GONE);
      const port = chrome.runtime.connect({ name: "dahba-wallet" });
      let greeted = false;
      let started: () => void, failed: (reason: unknown) => void;
      const ready = new Promise<void>((yes, no) => ((started = yes), (failed = no)));
      ready.catch(() => undefined);
      port.onMessage.addListener((message: FromEngine) => {
        if (message.type === "hello") {
          greeted = true;
          resolve({ port, ready });
        } else if (message.type === "ready") {
          // Which engine runs, for whoever looks at the page from outside (the end-to-end test)
          document.documentElement.dataset.engine = message.threads ? "threads" : "single";
          started();
        } else if (message.type === "failed") failed(message.error);
        else if (message.type === "answer") {
          const asked = waiting.get(message.id);
          waiting.delete(message.id);
          if (message.ok) asked?.resolve(message.value);
          else asked?.reject(message.value);
        } else if (message.type === "known") {
          for (const tell of wondering.splice(0)) tell({ unlocked: message.unlocked, address: message.address });
        } else if (message.type === "event") {
          // The wallet runs the other network now: the screen starts again on it, as a page of the web wallet does
          if (message.event === "network-changed") return location.reload();
          hear(message.event, message.payload);
        }
      });
      port.onDisconnect.addListener(() => {
        void chrome.runtime.lastError;
        failed(GONE);
        if (!greeted) return reject(GONE);
        // The engine's page went away under an open screen: what was asked fails, the next
        // question makes a new page, and the screens look again at whether the wallet is open
        line = undefined;
        for (const asked of waiting.values()) asked.reject(GONE);
        waiting.clear();
        hear("status-changed", null);
      });
    }, reject);
  });
}

/** The engine's page may be closing itself just as it is asked for, so a failed try is repeated */
async function connect(): Promise<Line> {
  let last: unknown = GONE;
  for (let attempt = 0; attempt < 5; attempt++) {
    try {
      return await reach();
    } catch (error) {
      last = error;
      await new Promise((done) => setTimeout(done, 150));
    }
  }
  throw last;
}

function connected(): Promise<Line> {
  line ??= connect().catch((error) => {
    line = undefined;
    throw error;
  });
  return line;
}

export async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const { port, ready } = await connected();
  await ready;
  return new Promise<T>((resolve, reject) => {
    const id = next++;
    waiting.set(id, { resolve: resolve as (value: unknown) => void, reject });
    try {
      port.postMessage({ type: "ask", id, command, args });
    } catch {
      waiting.delete(id);
      reject(GONE);
    }
  });
}

/** Asks the engine's page what it knows without the wallet's worker, which answers at once */
export async function known(): Promise<Known> {
  const { port } = await connected();
  return new Promise<Known>((resolve) => {
    wondering.push(resolve);
    try {
      port.postMessage({ type: "known" });
    } catch {
      resolve({ unlocked: false, address: "" });
    }
  });
}

export function on(event: string, handler: (payload: unknown) => void): () => void {
  let set = listeners.get(event);
  if (!set) listeners.set(event, (set = new Set()));
  set.add(handler);
  return () => void set.delete(handler);
}

let told = 0;
function active() {
  if (Date.now() - told < ACTIVE_EVERY) return;
  told = Date.now();
  void line?.then(({ port }) => port.postMessage({ type: "active" })).catch(() => undefined);
}
window.addEventListener("pointerdown", active, { capture: true, passive: true });
window.addEventListener("keydown", active, { capture: true, passive: true });
