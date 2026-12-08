// The market's chart, from its trades: bars the way TradingView's own data adapter asks for
// them (its "UDF" shape), so the chart library reads this door as it is.

import type { Book, Move } from "./db.ts";

/** What the chart can be asked for, and how many seconds each is */
export const RESOLUTIONS: Record<string, number> = { "1": 60, "5": 300, "15": 900, "60": 3600, "240": 14_400, "1D": 86_400 };
/** The most bars one answer holds */
const MOST_BARS = 5_000;

export interface Bars {
  s: "ok" | "no_data";
  t: number[];
  o: number[];
  h: number[];
  l: number[];
  c: number[];
  v: number[];
  nextTime?: number;
}

/**
 * Bars of `seconds` each from trades that are oldest first. A bar opens where the one before
 * closed (`before` for the first), so the line has no gaps in price; a stretch with no trade has
 * no bar. Volume is dollars.
 */
export function barsOf(trades: Move[], seconds: number, before: number | undefined): Bars {
  const bars: Bars = { s: "ok", t: [], o: [], h: [], l: [], c: [], v: [] };
  let last = before;
  for (const trade of trades) {
    const at = Math.floor(Number(trade.time) / 1000 / seconds) * seconds;
    const dollars = Number(trade.tokens) / 1e6;
    const i = bars.t.length - 1;
    if (i >= 0 && bars.t[i] === at) {
      bars.h[i] = Math.max(bars.h[i], trade.price);
      bars.l[i] = Math.min(bars.l[i], trade.price);
      bars.c[i] = trade.price;
      bars.v[i] += dollars;
    } else {
      // The first trade there ever was opens at what the market stood at before it
      const open = last ?? trade.before;
      bars.t.push(at);
      bars.o.push(open);
      bars.h.push(Math.max(open, trade.price));
      bars.l.push(Math.min(open, trade.price));
      bars.c.push(trade.price);
      bars.v.push(dollars);
    }
    last = trade.price;
  }
  return bars;
}

/** The bars from `from` to before `to` (seconds), or the last `countback` of them that end before `to` */
export function history(book: Book, resolution: string, from: number, to: number, countback?: number): Bars {
  const seconds = RESOLUTIONS[resolution];
  if (!seconds || !(to > 0)) return { s: "no_data", t: [], o: [], h: [], l: [], c: [], v: [] };
  const span = (start: number) => {
    const first = Math.floor(Math.max(start, 0) / seconds) * seconds;
    const trades = book.trades(BigInt(first) * 1000n, BigInt(Math.floor(to)) * 1000n);
    return barsOf(trades, seconds, book.tradeBefore(BigInt(first) * 1000n)?.price);
  };
  let bars = span(from);
  if (countback && bars.t.length < countback) {
    bars = span(0);
  }
  const keep = Math.min(countback ?? MOST_BARS, MOST_BARS);
  if (bars.t.length > keep) {
    for (const key of ["t", "o", "h", "l", "c", "v"] as const) bars[key] = bars[key].slice(-keep);
  }
  if (bars.t.length === 0) {
    // Nothing in the stretch asked for: where the newest trade before it is, if there is one
    const earlier = book.tradeBefore(BigInt(Math.floor(from)) * 1000n);
    return { ...bars, s: "no_data", ...(earlier ? { nextTime: Math.floor(Number(earlier.time) / 1000) } : {}) };
  }
  return bars;
}

export const config = () => ({
  supported_resolutions: Object.keys(RESOLUTIONS),
  supports_search: false,
  supports_group_request: false,
  supports_marks: false,
  supports_timescale_marks: false,
  supports_time: true,
});

/** The one thing charted: a coin priced in dollars */
export const symbol = (ticker: string) => ({
  name: `DAH/${ticker}`,
  ticker: "DAH",
  description: `Dahba / ${ticker}`,
  type: "crypto",
  format: "price",
  session: "24x7",
  timezone: "Etc/UTC",
  exchange: "Dahba",
  listed_exchange: "Dahba",
  minmov: 1,
  // A coin is a small part of a dollar: eight places
  pricescale: 100_000_000,
  has_intraday: true,
  has_daily: true,
  has_weekly_and_monthly: false,
  supported_resolutions: Object.keys(RESOLUTIONS),
  volume_precision: 2,
  data_status: "streaming",
});
