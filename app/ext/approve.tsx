/**
 * The window that asks the person before a website gets anything from the wallet, and before
 * anything a website asked for is sent. The background worker opens it with the question's key
 * after the `#`; this page reads the question from the worker, shows it with what it costs, and
 * tells the worker the answer. It closes at the press: what was allowed is sent by the worker.
 * Closing the window is a no.
 */
import { StrictMode, useEffect, useState, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { TICKER, api, pretty, type Status } from "../src/api";
import { Button } from "../src/button";
import logo from "../src/logo.svg";
import "../src/styles.css";
import "../web/web.css";
import "./ext.css";
import { call, known } from "./bridge";
import { siteName, type Launch, type Request, type Trade } from "./sites";
import { openTab } from "./surface";

/** A trade as it would go through right now, as the engine works it out. Amounts are texts. */
type TradeQuote = {
  side: "buy" | "sell";
  ticker: string;
  tokens: string;
  /** Coins paid into the market, its fee included, or got out of it, its fee taken off */
  coins: string;
  /** The same without the market's fee: what buys the tokens, or what they fetch */
  traded: string;
  market_fee: string;
  network_fee: string;
  /**
   * The coin a new holding sits on: "1" where the trade makes a holding, "-1" where it ends one.
   * For a `private` trade, the coin that opens the token's private side for good: "1" for its
   * first private buy.
   */
  under: string;
  /** What the wallet's coins go down by in all (a buy) or up by (a sale) */
  total: string;
  /** Paid out of the private balance, and what it brings goes into it in the same transaction */
  private: boolean;
};
/** `coins` stay in the market for good; `market_cap` is what the whole supply is worth at the start, in coins */
type LaunchQuote = { coins: string; network_fee: string; buy: TradeQuote | null; total: string; supply: string; market_cap: number };
type PayoutQuote = { ticker: string; platform: string; creator: string; network_fee: string };

/** A trade a site gave no limit for goes out only while it brings this many percent less than shown, at most */
const SLACK = 5;

const key = decodeURIComponent(window.location.hash.slice(1));
const text = (error: unknown) => (typeof error === "string" ? error : error instanceof Error ? error.message : "Something went wrong.");
const short = (address: string) => (address.length > 22 ? `${address.slice(0, 12)}…${address.slice(-6)}` : address);
const coins = (amount: string) => `${pretty(amount)} ${TICKER}`;

/** An amount in text made smaller by so many percent, cut to the decimals it had */
function lessBy(amount: string, percent: number): string {
  const [whole, fraction = ""] = amount.split(".");
  const smaller = ((BigInt(whole + fraction) * BigInt(100 - percent)) / 100n).toString();
  if (!fraction) return smaller;
  const digits = smaller.padStart(fraction.length + 1, "0");
  return `${digits.slice(0, -fraction.length)}.${digits.slice(-fraction.length)}`.replace(/\.?0+$/, "");
}

function decide(ok: boolean, value: unknown) {
  return chrome.runtime.sendMessage({ type: "site-decision", key, ok, value }).finally(() => window.close());
}

/** The window's frame: what is asked, by which site, the rows, and what went wrong above the buttons */
function Box({ title, site, low, children, foot }: { title: string; site?: string; low?: boolean; children?: ReactNode; foot: ReactNode }) {
  return (
    <div className="center">
      <div className="box">
        <div className={`hero ${low ? "low" : ""}`}>
          <img src={logo} alt="" />
          <h1>{title}</h1>
          {site && <p className="site">{site}</p>}
        </div>
        {children}
        {foot}
      </div>
    </div>
  );
}

/** One line of what is asked. A figure still being worked out shows as a bar. */
function Row({ name, value, sub, sum }: { name: string; value: string | undefined; sub?: string; sum?: boolean }) {
  return (
    <div className={`item ${sum ? "sum" : ""}`}>
      <div className="name">{name}</div>
      {value === undefined ? (
        <div className="bar running wait">
          <i />
        </div>
      ) : (
        <b>
          {value}
          {sub && <span className="sub">{sub}</span>}
        </b>
      )}
    </div>
  );
}

/** Cancel and the yes, side by side. The yes waits for the price. */
function Answers({ yes, ready, error, value }: { yes: string; ready: boolean; error: string; value?: unknown }) {
  return (
    <div className="foot two">
      <p className={`note ${error ? "error" : ""}`}>{error}</p>
      <button type="button" className="btn wide big" onClick={() => void decide(false, "Cancelled")}>
        Cancel
      </button>
      <button type="button" className="btn primary wide big" disabled={!ready} onClick={() => void decide(true, value ?? null)}>
        {yes}
      </button>
    </div>
  );
}

/** Asks the engine what something would come to, once */
function useQuote<T>(command: string, args: Record<string, unknown>): [T | undefined, string] {
  const [quote, setQuote] = useState<T>();
  const [error, setError] = useState("");
  useEffect(() => {
    call<T>(command, args).then(setQuote, (failed) => setError(text(failed)));
  }, []);
  return [quote, error];
}

function TradeAsk({ trade, site }: { trade: Trade; site: string }) {
  const buy = trade.side === "buy";
  const [quote, error] = useQuote<TradeQuote>("trade_quote", { token: trade.token, side: trade.side, amount: trade.amount });
  // The trade is proven while it is read, where it takes a proof: the press then only sends it
  useEffect(() => {
    if (quote) void call("swap_ahead", { token: trade.token, side: trade.side, amount: trade.amount }).catch(() => undefined);
  }, [!quote]);
  // What the trade must bring to go out: the site's limit, or a little under what is shown here
  const least = trade.least ?? (quote && lessBy(buy ? quote.tokens : quote.coins, SLACK));
  const tokens = (amount: string) => `${pretty(amount)} ${quote?.ticker ?? ""}`;
  const holding = quote && quote.under !== "0" ? coins(quote.under.replace("-", "")) : undefined;
  // Which balance pays it and gets what it brings
  const balance = <Row name="Balance" value={quote && (quote.private ? "Private" : "Public")} />;
  return (
    <Box title={`${buy ? "Buy" : "Sell"} ${quote?.ticker ?? ""}`.trim()} site={site} low foot={<Answers yes={buy ? "Buy" : "Sell"} ready={!!quote} error={error} value={{ least }} />}>
      {buy ? (
        <div className="list asks costs">
          <Row name="You get" value={quote && tokens(quote.tokens)} sub={least && quote ? `at least ${tokens(least)}` : undefined} />
          {balance}
          <Row name="Buy" value={quote && coins(quote.traded)} />
          <Row name="Trade fee" value={quote && coins(quote.market_fee)} />
          {holding && (quote?.private ? <Row name="Opening fee" value={holding} sub={`first private buy of ${quote.ticker}`} /> : <Row name="Refundable deposit" value={holding} />)}
          <Row name="Network fee" value={quote && coins(quote.network_fee)} />
          <Row name="Total" value={quote && coins(quote.total)} sum />
        </div>
      ) : (
        <div className="list asks costs">
          <Row name="You sell" value={quote && tokens(quote.tokens)} />
          {balance}
          <Row name="Sale" value={quote && coins(quote.traded)} sub={least ? `at least ${coins(least)} after the fee` : undefined} />
          <Row name="Trade fee" value={quote && `−${coins(quote.market_fee)}`} />
          {holding && <Row name="Deposit refund" value={holding} />}
          <Row name="Network fee" value={quote && `−${coins(quote.network_fee)}`} />
          <Row name="You receive" value={quote && coins(quote.total)} sum />
        </div>
      )}
    </Box>
  );
}

function LaunchAsk({ launch, site }: { launch: Launch; site: string }) {
  const [quote, error] = useQuote<LaunchQuote>("launch_quote", { ...launch });
  const first = quote?.buy;
  return (
    <Box title={`Launch ${launch.ticker}`} site={site} low foot={<Answers yes="Launch" ready={!!quote} error={error} />}>
      <div className="list asks costs">
        <Row name="Name" value={launch.name} />
        <Row name="Supply" value={quote && pretty(quote.supply)} />
        <Row name="Creator fee" value={`${launch.creator_fee ?? "0"}%`} />
        <Row name="Starting market cap" value={quote && coins(String(Number(quote.market_cap.toFixed(8))))} />
        <Row name="Kept in the market" value={quote && coins(quote.coins)} />
        {(first || (!quote && launch.amount)) && <Row name="Your first buy" value={first ? coins(first.coins) : undefined} sub={first ? `${pretty(first.tokens)} ${launch.ticker}` : undefined} />}
        {first && first.under !== "0" && <Row name="Refundable deposit" value={coins(first.under)} />}
        <Row name="Network fee" value={quote && coins(quote.network_fee)} />
        <Row name="Total" value={quote && coins(quote.total)} sum />
      </div>
    </Box>
  );
}

function PayoutAsk({ token, site }: { token: string; site: string }) {
  const [quote, error] = useQuote<PayoutQuote>("payout_quote", { token });
  return (
    <Box title={`Pay out ${quote?.ticker ?? ""} fees`.replace("  ", " ")} site={site} low foot={<Answers yes="Pay out" ready={!!quote} error={error} />}>
      <div className="list asks costs">
        <Row name="To the creator" value={quote && coins(quote.creator)} />
        <Row name="To the launchpad" value={quote && coins(quote.platform)} />
        <Row name="Network fee" value={quote && coins(quote.network_fee)} sub="you pay it" sum />
      </div>
    </Box>
  );
}

function ConnectAsk({ address, site }: { address: string; site: string }) {
  return (
    <Box title="Connect" site={site} foot={<Answers yes="Connect" ready={!!address} error="" value={{ address }} />}>
      <div className="list asks">
        <div className="item">
          <div className="name">Public address</div>
          {address ? (
            <span className="mono" title={address}>
              {short(address)}
            </span>
          ) : (
            <div className="bar running wait">
              <i />
            </div>
          )}
        </div>
        <div className="item">
          <div className="name">Transactions</div>
          <span>Ask you first</span>
        </div>
      </div>
    </Box>
  );
}

function Approve() {
  const [request, setRequest] = useState<Request | null | undefined>(undefined);
  const [status, setStatus] = useState<Status | undefined>(undefined);
  const [address, setAddress] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  // The engine's page says at once whether the wallet is open and which address it has shown. Only
  // when it cannot is the wallet itself asked, which takes a while when it is reading the chain.
  const look = async () => {
    const quick = await known();
    if (quick.unlocked) {
      setStatus({ has_wallet: true, unlocked: true, has_password: true });
      setAddress(quick.address || (await api.overview()).public_address);
      return;
    }
    setStatus(await api.status());
  };

  useEffect(() => {
    chrome.runtime.sendMessage<Request | null>({ type: "site-request", key }).then(
      (asked) => setRequest(asked ?? null),
      () => setRequest(null),
    );
    look().catch((failed) => setError(text(failed)));
  }, []);

  // A site only asked for the wallet to be opened: once it is, that is the answer
  useEffect(() => {
    if (request?.method === "unlock" && status?.unlocked) void decide(true, null);
  }, [request, status]);

  // The question was answered or taken back elsewhere
  if (request === null) {
    window.close();
    return null;
  }
  if (!request) return <div className="center" />;

  const site = siteName(request.origin);
  const connecting = request.method === "connect";
  if (!status) {
    return (
      <Box
        title={connecting ? "Connect" : "Dahba Wallet"}
        site={site}
        foot={
          <div className="foot">
            <p className={`note ${error ? "error" : ""}`}>{error}</p>
            <div className={`bar ${error ? "idle" : "running"}`}>
              <i />
            </div>
          </div>
        }
      />
    );
  }
  const unlock = async () => {
    if (!password) return;
    setBusy(true);
    setError("");
    try {
      await api.unlock(password);
      await look();
    } catch (failed) {
      setError(text(failed));
    }
    setBusy(false);
  };

  if (!status.has_wallet) {
    return (
      <Box
        title="No wallet yet"
        foot={
          <div className="foot">
            <button type="button" className="btn primary wide big" onClick={() => void openTab().then(() => decide(false, "No wallet yet."))}>
              Make a wallet
            </button>
          </div>
        }
      />
    );
  }

  if (!status.unlocked) {
    return (
      <div className="center">
        <form
          className="box"
          onSubmit={(event) => {
            event.preventDefault();
            void unlock();
          }}
        >
          <div className="hero">
            <img src={logo} alt="" />
            <h1>{connecting ? "Unlock to connect" : "Unlock"}</h1>
            <p className="site">{site}</p>
          </div>
          <label className="field">
            Password
            <input type="password" value={password} autoFocus autoComplete="current-password" onChange={(event) => setPassword(event.target.value)} />
          </label>
          <div className="foot">
            <p className={`note ${error ? "error" : ""}`}>{error}</p>
            <Button busy={busy}>Unlock</Button>
          </div>
        </form>
      </div>
    );
  }

  switch (request.method) {
    case "trade":
      return <TradeAsk trade={request.params} site={site} />;
    case "launch":
      return <LaunchAsk launch={request.params} site={site} />;
    case "payout":
      return <PayoutAsk token={request.params.token} site={site} />;
    case "unlock":
      return <div className="center" />;
    default:
      return <ConnectAsk address={address} site={site} />;
  }
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Approve />
  </StrictMode>,
);
