// The keeper on Dahba, as this program asks it (keeper/src/main.rs): it holds the token.

export interface Handed {
  done: boolean;
  token_tx?: string | null;
  coins_tx?: string | null;
}

export interface Request {
  id: string;
  amount: string;
  note: string;
  daa_score: number;
  blocks_since: number;
  /**
   * Whether it can still drop out of Dahba's chain. "final": a fixed point of the network's key
   * covers it, and nothing takes it out again. "young": none covers it yet. "unsigned": the key
   * holds no block final, and how deep the request is is all there is to go by. A keeper of
   * before it said so says nothing, and is read as "unsigned".
   */
  standing?: "final" | "young" | "unsigned";
}

export interface MarketMove {
  id: string;
  daa_score: number;
  time: number;
  tokens_before: string;
  fees_before: string;
  coins_before: string;
  tokens_after: string;
  fees_after: string;
  coins_after: string;
}

export interface KeeperStatus {
  network: string;
  read: boolean;
  daa_score: number;
  address: string;
  token: string;
  terms: { ticker: string; decimals: number; supply: string; virtual_tokens: string; virtual_coins: string } | null;
  coins: string;
  held: string;
  out: string | null;
  market: { coins: string; tokens: string; fees_owed: string; price: number } | null;
  on_its_way: { part: string; id: string; taken: boolean; seconds: number } | null;
  handed_out: number;
  requests: number;
  /** Whether the keeper hands the token to a private address too. A keeper of before says nothing. */
  hands_to_private?: boolean;
}

/** The keeper said no, and why */
export class Refused extends Error {
  readonly status: number;

  constructor(status: number, why: string) {
    super(why);
    this.status = status;
  }
}

export interface Keeper {
  status(): Promise<KeeperStatus>;
  /** Asks for a hand-out. Asked again with the same reference, it answers the same and pays once. */
  handOut(ask: { reference: string; address: string; amount: bigint; coins: bigint }): Promise<Handed>;
  /** The address as Dahba writes it, if the token can be handed to it */
  address(text: string): Promise<string | null>;
  requests(): Promise<Request[]>;
  dealtWith(id: string): Promise<void>;
  moves(): Promise<MarketMove[]>;
  movesTaken(through: string): Promise<void>;
}

export class KeeperDoor implements Keeper {
  private readonly url: string;
  private readonly key: string;

  constructor(url: string, key: string) {
    this.url = url.replace(/\/+$/, "");
    this.key = key;
  }

  private async ask<T>(method: "GET" | "POST", path: string, body?: unknown, within = 40_000): Promise<{ status: number; answer: T }> {
    const response = await fetch(this.url + path, {
      method,
      headers: { "x-keeper-key": this.key, ...(body === undefined ? {} : { "content-type": "application/json" }) },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(within),
    });
    const answer = (await response.json()) as T & { error?: string };
    if (!response.ok) {
      throw new Refused(response.status, answer?.error ?? `the keeper answered ${response.status}`);
    }
    return { status: response.status, answer };
  }

  async status(): Promise<KeeperStatus> {
    return (await this.ask<KeeperStatus>("GET", "/status")).answer;
  }

  async handOut(ask: { reference: string; address: string; amount: bigint; coins: bigint }): Promise<Handed> {
    const body = { reference: ask.reference, address: ask.address, amount: ask.amount.toString(), coins: ask.coins.toString() };
    return (await this.ask<Handed>("POST", "/hand-out", body)).answer;
  }

  async address(text: string): Promise<string | null> {
    return (await this.ask<{ ok: boolean; address: string | null }>("POST", "/address", { address: text })).answer.address;
  }

  async requests(): Promise<Request[]> {
    return (await this.ask<{ requests: Request[] }>("GET", "/requests")).answer.requests;
  }

  async dealtWith(id: string): Promise<void> {
    await this.ask("POST", "/requests/done", { id });
  }

  async moves(): Promise<MarketMove[]> {
    return (await this.ask<{ moves: MarketMove[] }>("GET", "/moves")).answer.moves;
  }

  async movesTaken(through: string): Promise<void> {
    await this.ask("POST", "/moves/taken", { through });
  }
}
