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
 * `asset`: the ticker of what was paid, where it was not coins.
 * `making`: the wallet is still making it (its proof is most of that), behind a window that said so
 * at the press and may be closed by now. It has no transaction yet, so its `id` is a made-up one
 * (`isMadeUp`). Known to this page alone and never written down: a page loaded anew makes nothing.
 * One that could not be made becomes `lost`, with `why`, and keeps its made-up id.
 * `swap`: it is a swap, and `amount` is what it pays, of `asset` or of coins. What comes for it is
 * known for good once a block has it, and the activity says it then.
 */
export type OnWay = { id: string; amount: string; from: Balance; own: boolean; time: number; lost?: boolean; asset?: string; making?: boolean; why?: string; swap?: boolean };

const KEY = "dahba.onway";
/** The network the kept payments were sent on, as the wallet names it */
const NETWORK = "dahba.onway.network";
/** One that no block took in a day is no longer said to be coming */
const FORGET_AFTER = 24 * 3600_000;

function kept(): OnWay[] {
  try {
    const list: unknown = JSON.parse(localStorage.getItem(KEY) ?? "[]");
    return Array.isArray(list) ? list.filter((entry) => typeof entry?.id === "string" && typeof entry?.amount === "string" && !entry.making) : [];
  } catch {
    return [];
  }
}

let list = kept();
const watchers = new Set<() => void>();

function keep(next: OnWay[]) {
  list = next;
  try {
    localStorage.setItem(KEY, JSON.stringify(next.filter((entry) => !entry.making)));
  } catch {
    // It is then known until the wallet is closed
  }
  for (const watcher of watchers) watcher();
}

// Another screen of the same wallet sent one, or saw one land (the extension's popup and side panel)
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event: StorageEvent) => {
    if (event.key !== KEY) return;
    list = [...list.filter((entry) => entry.making), ...kept()];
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

const MADE_UP = "making-";
let made = 0;
/** Whether this names no transaction: a payment that is being made, or one that could not be */
export const isMadeUp = (id: string) => id.startsWith(MADE_UP);

/** A payment the wallet begins to make at a press. Answers the name it goes by until it is made. */
export function makingNow(entry: Omit<OnWay, "id" | "making" | "lost" | "why">): string {
  const id = `${MADE_UP}${Date.now()}-${++made}`;
  keep([{ ...entry, id, making: true }, ...list]);
  return id;
}

/** It was made and the node has it: it goes on as `sent`, where the list follows it to its block */
export function madeNow(making: string, sent?: OnWay) {
  const rest = list.filter((entry) => entry.id !== making);
  keep(sent && !rest.some((known) => known.id === sent.id) ? [sent, ...rest] : rest);
}

/** It could not be made, and nobody was at its window to be told: the list says it was not sent, and why */
export function notMadeNow(making: string, why: string) {
  keep(list.map((entry) => (entry.id === making ? { ...entry, making: false, lost: true, why } : entry)));
}

/**
 * Part of it is with the node (`sent`) and the rest, `left`, could not be sent, with nobody at its
 * window to be told: the part goes on as any that was sent, and the list says of the rest that it
 * was not sent, and why
 */
export function partlyMadeNow(making: string, sent: OnWay, left: string, why: string) {
  keep(list.flatMap((entry) => (entry.id !== making ? [entry] : [sent, { ...entry, amount: left, making: false, lost: true, why }])));
}

/** Whether the wallet is making a payment this moment */
export const makingAny = () => list.some((entry) => entry.making);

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
