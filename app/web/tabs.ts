/**
 * One tab runs the wallet.
 *
 * The desktop app is one window. A browser opens the web wallet in as many tabs as it is asked
 * to, and each tab would start an engine of its own over the same saved wallet: both read the
 * chain and save what they read, in several files that have to agree with each other, and one
 * writes over the other's; both hold the same coins and can pay with them twice.
 *
 * So the engine runs in one tab at a time, the one that is looked at:
 * - A tab holds a lock of the browser's (Web Locks) for as long as its engine runs. The browser
 *   lets it go by itself when the tab closes or is refreshed.
 * - A tab that opens in front, or is come back to, asks the tab that holds it to let go. That
 *   tab answers at once. It lets go when no work of its screens is waiting for an answer (a
 *   payment being proven, a swap; not what is asked only to be shown): its engine saves what it
 *   read and closes, and the tab says "Dahba is open in another tab" from then on.
 * - A tab that does not answer was frozen by the browser (a phone does that to every tab that
 *   is not in front), or is a page from before tabs talked. The lock is taken from it; a frozen
 *   tab finds out when it wakes, and stops its engine before anything else.
 * - A tab opened behind another one (a link opened in the background) leaves the one in front
 *   alone and waits until it is looked at.
 * Whatever the timing, the engine's own writes are guarded a second time, in the worker (`OWNER`).
 *
 * A browser without Web Locks runs as before: an engine in every tab.
 */

/** The lock's name, and the line the tabs talk on */
const ENGINE = "dahba-wallet-engine";
/** How often a tab that wants the wallet asks for it, and how long without any answer means nobody is there */
const ASK_EVERY = 500;
const SILENT = 2_000;
/** A tab that is still busy after this long is not waited for any more: a swap proven on a phone's one core takes minutes */
const BUSY_AT_MOST = 600_000;
/** How long the engine has to save and close when it lets go */
const LEAVE_AT_MOST = 15_000;

type Said = { type: "let-go" } | { type: "heard"; busy: boolean };

/**
 * Where the wallet runs, for this tab: `starting` until that is known, `here`, `busy` while the
 * tab that has it finishes what it was asked, `elsewhere`.
 */
export type Place = "starting" | "here" | "busy" | "elsewhere";

let place: Place = "starting";
const watchers = new Set<() => void>();
function now(next: Place) {
  if (place === next) return;
  place = next;
  // For whoever looks at the page from outside (the end-to-end test)
  document.documentElement.dataset.tab = next;
  for (const told of watchers) told();
}
export const where = () => place;
export function watch(told: () => void): () => void {
  watchers.add(told);
  return () => void watchers.delete(told);
}

const tabs = typeof BroadcastChannel === "undefined" || !navigator.locks ? undefined : new BroadcastChannel(ENGINE);
const pause = (time: number) => new Promise<void>((resolve) => setTimeout(resolve, time));

/** Lets the lock go; there while this tab holds it */
let letGo: (() => void) | undefined;
/** Called when the lock is taken from this tab */
let taken: () => void = () => undefined;

/**
 * Asks for the lock and keeps it until `letGo`. `true` once it is held; `false` when it was only
 * wanted if free and is not, or when the wait was given up.
 */
function hold(how: LockOptions): Promise<boolean> {
  return new Promise((resolve) => {
    let held = false;
    navigator.locks
      .request(ENGINE, how, (lock) => {
        if (!lock) return resolve(false);
        held = true;
        resolve(true);
        return new Promise<void>((done) => (letGo = done));
      })
      // The wait was given up, or the lock was taken away by another tab
      .catch(() => (held ? taken() : resolve(false)));
  });
}

/** Makes this tab the one that runs the wallet. `false`: another tab does, and stays so. */
async function alone(): Promise<boolean> {
  if (!tabs) return true;
  if (await hold({ ifAvailable: true })) return true;
  // Opened behind the tab that has it: that one is being looked at, this one is not
  if (document.visibilityState !== "visible") return false;
  const wait = new AbortController();
  let heard = Date.now();
  let busySince: number | undefined;
  const hear = ({ data }: MessageEvent<Said>) => {
    if (data?.type !== "heard") return;
    heard = Date.now();
    if (data.busy) busySince ??= Date.now();
    // Said only after a moment: most times the other tab lets go in less
    if (data.busy && Date.now() - busySince! > 1_500 && place === "starting") now("busy");
  };
  tabs.addEventListener("message", hear);
  let got: boolean | undefined;
  const asked = hold({ signal: wait.signal }).then((held) => (got = held));
  while (got === undefined && Date.now() - heard < SILENT && (busySince === undefined || Date.now() - busySince < BUSY_AT_MOST)) {
    tabs.postMessage({ type: "let-go" } satisfies Said);
    await Promise.race([asked, pause(ASK_EVERY)]);
  }
  tabs.removeEventListener("message", hear);
  if (got) return true;
  wait.abort();
  await asked;
  return got || hold({ steal: true });
}

/**
 * What the page gives: whether work of its screens waits for an answer, whether its engine
 * has started (one that has not holds nothing to save), and how the engine is stopped (`save`:
 * with time to put down what it read; without, at once).
 */
type Engine = { busy(): boolean; started(): boolean; stop(save: boolean): Promise<void> };

/** Runs `start` once this tab is the one, and hands the wallet on when another tab asks */
export async function whenAlone(start: (owner: string | undefined) => void, engine: Engine): Promise<void> {
  let leaving = false;
  const leave = async (save: boolean) => {
    if (leaving) return;
    leaving = true;
    // The screens go first: nothing more is asked of an engine that is closing
    now("elsewhere");
    if (save && engine.started()) await Promise.race([engine.stop(true), pause(LEAVE_AT_MOST)]);
    await engine.stop(false);
    letGo?.();
    letGo = undefined;
    // The lock was taken from a tab that is in front: it slept (a phone's tab that was come back
    // to, a computer that woke up). It is the one looked at, and takes the wallet again.
    if (!save && document.visibilityState === "visible" && document.hasFocus()) comeHere();
  };
  taken = () => void leave(false);
  tabs?.addEventListener("message", ({ data }: MessageEvent<Said>) => {
    if (data?.type !== "let-go" || !letGo) return;
    // While it saves it is busy too: the tab that asked waits for the lock and takes nothing
    const busy = leaving || engine.busy();
    tabs.postMessage({ type: "heard", busy } satisfies Said);
    if (!busy) void leave(true);
  });
  if (!(await alone())) return now("elsewhere");
  // A page from before tabs talked holds no lock and hears none of this. It does hear a lock of
  // the wallet (worker.ts), which closes its engine; its own password box then stands there.
  if (tabs) {
    const old = new BroadcastChannel("dahba-wallet-lock");
    old.postMessage("lock");
    old.close();
  }
  start(tabs ? crypto.randomUUID() : undefined);
  now("here");
}

/** The wallet comes to this tab: the page starts again, and asks for it as it starts */
export function comeHere() {
  location.reload();
}

// A tab that is come back to takes the wallet again
function back() {
  if (place === "elsewhere" && document.visibilityState === "visible") comeHere();
}
document.addEventListener("visibilitychange", back);
addEventListener("focus", back);
