/**
 * Payments this wallet handed to the node that no block has yet. A payment is done when it is in
 * a block, and that is when it shows in the activity; until then the screens say "On its way".
 *
 * Kept by the screens, in this browser, so it is the same in every app and lasts over a lock.
 */
import type { Balance } from "./api";

/**
 * `own`: moved to the wallet's other balance. `id`: the transaction, as the activity will name it.
 * `lost`: long after it was sent it is in no block and the node does not hold it any more. It was
 * not sent: nothing of it left the wallet. It stays in the list to say so.
 */
export type OnWay = { id: string; amount: string; from: Balance; own: boolean; time: number; lost?: boolean };

const KEY = "dahba.onway";
/** The network the kept payments were sent on, as the wallet names it */
const NETWORK = "dahba.onway.network";
/** One that no block took in a day is no longer said to be coming */
const FORGET_AFTER = 24 * 3600_000;

function kept(): OnWay[] {
  try {
    const list: unknown = JSON.parse(localStorage.getItem(KEY) ?? "[]");
    return Array.isArray(list) ? list.filter((entry) => typeof entry?.id === "string" && typeof entry?.amount === "string") : [];
  } catch {
    return [];
  }
}

let list = kept();
const watchers = new Set<() => void>();

function keep(next: OnWay[]) {
  list = next;
  try {
    localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    // It is then known until the wallet is closed
  }
  for (const watcher of watchers) watcher();
}

// Another screen of the same wallet sent one, or saw one land (the extension's popup and side panel)
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event: StorageEvent) => {
    if (event.key !== KEY) return;
    list = kept();
    for (const watcher of watchers) watcher();
  });
}

export function watchOnWay(watcher: () => void): () => void {
  watchers.add(watcher);
  return () => void watchers.delete(watcher);
}

export const onWayNow = () => list;

/** A payment the node just took */
export function sentNow(entry: OnWay) {
  if (!list.some((known) => known.id === entry.id)) keep([entry, ...list]);
}

/** Of what was sent, what is still coming, given the transactions the activity shows */
export function stillOnWay(all: OnWay[], landed: ReadonlySet<string>, now = Date.now()): OnWay[] {
  return all.filter((entry) => !landed.has(entry.id) && now - entry.time < FORGET_AFTER);
}

/** These are in no block and the node holds them no longer: they were not sent */
export function lostNow(ids: string[]) {
  if (list.some((entry) => !entry.lost && ids.includes(entry.id))) keep(list.map((entry) => (ids.includes(entry.id) ? { ...entry, lost: true } : entry)));
}

/** Drops what has landed */
export function keepOnWay(waiting: OnWay[]) {
  if (waiting.length !== list.length) keep(waiting);
}

/**
 * Told which network the wallet is on, before anything of it is drawn. What was on its way on
 * another network is forgotten: it belongs there, and shows in the activity there once a block
 * has it. Done by the start on the new network and not at the switch, where the app closes before
 * the browser has put anything down.
 */
export function onWayOn(network: string) {
  let known: string | null = null;
  try {
    known = localStorage.getItem(NETWORK);
    if (known !== network) localStorage.setItem(NETWORK, network);
  } catch {
    return;
  }
  // Nothing was noted by a version from before there were two networks: what it kept is the main network's
  if (known !== null && known !== network && list.length > 0) keep([]);
}

/** Another wallet is made in this browser */
export function forgetOnWay() {
  keep([]);
}
