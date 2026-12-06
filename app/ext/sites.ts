/** Websites and the wallet: what the background worker and the wallet's pages both name */

/** `chrome.storage.local`: the sites the person connected, each with the public address it was shown */
export const SITES = "sites";
export type Sites = Record<string, { address: string }>;

/** A trade on a token's market: a buy's `amount` is in coins, a sale's in tokens. `least` is the least it may bring. */
export type Trade = { token: string; side: string; amount: string; least?: string };
/**
 * A token to launch into a market. `creator_fee` is in percent; `amount` is the creator's own first
 * buy, in coins; `market_cap` is what the whole supply is worth at the start, in coins: the
 * launchpad's pick, shown to the person before they agree.
 */
export type Launch = { name: string; ticker: string; creator_fee?: string; amount?: string; extra?: string; market_cap?: string };

/** What a site asks that the person must say yes to, as the approval window reads it */
export type Request =
  | { origin: string; method: "connect" }
  | { origin: string; method: "unlock" }
  | { origin: string; method: "trade"; params: Trade }
  | { origin: string; method: "launch"; params: Launch }
  | { origin: string; method: "payout"; params: { token: string } };

/**
 * What a connected site may ask besides connecting, and the parts each takes. The first list
 * reads (what trades, and what a trade, a launch or a payout would come to): nothing in it moves
 * anything, so the person is not asked. The second sends: the person is asked every time, in the
 * wallet's own window, with what it costs.
 */
const TRADE = { needs: ["token", "side", "amount"], may: [] as string[] };
const LAUNCH = { needs: ["name", "ticker"], may: ["creator_fee", "amount", "extra", "market_cap"] };
const PAYOUT = { needs: ["token"], may: [] as string[] };
export const READS: Record<string, { needs: string[]; may: string[] }> = {
  tokens: { needs: [], may: [] },
  trade_quote: TRADE,
  launch_quote: LAUNCH,
  payout_quote: PAYOUT,
};
export const SENDS: Record<string, { needs: string[]; may: string[] }> = {
  trade: { ...TRADE, may: ["least"] },
  launch: LAUNCH,
  payout: PAYOUT,
};
/** No part a site gives is longer than this: a token's id is 64 letters */
const LONGEST = 80;

/** The parts of a request, and nothing else a site may have put with them. `undefined` when one is missing or is not a short text. */
export function parts(method: string, params: unknown): Record<string, string> | undefined {
  const shape = Object.hasOwn(READS, method) ? READS[method] : Object.hasOwn(SENDS, method) ? SENDS[method] : undefined;
  if (!shape) return undefined;
  const given = (params && typeof params === "object" ? params : {}) as Record<string, unknown>;
  const taken: Record<string, string> = {};
  for (const name of [...shape.needs, ...shape.may]) {
    const value = given[name];
    if (value === undefined || value === null || value === "") {
      if (shape.needs.includes(name)) return undefined;
      continue;
    }
    if (typeof value !== "string" || value.length > LONGEST) return undefined;
    taken[name] = value;
  }
  return taken;
}

export async function connectedSites(): Promise<Sites> {
  return ((await chrome.storage.local.get(SITES))[SITES] as Sites | undefined) ?? {};
}

export async function disconnectSite(origin: string): Promise<void> {
  const sites = await connectedSites();
  delete sites[origin];
  await chrome.storage.local.set({ [SITES]: sites });
}

/** A site as people know it: its name without the scheme */
export const siteName = (origin: string) => origin.replace(/^https?:\/\//, "");
