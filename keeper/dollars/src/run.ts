// What the program does over and over: asks the keeper how things stand, takes the market's
// moves for the chart, moves on everything that is on its way, looks at the deposit addresses
// a chain hinted at, now and then looks at all of them, and counts the dollars held against
// the token that is out.

import type { Book, Chain, Move } from "./db.ts";
import { lookForDeposits, pass, readMoves, stopped, type World } from "./flow.ts";
import type { KeeperStatus, Request } from "./keeper.ts";

/** Deposit addresses to look at soon, and when */
export class Hot {
  private readonly due = new Map<bigint, number[]>();

  /** Look at `slot` after each of these waits, in milliseconds */
  add(slot: bigint, now: number, waits: number[]): void {
    const times = [...(this.due.get(slot) ?? []), ...waits.map((wait) => now + wait)].sort((a, b) => a - b);
    // No more looks for one address than its longest list asks for
    this.due.set(slot, times.slice(0, 12));
  }

  /** The addresses whose time has come: each is answered once for all its times that passed */
  take(now: number): bigint[] {
    const slots: bigint[] = [];
    for (const [slot, times] of this.due) {
      const left = times.filter((time) => time > now);
      if (left.length === times.length) continue;
      slots.push(slot);
      if (left.length > 0) this.due.set(slot, left);
      else this.due.delete(slot);
    }
    return slots;
  }
}

export interface RunSettings {
  /** How often every deposit address is looked at, in milliseconds: what finds a deposit no hint came for */
  lookAtAllEvery: number;
  /** How often the dollars held are counted against the token that is out */
  countEvery: number;
  /** When to look at an address after a chain hinted at it, by chain */
  afterHint: Record<Chain, number[]>;
  /** When to look at an address after its wallet asked for it, by chain */
  afterAsked: Record<Chain, number[]>;
  /** Below this, a treasury is short of what it pays network fees with */
  gasLow: Record<Chain, bigint>;
}

/** The keeper is taken to be there for this long after it last answered, in milliseconds */
export const KEEPER_HEARD_FOR = 60_000;

/** Why payouts stop when the dollars held do not cover the token that is out */
export const SHORT = "The dollars held are less than the token that is out.";

export interface Listeners {
  trade(move: Move): void;
  /** The book may have changed */
  tell(book: Book, waiting: Request[]): void;
}

export class Runner {
  /**
   * What the keeper said last. It stays while the keeper is asked again and while it does not
   * answer: the wallets draw their screens from it (which token the dollar is, its ticker), and
   * none of that changes. A turn's own work goes by what the keeper said in that turn.
   */
  status: KeeperStatus | undefined;
  /** When the keeper last answered; undefined until it has */
  private heardAt: number | undefined;
  /** Requests on Dahba that are not deep enough to pay yet */
  waiting: Request[] = [];
  /** The dollars held on every chain, and the token out, when last counted */
  cover: { held: bigint; out: bigint; at: number } | undefined;
  readonly hot: Record<Chain, Hot> = { solana: new Hot(), base: new Hot() };
  private lookAtAllAt = 0;
  private countAt = 0;
  private readonly gasIsLow = new Set<Chain>();
  private readonly world: World;
  private readonly listeners: Listeners;
  private readonly settings: RunSettings;
  private readonly clock: () => number;

  constructor(world: World, listeners: Listeners, settings: RunSettings, clock: () => number = Date.now) {
    this.world = world;
    this.listeners = listeners;
    this.settings = settings;
    this.clock = clock;
  }

  /** Whether the keeper answered a little while ago */
  heard(): boolean {
    return this.heardAt !== undefined && this.clock() - this.heardAt < KEEPER_HEARD_FOR;
  }

  /** A chain said something reached this deposit address */
  hint(chain: Chain, slot: bigint): void {
    this.hot[chain].add(slot, this.clock(), this.settings.afterHint[chain]);
  }

  /** A wallet asked for its deposit address: somebody may be about to pay in, or has */
  asked(slot: bigint): void {
    for (const chain of this.world.sides.keys()) {
      this.hot[chain].add(slot, this.clock(), this.settings.afterAsked[chain]);
    }
  }

  /** A chain's hints were away for a while: what came meanwhile is found by looking */
  lookAtAll(): void {
    this.lookAtAllAt = 0;
  }

  async tick(): Promise<void> {
    const { world } = this;
    const now = this.clock();
    const step = async (what: string, work: () => Promise<unknown>) => {
      try {
        await work();
      } catch (why) {
        world.log(`${what}: ${(why as Error).message}`);
      }
    };
    const said = await world.keeper.status().catch((why: Error) => {
      world.log(`the keeper: ${why.message}`);
      return undefined;
    });
    if (said) {
      this.status = said;
      this.heardAt = now;
    }
    const terms = said?.terms;
    if (terms) {
      await step("the market's moves", async () => {
        for (const move of await readMoves(world, terms)) {
          if (move.kind === "buy" || move.kind === "sell") this.listeners.trade(move);
        }
      });
    }
    this.waiting = (await pass(world)) ?? this.waiting;
    // What a deposit pays for the keeper's coins goes by the market's price. Until the keeper has
    // said it, deposits wait where they are, and the addresses due a look stay due.
    const all = now >= this.lookAtAllAt && world.price() !== undefined;
    for (const side of world.sides.values()) {
      if (world.price() === undefined) break;
      const slots = this.hot[side.chain].take(now);
      if (all) await step(`${side.chain} deposits`, () => lookForDeposits(world, side));
      else if (slots.length > 0) await step(`${side.chain} deposits`, () => lookForDeposits(world, side, slots));
    }
    if (all) this.lookAtAllAt = now + this.settings.lookAtAllEvery;
    if (now >= this.countAt) {
      this.countAt = now + this.settings.countEvery;
      await step("the count", () => this.count(now, said?.out));
    }
    this.listeners.tell(world.book, this.waiting);
  }

  /**
   * Counts the dollars the treasuries hold for good against the token that is out. Dollars come
   * in before the token goes out, and the token comes back before dollars go out, so held is
   * never the smaller one unless something is wrong: then nothing more is paid or taken in.
   */
  private async count(now: number, out: string | null | undefined): Promise<void> {
    const { world } = this;
    if (out === null || out === undefined) return;
    let held = 0n;
    for (const side of world.sides.values()) {
      const treasury = await side.treasury();
      held += treasury.dollars;
      const low = treasury.gas < this.settings.gasLow[side.chain];
      if (low && !this.gasIsLow.has(side.chain)) {
        world.log(`LOW: the ${side.chain} treasury ${treasury.address} is short of what it pays network fees with`);
      }
      if (low) this.gasIsLow.add(side.chain);
      else this.gasIsLow.delete(side.chain);
    }
    this.cover = { held, out: BigInt(out), at: now };
    for (const chain of world.sides.keys()) {
      if (held < BigInt(out) && !stopped.has(chain)) {
        world.log(`STOPPED ${chain}: ${SHORT} Held ${held}, out ${out}.`);
        stopped.set(chain, SHORT);
      } else if (held >= BigInt(out) && stopped.get(chain) === SHORT) {
        world.log(`${chain} goes on: held ${held}, out ${out}`);
        stopped.delete(chain);
      }
    }
  }
}
