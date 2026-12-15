import { listen } from "@tauri-apps/api/event";
import { QRCodeSVG } from "qrcode.react";
import { type CSSProperties, Fragment, type KeyboardEvent, type ReactNode, useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { createPortal } from "react-dom";
import { Button } from "./button";
import { setSharing, sharing, shownCode, walletIs, walletSays } from "./diagnostics";
import {
  SentInPart,
  type ActivityRow,
  type Balance,
  type Kind,
  type Miner,
  type MiningStats,
  type Overview,
  type Payment,
  type Quote,
  type Side,
  type Swap as SwapOf,
  type SwapQuote,
  type TokenPayment,
  type TokenQuote,
  type TokenRow,
  type Tokens,
  type Traded,
  type Transactions,
  type UpdateProgress,
  type UpdateStatus,
  KINDS,
  MEMO_BYTES,
  TICKER,
  SEED_WORDS,
  age,
  api,
  takesMemos,
  brief,
  cleanAmount,
  CHART_LINK,
  explorerLink,
  inFull,
  pretty,
  scaled,
  shorten,
  sum,
} from "./api";
import { type Account, type Deposit, type Info, type Network, type PayoutFee, type Withdrawal, cents, cleanUnits, desk, deskOf, fromUnits, isAddressOn, lands, live, toUnits, units, usd } from "./dollars";
import logo from "./logo.svg";
import wordmark from "./wordmark.svg";
import { type OnWay, forgetOnWay, isMadeUp, keepOnWay, lostNow, madeNow, makingAny, makingNow, notMadeNow, onWayNow, onWayOn, partlyMadeNow, stillOnWay, watchOnWay } from "./onway";
import { PULLS, pullToRefresh } from "./pull";
import { SCANS, Scan } from "./scan";

/** The places the sidebar leads to */
type View = "home" | "transactions" | "mining" | "settings";

/** What is done in a window over the place it was asked for */
type Action = "send" | "receive" | "move" | "swap";

/**
 * `waiting`: the mining waits until the app's node has the chain, and does no work meanwhile.
 * `fetched`: while the app's node fetches the chain, how much of it is here, from 0 to 1.
 * `left`: and how many seconds the rest will take.
 */
type Mining = { done: number; total: number; waiting?: boolean; fetched?: number | null; left?: number | null };

/**
 * What a shell adds to the screens. The browser extension gives all three; the desktop app and
 * the web wallet give none.
 */
export type Extras = {
  /** Small buttons beside the wallet's name */
  tools?: ReactNode;
  /** Rows at the end of the Settings list */
  settings?: ReactNode;
  /** Whether Settings shows the key a miner is given. Left out means yes. */
  miningKey?: boolean;
  /** Whether Settings has the row that locks the wallet. Left out means yes; a shell that says no gives its own in `settings`. */
  lock?: boolean;
  /** Whether the password can be typed the moment the locked wallet shows, as in a popup opened for it */
  typeAtOnce?: boolean;
  /**
   * Whether the screen the wallet was last on is drawn while the wallet starts: a page in a browser
   * starts its engine anew at every refresh, and would be empty for that long. Left out means no.
   */
  startsWhereItWas?: boolean;
  /**
   * Called at "Forgot password?" in place of the steps that follow it, by a screen that cannot
   * hold them: a popup closes at a click beside it, and a seed phrase being typed would go with it.
   */
  forgot?: () => void;
};

// On a touch screen the page is loaded again at a pull down from its top
if (PULLS) pullToRefresh();

const BALANCES = ["public", "private"] as const;

/** What a new password locks the wallet on: the app these screens are shown in */
const THIS_APP = location.protocol === "chrome-extension:" ? "Chrome extension" : __WEB__ ? "web wallet" : /Windows/.test(navigator.userAgent) ? "PC" : "Mac";
const PASSWORD_LINE = `Your password only locks your wallet on this ${THIS_APP} and is not tied to your seed phrase.`;

/* ---------- small pieces ---------- */

const icons: Record<string, ReactNode> = {
  home: <path d="M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z" />,
  send: <path d="M5 19 19 5m0 0H8m11 0v11" />,
  receive: <path d="M19 5 5 19m0 0h11M5 19V8" />,
  move: <path d="M7 7h11m0 0-3-3m3 3-3 3M17 17H6m0 0 3-3m-3 3 3 3" />,
  // One coin for another
  turn: <path d="M8 4v15m0 0-3.5-3.5M8 19l3.5-3.5M16 20V5m0 0-3.5 3.5M16 5l3.5 3.5" />,
  transactions: <path d="M4 6h16M4 12h16M4 18h10" />,
  // What a row of the transactions was, where the way the coins went does not say it
  mined: <path d="M12 3 4.5 7.2v9.6L12 21l7.5-4.2V7.2zM4.5 7.2 12 11.5l7.5-4.3M12 11.5V21" />,
  combined: <path d="M6 4v3.5a6 6 0 0 0 6 6m6-9.5v3.5a6 6 0 0 1-6 6m0 0V20" />,
  filter: <path d="M4 5.5h16l-6.2 7.3v5.7l-3.6-1.8v-3.9z" />,
  // A pickaxe
  mining: (
    <>
      <path d="m14 13-8.4 8.4a1 1 0 0 1-3-3L11 10" />
      <path d="M16 4a13 13 0 0 0-10.1-1.6c-1.4.3-1.1 2.1.3 2.6A19.9 19.9 0 0 1 12 8" />
      <path d="M16 12a19.9 19.9 0 0 1 3 5.8c.5 1.4 2.3 1.7 2.6.3A13 13 0 0 0 20 8" />
      <path d="M18.4 3.4a1.2 1.2 0 0 0-1.7 0l-5.3 5.3a1.2 1.2 0 0 0 0 1.7l2.3 2.3a1.2 1.2 0 0 0 1.7 0l5.3-5.3a1.2 1.2 0 0 0 0-1.7z" />
    </>
  ),
  // A gear
  settings: (
    <>
      <path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" />
      <circle cx="12" cy="12" r="3" />
    </>
  ),
  eye: <path d="M2 12s3.6-6.5 10-6.5S22 12 22 12s-3.6 6.5-10 6.5S2 12 2 12zm10-3a3 3 0 1 0 0 6 3 3 0 0 0 0-6z" />,
  "eye-off": <path d="M2 12s3.6-6.5 10-6.5S22 12 22 12s-3.6 6.5-10 6.5S2 12 2 12zm10-3a3 3 0 1 0 0 6 3 3 0 0 0 0-6zM4 4l16 16" />,
  // The two kinds of balance: a globe for what everyone can see, a shield for what nobody can
  globe: (
    <>
      <circle cx="12" cy="12" r="9" />
      <path d="M3 12h18M12 3c2.6 2.5 3.9 5.5 3.9 9s-1.3 6.5-3.9 9c-2.6-2.5-3.9-5.5-3.9-9S9.4 5.5 12 3z" />
    </>
  ),
  shield: <path d="M12 3 4.5 6v5.5c0 4.6 3 7.9 7.5 9.5 4.5-1.6 7.5-4.9 7.5-9.5V6z" />,
  arrow: <path d="M5 12h14m0 0-5-5m5 5-5 5" />,
  check: <path d="M5 12.5 9.5 17 19 7.5" />,
  update: <path d="M12 4v11m0 0-4-4m4 4 4-4M5 19h14" />,
  close: <path d="M6 6l12 12M18 6 6 18" />,
  down: <path d="m6 9.5 6 6 6-6" />,
  arrowDown: <path d="M12 5v14m0 0-6-6m6 6 6-6" />,
  // The price over time
  chart: <path d="M4 19h16M7 15V9m5 6V5m5 10v-4" />,
  // What is pressed is copied
  copy: (
    <>
      <rect x="9" y="9" width="11" height="11" rx="2" />
      <path d="M5 15V6a2 2 0 0 1 2-2h8" />
    </>
  ),
  // A page that opens outside the wallet
  out: <path d="M14 4.5h5.5V10M19.5 4.5 11 13M9.5 6.5H6A1.5 1.5 0 0 0 4.5 8v10A1.5 1.5 0 0 0 6 19.5h10a1.5 1.5 0 0 0 1.5-1.5v-3.5" />,
  info: (
    <>
      <circle cx="12" cy="12" r="9" />
      <path d="M12 11.2v5.3M12 7.7h.01" />
    </>
  ),
  // Scan a QR code: the corners of a camera's frame around the squares of a code
  scan: (
    <>
      <path d="M3.5 8V5.5a2 2 0 0 1 2-2H8M16 3.5h2.5a2 2 0 0 1 2 2V8M20.5 16v2.5a2 2 0 0 1-2 2H16M8 20.5H5.5a2 2 0 0 1-2-2V16" />
      <path d="M8 8h2.6v2.6H8zM13.4 8H16v2.6h-2.6zM8 13.4h2.6V16H8zM13.6 13.6h.01M16 13.6h.01M13.6 16h.01M16 16h.01" strokeWidth="1.6" />
    </>
  ),
  // Another one in its place
  fresh: <path d="M20.5 12a8.5 8.5 0 1 1-8.5-8.5c2.4 0 4.6 1 6.3 2.6L20.5 8m0-4.5V8H16" />,
};

function Icon({ name }: { name: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {icons[name]}
    </svg>
  );
}

/** A bar for anything that takes time. `progress` from 0 to 1, or left out when it cannot be known. */
function Bar({ active, progress }: { active: boolean; progress?: number }) {
  const known = progress !== undefined;
  return (
    <div className={`bar ${active ? (known ? "" : "running") : "idle"}`}>
      <i style={known ? { width: `${Math.round(progress * 100)}%` } : undefined} />
    </div>
  );
}

/** Says "Copied" for a moment after `copy` was called: in green, with a tick where the copy mark was */
function useCopied(text: string): [boolean, () => void] {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    void navigator.clipboard.writeText(text).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1200);
    });
  };
  return [copied, copy];
}

/** An address in a line of its own. A press anywhere on it copies it, and the line says so. */
function AddressLine({ value }: { value: string }) {
  const [copied, copy] = useCopied(value);
  return (
    <button type="button" className="address-line" onClick={copy} disabled={!value} title="Copy">
      <span className="address mono">{value}</span>
      <span className={`address-copy ${copied ? "copied" : ""}`}>
        <Icon name={copied ? "check" : "copy"} />
        {copied ? "Copied" : "Copy"}
      </span>
    </button>
  );
}

/**
 * Work that goes through steps everybody can name: a bar in as many pieces as there are steps.
 * The ones done are full, the one under way (`at`, counted from 0) moves, the rest wait.
 * With nothing under way it is not seen, and keeps its room.
 */
function Steps({ of, at }: { of: number; at: number | null }) {
  return (
    <div className={at === null ? "steps idle" : "steps"} role="progressbar" aria-valuemin={0} aria-valuemax={of} aria-valuenow={at ?? 0}>
      {Array.from({ length: of }, (_, step) => (
        <i key={step} className={at === null ? "" : step < at ? "full" : step === at ? "moving" : ""} />
      ))}
    </div>
  );
}

/** The mark of a chain dollars come from and go to */
function ChainMark({ chain }: { chain: Network }) {
  return chain === "dahba" ? (
    <img className="chain-logo" src={logo} alt="" />
  ) : chain === "solana" ? (
    <svg className="chain-logo" viewBox="0 0 32 32" aria-hidden>
      <defs>
        <linearGradient id="solana-mark" x1="5" y1="27" x2="27" y2="5" gradientUnits="userSpaceOnUse">
          <stop stopColor="#9945ff" />
          <stop offset="1" stopColor="#14f195" />
        </linearGradient>
      </defs>
      <path
        fill="url(#solana-mark)"
        d="M8.5 21.3a.9.9 0 0 1 .6-.3h18.5a.45.45 0 0 1 .3.8l-3.7 3.7a.9.9 0 0 1-.6.3H5.1a.45.45 0 0 1-.3-.8zm0-14.8a.9.9 0 0 1 .6-.3h18.5a.45.45 0 0 1 .3.8l-3.7 3.7a.9.9 0 0 1-.6.3H5.1a.45.45 0 0 1-.3-.8zm15.4 7.4a.9.9 0 0 0-.6-.3H4.8a.45.45 0 0 0-.3.8l3.7 3.7a.9.9 0 0 0 .6.3h18.5a.45.45 0 0 0 .3-.8z"
      />
    </svg>
  ) : (
    <svg className="chain-logo" viewBox="0 0 32 32" aria-hidden>
      <circle cx="16" cy="16" r="16" fill="#0052ff" />
      <path fill="#fff" d="M15.97 27C22.06 27 27 22.08 27 16S22.06 5 15.97 5C10.2 5 5.46 9.43 5 15.07h14.58v1.86H5C5.46 22.57 10.2 27 15.97 27z" />
    </svg>
  );
}

/**
 * The amount a flow ended with, under its word, with the mark of its coin in front: the coins
 * (Dahba's mark) or USD Coin's
 */
function Sum({ dollar = false, children }: { dollar?: boolean; children: ReactNode }) {
  return (
    <div className="sum">
      <CoinMark dollar={dollar} />
      <span>{children}</span>
    </div>
  );
}

/**
 * The network dollars went out or came in on, under the amount of a flow's end, by its mark and
 * its name: "on Solana". Of several, all of them: "on Solana and Base".
 */
function OnChains({ chains }: { chains: Network[] }) {
  return (
    <div className="muted on">
      on{" "}
      {chains.map((chain, at) => (
        <Fragment key={chain}>
          {at > 0 && " and "}
          <span className="named">
            <ChainMark chain={chain} />
            {CHAIN_NAMES[chain]}
          </span>
        </Fragment>
      ))}
    </div>
  );
}

/** Text that copies itself when clicked, and says so on the spot without changing its size. */
function Copy({ text, children, className = "" }: { text: string; children: ReactNode; className?: string }) {
  const [copied, copy] = useCopied(text);
  return (
    <button type="button" className={`copy ${className}`} onClick={copy} title="Copy">
      <span className={copied ? "gone" : ""}>
        <Icon name="copy" />
        {children}
      </span>
      {copied && (
        <span className="copied">
          <Icon name="check" />
          Copied
        </span>
      )}
    </button>
  );
}

/** Whether the explorer has this wallet's transactions: it knows the main network alone, neither test network */
const onExplorer = (data: Overview) => !data.test && !data.test_network;

/**
 * The mark after a transaction's id: its page on the explorer, in the browser. A browser follows
 * the link by itself; the desktop app's window opens no link, so the app is asked to. A mouse that
 * rests on it is told in words what it opens.
 */
/** Where the mouse last moved to, and whether its last move went anywhere */
let mouseAt = { x: -1, y: -1 };
let mouseMoved = false;
window.addEventListener(
  "pointermove",
  (event: PointerEvent) => {
    if (event.pointerType !== "mouse") return;
    mouseMoved = event.clientX !== mouseAt.x || event.clientY !== mouseAt.y;
    mouseAt = { x: event.clientX, y: event.clientY };
  },
  true,
);

/**
 * A mouse that rests on a thing: `onRest` is called once it has been over it for a moment. A
 * mouse that only passes over it is not resting, and neither is one that lay still while the
 * thing came up under it (a window that opens where the mouse is): the browser then says the
 * mouse came in, at the place it already was. A finger has no hover and presses.
 * `over` goes on the thing's pointer-enter and pointer-move, `off` on its pointer-leave.
 */
function useRest(onRest: () => void) {
  const resting = useRef(0);
  useEffect(() => () => clearTimeout(resting.current), []);
  const over = (event: { type: string; pointerType: string; clientX: number; clientY: number }) => {
    if (event.pointerType !== "mouse" || resting.current) return;
    const still = event.type === "pointerenter" ? event.clientX === mouseAt.x && event.clientY === mouseAt.y : !mouseMoved;
    if (still) return;
    resting.current = window.setTimeout(() => {
      resting.current = 0;
      onRest();
    }, 140);
  };
  const off = () => {
    clearTimeout(resting.current);
    resting.current = 0;
  };
  return { over, off };
}

/**
 * A word or two for a mark that has none: shown while the mouse rests on the mark, beside it on
 * its own line, or over it where there is no room beside it. A finger has no hover and presses.
 * `hint` is drawn inside the mark and not at the end of the page: a window over the screen covers
 * what is drawn there.
 */
function useHint<Mark extends HTMLElement>() {
  const mark = useRef<Mark>(null);
  const words = useRef<HTMLSpanElement>(null);
  const [over, setOver] = useState(false);
  const [place, setPlace] = useState<CSSProperties>();
  const rest = useRest(() => setOver(true));

  useLayoutEffect(() => {
    const at = mark.current?.getBoundingClientRect();
    const size = words.current?.getBoundingClientRect();
    if (!over || !at || !size) return setPlace(undefined);
    const edge = 8;
    // Beside the mark, on its own line, where it covers nothing of the row; over the mark where
    // there is no room beside it (at the end of a line in a window)
    if (at.right + size.width + edge <= window.innerWidth) {
      return setPlace({ left: at.right, top: at.top + at.height / 2 - size.height / 2 });
    }
    const left = Math.max(edge, Math.min(at.left + at.width / 2 - size.width / 2, window.innerWidth - size.width - edge));
    const above = at.top - 2 - size.height;
    setPlace({ left, top: above >= edge ? above : at.bottom + 2 });
  }, [over]);

  useEffect(() => {
    if (!over) return;
    const close = () => setOver(false);
    window.addEventListener("scroll", close, true);
    window.addEventListener("resize", close);
    return () => {
      window.removeEventListener("scroll", close, true);
      window.removeEventListener("resize", close);
    };
  }, [over]);

  const leave = () => {
    rest.off();
    setOver(false);
  };
  const hint = (said: string) =>
    over && (
      <span ref={words} role="tooltip" className="info-text hint" style={place ?? { left: 0, top: 0, visibility: "hidden" }}>
        {said}
      </span>
    );
  return { mark, enter: rest.over, leave, hint };
}

function Explore({ id }: { id: string }) {
  const { mark, enter, leave, hint } = useHint<HTMLAnchorElement>();
  return (
    <a
      ref={mark}
      className="explore"
      href={explorerLink(id)}
      target="_blank"
      rel="noopener noreferrer"
      aria-label="View on explorer"
      onPointerEnter={enter}
      onPointerMove={enter}
      onPointerLeave={leave}
      onClick={(event) => {
        leave();
        if (__WEB__) return;
        event.preventDefault();
        void api.explorer(id).catch(() => {});
      }}
    >
      <Icon name="out" />
      {hint("View on explorer")}
    </a>
  );
}

/**
 * The small mark at the end of Receive's line under the address: another address in its place.
 * Rarely wanted, so it is no button of the window's foot. It turns while the address is made.
 */
function NewAddress({ busy, onPress }: { busy: boolean; onPress: () => void }) {
  const { mark, enter, leave, hint } = useHint<HTMLButtonElement>();
  return (
    <button
      ref={mark}
      type="button"
      className={`new-address ${busy ? "turning" : ""}`}
      aria-label="New address"
      disabled={busy}
      onPointerEnter={enter}
      onPointerMove={enter}
      onPointerLeave={leave}
      onClick={() => {
        leave();
        onPress();
      }}
    >
      <Icon name="fresh" />
      {hint("New address")}
    </button>
  );
}

/** A button that copies `text`. */
function CopyButton({ text, label = "Copy", className = "" }: { text: string; label?: string; className?: string }) {
  const [copied, copy] = useCopied(text);
  return (
    <button type="button" className={`btn ${className} ${copied ? "copied" : ""}`} onClick={copy}>
      {copied ? "Copied" : label}
    </button>
  );
}

/** An amount of coins. With a `price` (dollars for one coin) what it is worth follows in brackets: 1,000 DAH ($0.13) */
function Amount({ value, price }: { value: string; price?: number | null }) {
  const worth = worthOf(value, price);
  const coins = (
    <>
      {pretty(value)} <span className="unit">{TICKER}</span>
    </>
  );
  if (!worth) return coins;
  // Two pieces, so that a line with no room for both keeps the coins and its height
  return (
    <span className="priced">
      <span className="coins">{coins}</span> <span className="worth">{worth}</span>
    </span>
  );
}

/** What an amount of coins is worth, in brackets: ($0.13). Nothing without a price or an amount. */
function worthOf(amount: string, price?: number | null): string {
  return price != null && price > 0 && Number(amount) > 0 ? `(${usd(Number(amount) * price)})` : "";
}

/** Whether figures that are only read show whole. Kept for the next time, and the same on every screen. */
const EXACT = "dahba.exact";
const exactWatchers = new Set<() => void>();
let exactNow = (() => {
  try {
    return localStorage.getItem(EXACT) === "1";
  } catch {
    return false;
  }
})();

function useExact(): [boolean, () => void] {
  const exact = useSyncExternalStore(
    (watcher) => {
      exactWatchers.add(watcher);
      return () => void exactWatchers.delete(watcher);
    },
    () => exactNow,
  );
  const toggle = () => {
    exactNow = !exactNow;
    try {
      localStorage.setItem(EXACT, exactNow ? "1" : "0");
    } catch {
      // The pick then lasts until the wallet is closed
    }
    for (const watcher of exactWatchers) watcher();
  };
  return [exact, toggle];
}

/**
 * The wallet's payments that the node has and no block yet (see `onway.ts`). One is dropped when
 * its transaction shows among the wallet's newest payments.
 */
function useOnWay(activity: ActivityRow[]): OnWay[] {
  const all = useSyncExternalStore(watchOnWay, onWayNow);
  // Worked out at every drawing: it is a few rows, and the time is part of it
  const waiting = stillOnWay(all, new Set(activity.map((row) => row.id)));
  const count = waiting.length;
  useEffect(() => keepOnWay(stillOnWay(onWayNow(), new Set(activity.map((row) => row.id)))), [count, activity]);
  return waiting;
}

/** How long after it was sent a payment that is in no block is asked about, and how often from then on */
const [ASKED_AFTER, ASKS_EVERY] = [90_000, 20_000];

/**
 * Finds the payments that were not sent after all. One that is in no block a good while after it
 * was sent is asked about: where the node holds it no longer (it was started anew, or let the
 * payment go), nothing of it left the wallet, and the list says "Not sent" where it said "On its
 * way". Only a wallet that is up to date asks, or a payment in a block it has not read yet would
 * count as gone; and only the second answer in a row is believed. Nothing is asked while nothing
 * is that old.
 */
function useNotSent(data: Overview | null) {
  const all = useSyncExternalStore(watchOnWay, onWayNow);
  const [now, setNow] = useState(() => Date.now());
  const landed = new Set(data?.activity.map((row) => row.id));
  // One that is still being made was not handed to the node yet: there is nothing to ask about
  const waiting = all.filter((entry) => !entry.lost && !entry.making && !landed.has(entry.id));
  const old = waiting.filter((entry) => now - entry.time >= ASKED_AFTER).map((entry) => entry.id);
  const upToDate = data?.up_to_date ?? false;
  const misses = useRef(new Map<string, number>());
  // The moment the youngest of them is old enough is waited for, and nothing else is
  const next = waiting.filter((entry) => now - entry.time < ASKED_AFTER).reduce((soonest, entry) => Math.min(soonest, entry.time + ASKED_AFTER), Infinity);
  useEffect(() => {
    if (next === Infinity) return;
    const timer = setTimeout(() => setNow(Date.now()), Math.max(0, next - Date.now()) + 50);
    return () => clearTimeout(timer);
  }, [next]);
  const key = old.join(",");
  useEffect(() => {
    if (!upToDate || old.length === 0) return;
    let alive = true;
    const ask = () =>
      void api
        .waits(old)
        .then((held) => {
          if (!alive) return;
          const gone: string[] = [];
          for (const id of old) {
            if (held.includes(id)) misses.current.delete(id);
            else {
              const times = (misses.current.get(id) ?? 0) + 1;
              misses.current.set(id, times);
              if (times >= 2) gone.push(id);
            }
          }
          if (gone.length > 0) lostNow(gone);
        })
        .catch(() => undefined);
    ask();
    const timer = setInterval(ask, ASKS_EVERY);
    return () => {
      alive = false;
      clearInterval(timer);
    };
    // `key` stands for the payments asked about
  }, [key, upToDate]);
}

/**
 * A figure that is only read (a balance, a row of the transactions): in short at first, 8.4B,
 * and whole at a press on any of them. Hovering over a short one shows the whole figure. Where
 * money is sent, figures are always whole and none of this is used.
 * A `steady` one keeps the number of its decimals, so that a balance that goes up while it is looked
 * at (mining) keeps its width and what stands beside it does not move.
 */
function figure(value: string, exact: boolean, toggle: () => void, steady = false) {
  const whole = pretty(value);
  const shown = exact ? inFull(value, steady) : brief(value, steady);
  // The whole figure, for whoever reads the screen from outside (the end-to-end tests)
  const read = { "data-exact": value };
  // A figure that reads the same in short and whole has nothing to show at a press, so it takes none
  if (brief(value) === whole) return { shown, props: read };
  return {
    shown,
    props: {
      ...read,
      title: exact ? undefined : `${whole} ${TICKER}`,
      role: "button",
      tabIndex: 0,
      onClick: toggle,
      onKeyDown: (event: KeyboardEvent) => {
        if (event.key !== "Enter" && event.key !== " ") return;
        event.preventDefault();
        toggle();
      },
    },
  };
}

/** One of the wallet's two balances by name, with its mark: the same wherever a balance is named. */
function Kind({ kind }: { kind: Balance }) {
  return (
    <span className="kind-name">
      <Icon name={kind === "private" ? "shield" : "globe"} />
      {kind === "private" ? "Private" : "Public"}
    </span>
  );
}

/**
 * A small "i" after a name. What it has to say shows while the mouse rests on it and at a press, and
 * goes at a press anywhere else, at Escape and when the page moves under it. It is drawn over the
 * page at a place worked out from the "i", so no row grows and nothing cuts it off. With `word`
 * the name is part of it: the word and its "i" are one thing to rest on or press.
 */
function Info({ label, word, children }: { label: string; word?: ReactNode; children: ReactNode }) {
  const button = useRef<HTMLButtonElement>(null);
  const text = useRef<HTMLSpanElement>(null);
  const [pinned, setPinned] = useState(false);
  const [over, setOver] = useState(false);
  const rest = useRest(() => setOver(true));
  const [place, setPlace] = useState<CSSProperties>();
  const shown = pinned || over;

  useLayoutEffect(() => {
    const at = button.current?.getBoundingClientRect();
    const size = text.current?.getBoundingClientRect();
    if (!shown || !at || !size) return setPlace(undefined);
    const edge = 12;
    // Under the "i", or under the start of the word it stands after
    const from = word ? at.left : at.left + at.width / 2 - 26;
    const left = Math.max(edge, Math.min(from, window.innerWidth - size.width - edge));
    const below = at.bottom + 4;
    const above = at.top - 4 - size.height;
    setPlace({ left, top: below + size.height > window.innerHeight - edge && above >= edge ? above : below });
  }, [shown]);

  useEffect(() => {
    if (!shown) return;
    const close = () => {
      setPinned(false);
      setOver(false);
    };
    const press = (event: PointerEvent) => {
      if (!button.current?.contains(event.target as Node)) close();
    };
    const key = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    document.addEventListener("pointerdown", press, true);
    document.addEventListener("keydown", key);
    window.addEventListener("scroll", close, true);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("pointerdown", press, true);
      document.removeEventListener("keydown", key);
      window.removeEventListener("scroll", close, true);
      window.removeEventListener("resize", close);
    };
  }, [shown]);

  return (
    <>
      <button
        ref={button}
        type="button"
        className={word ? "info worded" : "info"}
        aria-label={`About: ${label}`}
        aria-expanded={shown}
        onClick={() => setPinned(!pinned)}
        onBlur={() => setPinned(false)}
        onPointerEnter={rest.over}
        onPointerMove={rest.over}
        onPointerLeave={() => {
          rest.off();
          setOver(false);
        }}
      >
        {word}
        <Icon name="info" />
      </button>
      {shown &&
        createPortal(
          <span ref={text} role="tooltip" className="info-text" style={place ?? { left: 0, top: 0, visibility: "hidden" }}>
            {children}
          </span>,
          // In a window over the screen it is drawn in the window: the window covers the page
          button.current?.closest("dialog") ?? document.body,
        )}
    </>
  );
}

/** The name of a Settings row with an "i" after it, which stays on the line of the name's last word. */
function Name({ children, info }: { children: string; info: ReactNode }) {
  const last = children.lastIndexOf(" ") + 1;
  return (
    <div className="name">
      {children.slice(0, last)}
      <span className="nowrap">
        {children.slice(last)}
        <Info label={children}>{info}</Info>
      </span>
    </div>
  );
}

/* ---------- a browser's Back and Forward ---------- */

/**
 * In a browser the wallet's places are steps of the page's history: Back goes to the place before,
 * not off the page, and a refresh keeps the place. The place is the end of the address (`#settings`;
 * Home has none). The desktop window has no Back, and none of this runs there.
 */
const PLACES: readonly View[] = ["home", "transactions", "settings"];

/**
 * The desktop window's place, kept while its page is loaded anew: newer screens come by a reload
 * of the page (`useUpdate`), and whoever was at Mining is at Mining after it. Kept for as long as
 * the window is; an app that was opened starts at Home.
 */
const PLACE_KEPT = "dahba.place";
const DESKTOP_PLACES: readonly View[] = ["home", "transactions", "mining", "settings"];
function placeKept(): View {
  try {
    const named = sessionStorage.getItem(PLACE_KEPT) as View;
    return DESKTOP_PLACES.includes(named) ? named : "home";
  } catch {
    return "home";
  }
}

function placeNow(): View {
  const named = location.hash.slice(1) as View;
  return PLACES.includes(named) ? named : "home";
}

/** The step a window over the screen adds, so that Back closes the window and stays at the place */
const WINDOW_STEP = "dahba-window";
const atWindowStep = () => (history.state as { step?: string } | null)?.step === WINDOW_STEP;
/** How many windows are over the screen */
let windowsOpen = 0;
/** Whether the page is on its way back off a window's step: asked once, it is not asked again */
let leavingWindowStep = false;
if (__WEB__) addEventListener("popstate", () => (leavingWindowStep = false));

/** Leaves a window's step that has no window any more */
function dropWindowStep() {
  if (windowsOpen > 0 || leavingWindowStep || !atWindowStep()) return;
  leavingWindowStep = true;
  history.back();
}

/** Counts a window in and out; the step is added with the first and taken back after the last */
function useWindowStep() {
  useEffect(() => {
    if (!__WEB__) return;
    windowsOpen += 1;
    if (!atWindowStep()) history.pushState({ step: WINDOW_STEP }, "");
    return () => {
      windowsOpen -= 1;
      // Not at once: a window that follows this one in the same moment keeps the step
      setTimeout(dropWindowStep);
    };
  }, []);
}

function usePlace(): [View, (to: View) => void] {
  const [view, setView] = useState<View>(() => (__WEB__ ? placeNow() : placeKept()));
  useEffect(() => {
    if (!__WEB__) return;
    // A page that was refreshed with a window open has the window's step and no window
    dropWindowStep();
    const moved = () => {
      // Forward onto the step of a window that was closed: there is nothing there
      dropWindowStep();
      if (windowsOpen > 0 && !atWindowStep()) {
        // Back with a window open: the window is asked to close, as Escape asks it. One that is
        // busy stays, and so does its step.
        for (const open of document.querySelectorAll("dialog[open]")) open.dispatchEvent(new Event("cancel", { cancelable: true }));
        setTimeout(() => {
          if (windowsOpen > 0 && !atWindowStep()) history.pushState({ step: WINDOW_STEP }, "");
        });
      }
      setView(placeNow());
    };
    addEventListener("popstate", moved);
    return () => removeEventListener("popstate", moved);
  }, []);
  const go = useCallback((to: View) => {
    setView(to);
    if (!__WEB__) {
      try {
        sessionStorage.setItem(PLACE_KEPT, to);
      } catch {
        // A window that may keep nothing starts at Home after a reload, as it did
      }
      return;
    }
    if (to === placeNow()) return;
    const address = to === "home" ? location.pathname + location.search : `#${to}`;
    // A window's step that is still there (its window closed this moment) becomes the place's
    if (atWindowStep()) history.replaceState(null, "", address);
    else history.pushState(null, "", address);
  }, []);
  return [view, go];
}

/** What the word Private says of itself in Send */
const PRIVATE_SEND = "A private payment shows no sender on the chain. To a private address, the receiver and the amount are hidden too. To a public address, that address and the amount can be seen.";
/** And in Receive */
const PRIVATE_RECEIVE = "A payment to a private address shows no receiver on the chain. Sent from a private balance, the sender and the amount are hidden too.";

/**
 * Private, on or off, in Send and in Receive, for every coin: the word, which says how it is
 * private at a rest or a press and switches nothing, and the switch right after it. `spare`:
 * unseen and out of reach, keeping its room, where there is nothing to switch (another network),
 * so that a window is one size.
 */
function PrivateLine({
  on = false,
  onChange,
  about,
  disabled = false,
  spare = false,
  className = "private-line",
}: {
  on?: boolean;
  onChange?: (on: boolean) => void;
  about: string;
  disabled?: boolean;
  spare?: boolean;
  className?: string;
}) {
  return (
    <div className={`${className} ${spare ? "spare" : ""}`} aria-hidden={spare || undefined} inert={spare || undefined}>
      <Info label="Private" word={<Kind kind="private" />}>
        {about}
      </Info>
      <Toggle on={on} onChange={(next) => onChange?.(next)} label="Private" disabled={disabled} />
    </div>
  );
}

/** An on/off switch */
function Toggle({ on, onChange, label, disabled = false }: { on: boolean; onChange: (on: boolean) => void; label: string; disabled?: boolean }) {
  return <input type="checkbox" role="switch" className="switch" checked={on} onChange={(event) => onChange(event.target.checked)} aria-label={label} disabled={disabled} />;
}

/**
 * A window over the screen. Its cross, Escape and a click beside it close it, except while `busy`.
 * What is marked `data-first` inside it is where typing starts.
 */
function Dialog({ title = "", busy = false, onClose, children }: { title?: string; busy?: boolean; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  useWindowStep();
  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (!dialog.open) dialog.showModal();
    // With nothing to type into, the window itself takes the keyboard, so that no button looks picked
    (dialog.querySelector<HTMLElement>("[data-first]") ?? dialog).focus();
  }, []);
  const close = () => {
    if (!busy) onClose();
  };
  return (
    <dialog
      ref={ref}
      className="dialog"
      tabIndex={-1}
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
      onMouseDown={(event) => event.target === ref.current && close()}
    >
      <div className="sheet">
        <header>
          {title && <h1>{title}</h1>}
          <button type="button" className="close" onClick={close} disabled={busy} aria-label="Close">
            <Icon name="close" />
          </button>
        </header>
        {children}
      </div>
    </dialog>
  );
}

/** Whether the part that asks is still on screen: what a press began goes on after its window is closed */
function useOpen() {
  const open = useRef(true);
  useEffect(() => {
    open.current = true;
    return () => {
      open.current = false;
    };
  }, []);
  return open;
}

/**
 * How a flow ended, in the middle of its window: a ring, what happened in a word, and under it the
 * amount and whatever else is given. While the payment is `coming` the ring turns, as long as
 * `progress` (0 to 1) where that is known; when it is there the ring closes and a tick is drawn in
 * it, in the same place, so nothing on the window moves. The window says its own name no more: the
 * word here is its heading.
 */
function Outcome({ title, state = "done", progress, icon = "send", children }: { title: string; state?: "coming" | "done" | "failed"; progress?: number; icon?: string; children?: ReactNode }) {
  // A closed ring looks the same however it is turned: once it has closed it turns no more
  const [still, setStill] = useState(false);
  useEffect(() => {
    if (state === "coming") return setStill(false);
    const timer = setTimeout(() => setStill(true), 900);
    return () => clearTimeout(timer);
  }, [state]);
  const marks = state === "done" ? "tick" : state === "failed" ? "tick coming failed" : "tick coming";
  // Never so short an arc that it reads as a dot, never closed before it is there
  const arc = state === "coming" && progress !== undefined ? { strokeDashoffset: 100 - Math.min(94, Math.max(14, progress * 100)) } : undefined;
  return (
    <div className="done">
      <div className={still ? `${marks} still` : marks}>
        <svg className="ring" viewBox="0 0 80 80" aria-hidden="true">
          <circle className="track" cx="40" cy="40" r="38" />
          <circle className="arc" cx="40" cy="40" r="38" pathLength={100} style={arc} />
        </svg>
        <span className="mark way">
          <Icon name={state === "failed" ? "close" : icon} />
        </span>
        <svg className="mark ok" viewBox="0 0 24 24" aria-hidden="true">
          <path d="M5 12.5 9.5 17 19 7.5" pathLength={1} />
        </svg>
      </div>
      <h1 key={title}>{title}</h1>
      {children}
    </div>
  );
}

/**
 * A window's form with, unseen in the same place, the form the window shows for its other coin
 * (`beside`) and what the window turns into at the press (`end`): the window is as tall as the
 * tallest of them, whatever is in them, so it does not change size when the coin is switched, nor
 * when the payment goes out. Nothing of the unseen ones can be reached.
 */
function Stack({ beside, end, unseen = false, children }: { beside?: ReactNode; end?: ReactNode; unseen?: boolean; children: ReactNode }) {
  if (!beside && !end) return <>{children}</>;
  return (
    // (`unseen`: the whole of it is another window's sizer. It has a name of its own, so that
    // `.stack > .form` stays the one form that is there to be filled in)
    <div className={unseen ? "pile" : "stack"}>
      {children}
      {beside && (
        <div className="sizer" aria-hidden inert>
          {beside}
        </div>
      )}
      {end && (
        <div className="sizer" aria-hidden inert>
          {end}
        </div>
      )}
    </div>
  );
}

/**
 * The words of a seed phrase. The style sheet numbers them, so that a click on a word picks the word
 * alone, without its number. With `steady`, the words of a new wallet take two columns of six rows.
 */
function Words({ phrase, steady = false }: { phrase: string; steady?: boolean }) {
  const words = phrase.split(" ");
  return (
    <div className={`words mono ${steady && words.length <= 12 ? "two" : ""}`}>
      {words.map((word, index) => (
        <span key={index}>{word}</span>
      ))}
    </div>
  );
}

/** A password field with an eye at its end, which shows what was typed and hides it again. */
function PasswordInput({
  value,
  onChange,
  placeholder,
  className = "",
  first = false,
  fresh = false,
}: {
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  className?: string;
  /** Typing starts here */
  first?: boolean;
  /** A password being chosen, not one the wallet has: a browser then offers none it has kept for the page */
  fresh?: boolean;
}) {
  const [shown, setShown] = useState(false);
  return (
    <div className={`secret ${className}`}>
      <input
        type={shown ? "text" : "password"}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        placeholder={placeholder}
        spellCheck={false}
        autoCapitalize="off"
        autoCorrect="off"
        autoComplete={fresh ? "new-password" : "current-password"}
        autoFocus={first}
      />
      <button type="button" onClick={() => setShown(!shown)} title={shown ? "Hide password" : "Show password"} aria-label={shown ? "Hide password" : "Show password"}>
        <Icon name={shown ? "eye-off" : "eye"} />
      </button>
    </div>
  );
}

/**
 * A wallet restored from its seed phrase reads the chain from its first block, and what it holds
 * shows up block by block. Until it has read all of it, its figures are not shown: a zero, or a
 * part of the balance, reads as coins gone. Kept in the browser, so every screen of one wallet
 * knows (the extension's popup after a restore in a tab) and a locked wallet still does.
 */
const RESTORING = "dahba.restoring";

/** `restored`: its figures wait for the chain. `new`: made here, so its zero is true. Nothing kept once it has read the chain. */
type Reading = "restored" | "new" | null;

function markReading(as: Reading) {
  try {
    if (as) localStorage.setItem(RESTORING, as === "restored" ? "1" : "new");
    else localStorage.removeItem(RESTORING);
  } catch {
    // Without it a zero is still not shown while the wallet reads
  }
}

function readingAs(): Reading {
  try {
    const kept = localStorage.getItem(RESTORING);
    return kept === "1" ? "restored" : kept === "new" ? "new" : null;
  } catch {
    return null;
  }
}

/**
 * Whether the wallet's figures are held back because it has yet to read the chain: all the while
 * a restored wallet reads it for the first time, and for any other wallet that holds nothing as
 * far as it has read and is behind, but for one that was made here and never read the chain: that
 * one holds nothing. `syncing` is being behind for longer than a moment: once a wallet was up to
 * date, a block or two it has yet to read hides nothing.
 */
function useReading(data: Overview | null, syncing: boolean): boolean {
  const [as, setAs] = useState(readingAs);
  const settled = useRef(false);
  // A network of this computer alone has nothing to read before its first block is made
  const read = data !== null && data.up_to_date && (data.test || data.blocks > 0);
  if (read) settled.current = true;
  useEffect(() => {
    if (!read) return;
    markReading(null);
    setAs(null);
  }, [read]);
  if (!data || read || as === "new") return false;
  const holdsNothing = !/[1-9]/.test(data.total);
  return as === "restored" || (holdsNothing && (settled.current ? syncing : true));
}

/**
 * About how many milliseconds the rest of the chain will take the wallet, going by how fast the
 * last minute went. Nothing before there are ten seconds to go by, and nothing while it stands.
 */
function useLeft(part: number | null | undefined): number | null {
  const seen = useRef<{ at: number; part: number }[]>([]);
  if (part == null || part >= 1) {
    seen.current = [];
    return null;
  }
  const now = Date.now();
  // Reading from the start again: what went before says nothing of what is left
  if (seen.current.length > 0 && part < seen.current[seen.current.length - 1].part) seen.current = [];
  const list = seen.current;
  if (list.length === 0 || list[list.length - 1].part !== part) list.push({ at: now, part });
  while (list.length > 2 && now - list[0].at > 60_000) list.shift();
  const [passed, read] = [now - list[0].at, part - list[0].part];
  return passed < 10_000 || read <= 0 ? null : ((1 - part) * passed) / read;
}

/** A time left, in the largest unit that says it */
function about(ms: number): string {
  const minutes = Math.ceil(ms / 60_000);
  return minutes < 2 ? "1 min left" : minutes < 90 ? `${minutes} min left` : `${Math.round(minutes / 60)} h left`;
}

/**
 * True once `on` has held for `ms` without a break. What comes and goes within a moment is never
 * shown, so the screen does not blink.
 */
function useLasting(on: boolean, ms: number): boolean {
  const [lasting, setLasting] = useState(false);
  useEffect(() => {
    if (!on) return setLasting(false);
    const timer = setTimeout(() => setLasting(true), ms);
    return () => clearTimeout(timer);
  }, [on, ms]);
  return on && lasting;
}

/**
 * True while `on`, and for `ms` after it. What goes and is back within moments (the line for what
 * can be spent, while every few seconds the newest rewards become spendable) stays instead.
 */
function useLingering(on: boolean, ms: number): boolean {
  const [lingering, setLingering] = useState(on);
  useEffect(() => {
    if (on) return setLingering(true);
    const timer = setTimeout(() => setLingering(false), ms);
    return () => clearTimeout(timer);
  }, [on, ms]);
  return on || lingering;
}

function message(error: unknown): string {
  return typeof error === "string" ? error : "Something went wrong. Try again.";
}

/**
 * The class of a field that was left empty when the main button was pressed: red, and moved once.
 * `count` is how many times it was pressed that way; each press moves the field again.
 */
function missedClass(missing: boolean, count: number): string {
  return missing && count > 0 ? `missed ${count % 2 ? "odd" : "even"}` : "";
}

/* ---------- before the wallet is open ---------- */

/** Where the wallet is kept, as the screens say it */
const HERE = __WEB__ ? "in this browser" : "on this computer";

/**
 * The first screens: a wallet is made or restored.
 *
 * `replacing`: the same steps under a password that was forgotten, which nothing can bring back.
 * The wallet they end in takes the place of the locked one, at the last press and not before, so
 * going back leaves everything as it was.
 */
function Welcome({ onDone, replacing = false, onBack }: { onDone: () => void; replacing?: boolean; onBack?: () => void }) {
  const [step, setStep] = useState<"start" | "create" | "restore">("start");
  const [phrase, setPhrase] = useState("");
  // The words of the new wallet, once made: going back and coming again shows the same ones, so
  // that words already written down are the wallet's words
  const made = useRef("");
  const [saved, setSaved] = useState(false);
  // How many times the wallet was asked for before the box was ticked: each one points at the box again
  const [missed, setMissed] = useState(0);
  // The same for the box that says the wallet here now is replaced
  const [agreed, setAgreed] = useState(false);
  const [missedAgreed, setMissedAgreed] = useState(0);
  const [password, setPassword] = useState("");
  const [again, setAgain] = useState("");
  // In a browser the wallet always has a password; how many times it was asked for without one
  const [missedPassword, setMissedPassword] = useState(0);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  // The words of a new wallet come from the wallet's engine, which in a browser may still be on
  // its way when this screen stands: the press then waits for it, and its button says so
  const [starting, setStarting] = useState(false);
  const begin = async (next: "create" | "restore") => {
    if (starting) return;
    setError("");
    setStarting(next === "create");
    try {
      if (next === "create") made.current ||= await api.newSeedPhrase();
      setPhrase(next === "create" ? made.current : "");
      setSaved(false);
      setMissed(0);
      setAgreed(false);
      setMissedAgreed(0);
      setStep(next);
    } catch (err) {
      setError(message(err));
    }
    setStarting(false);
  };

  const finish = async () => {
    if (step === "create" && !saved) return setMissed((count) => count + 1);
    if (step === "restore" && phrase.trim().split(/\s+/).length !== SEED_WORDS) return setError(`A seed phrase has ${SEED_WORDS} words.`);
    if (replacing && !agreed) return setMissedAgreed((count) => count + 1);
    if (__WEB__ && password.length < 8) return setMissedPassword((count) => count + 1);
    if (password && password.length < 8) return setError("Use a password of at least 8 characters, or none.");
    if (password !== again) return setError("The two passwords are different.");
    setBusy(true);
    setError("");
    try {
      walletIs(step === "restore");
      await api.createWallet(phrase.trim(), password, replacing);
      forgetOnWay();
      // A restored wallet has the whole chain to read before its figures are its own. One made
      // just now holds nothing, and says so while it reads.
      markReading(step === "restore" ? "restored" : "new");
      onDone();
    } catch (err) {
      setError(message(err));
    }
    setBusy(false);
  };

  const back = (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M15 5l-7 7 7 7" />
    </svg>
  );

  if (step === "start" && replacing) {
    return (
      <div className="center">
        <div className="box">
          <button className="back" onClick={onBack}>
            {back}
            Back
          </button>
          <div className="hero">
            <img src={logo} alt="" />
            <h1>Forgot password?</h1>
          </div>
          <p className="muted forgot-note">
            A password cannot be reset. Restore your wallet with its seed phrase and set a new password, or start a new wallet. Either one replaces the wallet {HERE}. Without its seed phrase, its coins are lost.
          </p>
          <button className="btn primary wide big" onClick={() => void begin("restore")}>
            Restore with seed phrase
          </button>
          <Button className="btn wide big" busy={starting} onClick={() => void begin("create")}>
            Create a new wallet
          </Button>
          <p className="note error">{error}</p>
        </div>
      </div>
    );
  }

  if (step === "start") {
    return (
      <div className="center">
        <div className="box">
          <div className="hero">
            <img src={logo} alt="" />
            <h1>DAHBA</h1>
          </div>
          <Button busy={starting} onClick={() => void begin("create")}>
            Create a new wallet
          </Button>
          <button className="btn wide big" onClick={() => void begin("restore")}>
            I already have a wallet
          </button>
          <p className="note error">{error}</p>
        </div>
      </div>
    );
  }

  const creating = step === "create";
  return (
    <div className="center tight">
      <div className="box setup">
        <button className="back" onClick={() => setStep("start")} disabled={busy}>
          {back}
          Back
        </button>
        <h1>{creating ? "Your seed phrase" : "Restore your wallet"}</h1>
        {creating ? (
          <>
            <p className="muted">Write these {SEED_WORDS} words down in order. Anyone who has them can spend your coins.</p>
            <Words phrase={phrase} steady />
            <div>
              <CopyButton text={phrase} className="copy-words" />
            </div>
          </>
        ) : (
          <label className="field">
            Seed phrase
            <textarea rows={4} className="mono" placeholder={`${SEED_WORDS} words`} value={phrase} onChange={(event) => setPhrase(event.target.value)} spellCheck={false} autoCapitalize="off" autoCorrect="off" autoComplete="off" />
          </label>
        )}
        <div className="pair" onKeyDown={(event) => event.key === "Enter" && event.target instanceof HTMLInputElement && !busy && void finish()}>
          <label className="field">
            {__WEB__ ? (
              <span>
                Password
                <span className="star" title="Required">
                  *
                </span>
              </span>
            ) : (
              "Password (optional)"
            )}
            <PasswordInput value={password} onChange={setPassword} placeholder="At least 8 characters" className={missedClass(password.length < 8, missedPassword)} fresh />
          </label>
          <label className="field">
            Password again
            <PasswordInput value={again} onChange={setAgain} fresh />
          </label>
        </div>
        <p className={`note holds ${error ? "error" : ""}`} data-holds={PASSWORD_LINE}>
          <span>{error || PASSWORD_LINE}</span>
        </p>
        {creating && (
          <label key={missed} className={`check ${missed && !saved ? "missed" : ""}`}>
            <input type="checkbox" checked={saved} onChange={(event) => setSaved(event.target.checked)} />I wrote the words down
            <span className="star" title="Required">
              *
            </span>
          </label>
        )}
        {replacing && (
          <label key={`agreed-${missedAgreed}`} className={`check ${missedAgreed && !agreed ? "missed" : ""}`}>
            <input type="checkbox" checked={agreed} onChange={(event) => setAgreed(event.target.checked)} />
            Replace the wallet {HERE}
            <span className="star" title="Required">
              *
            </span>
          </label>
        )}
        <Button busy={busy} onClick={() => void finish()}>
          {creating ? "Create wallet" : "Restore wallet"}
        </Button>
      </div>
    </div>
  );
}

/**
 * What the wallet holds, read while the password screen still stands and its button turns: the
 * wallet then opens whole, with its figures, and not as empty lines that fill a moment later.
 */
let first: { overview: Overview; tokens: Tokens | null } | null = null;
/** A wallet that takes longer to say what it holds opens without, as it did before */
const FIRST_WITHIN = 1500;

async function readFirst() {
  first = null;
  const read = Promise.all([api.overview(), api.tokens().catch(() => null)])
    .then(([overview, tokens]) => void (first = { overview, tokens }))
    .catch(() => undefined);
  await Promise.race([read, new Promise((resolve) => setTimeout(resolve, FIRST_WITHIN))]);
}

/** `onForgot`: there where a wallet can take the place of this one, for a password that was forgotten */
function Unlock({ onDone, typeAtOnce = false, onForgot }: { onDone: () => void; typeAtOnce?: boolean; onForgot?: () => void }) {
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [missed, setMissed] = useState(0);

  const unlock = async () => {
    if (!password) return setMissed((count) => count + 1);
    setBusy(true);
    setError("");
    try {
      await api.unlock(password);
      await readFirst();
      onDone();
    } catch (err) {
      setError(message(err));
    }
    setBusy(false);
  };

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
          <h1>Welcome back</h1>
        </div>
        <label className="field">
          Password
          <PasswordInput value={password} onChange={setPassword} className={missedClass(!password, missed)} first={typeAtOnce} />
        </label>
        <div className="foot">
          <p className={`note ${error ? "error" : ""}`}>{error}</p>
          <Button busy={busy}>Unlock</Button>
          {onForgot && (
            <button type="button" className="forgot" onClick={onForgot} disabled={busy}>
              Forgot password?
            </button>
          )}
        </div>
      </form>
    </div>
  );
}

/* ---------- the wallet ---------- */

/* ---------- transactions ---------- */

/** The presses above the list. Each shows the kinds named, and "All" every kind but the quiet ones. */
const GROUPS: readonly [string, readonly Kind[]][] = [
  ["Sent", ["sent", "sent_privately"]],
  ["Received", ["received", "received_privately"]],
  ["Moved", ["moved_to_private", "moved_to_public"]],
  ["Mined", ["mined"]],
];
/** The kinds one by one, in the words of the rows */
const KIND_WORDS: Record<Kind, string> = {
  sent: "Sent",
  sent_privately: "Sent privately",
  received: "Received",
  received_privately: "Received privately",
  moved_to_private: "Moved to private",
  moved_to_public: "Moved to public",
  mined: "Mined",
  combined: "Combined",
  swapped: "Swapped",
};
/** How many rows the list starts with, and how many "Show more" adds */
const ROWS = 200;
/** The most the wallet hands out at once */
const ROWS_AT_MOST = 2000;
/**
 * The kinds that are the wallet's own housekeeping and no payment of the user's. They are out of
 * the list, under "All" too, until their tick under "More" is set.
 */
const QUIET: readonly Kind[] = ["combined"];
/** The kinds not shown, kept in this browser. Kept by what is left out, so that a kind a later version adds shows. */
const HIDDEN = "dahba.transactions.2";
/** Where the pick was kept while the quiet kinds were shown like any other */
const HIDDEN_BEFORE = "dahba.transactions";

function keptKinds(key: string): Kind[] | null {
  try {
    const list: unknown = JSON.parse(localStorage.getItem(key) ?? "null");
    return Array.isArray(list) ? KINDS.filter((kind) => list.includes(kind)) : null;
  } catch {
    return null;
  }
}

function keptHidden(): Kind[] {
  // A pick of before the quiet kinds went out of the list is kept, with them left out
  const hidden = keptKinds(HIDDEN) ?? KINDS.filter((kind) => QUIET.includes(kind) || keptKinds(HIDDEN_BEFORE)?.includes(kind));
  return hidden.length < KINDS.length ? hidden : [...QUIET];
}

/** Whether `hidden` is what "All" shows: every kind but the quiet ones */
function showsAll(hidden: readonly Kind[]): boolean {
  return KINDS.every((kind) => hidden.includes(kind) === QUIET.includes(kind));
}

/** Whether leaving `hidden` out shows exactly `kinds` */
function showsOnly(hidden: readonly Kind[], kinds: readonly Kind[]): boolean {
  return KINDS.every((kind) => hidden.includes(kind) !== kinds.includes(kind));
}

/** The list of transactions as it is shown: which kinds, how many rows, and what the wallet answered */
type History = {
  list: Transactions | null;
  hidden: readonly Kind[];
  /** A pick was made and the wallet has not answered it yet */
  waiting: boolean;
  show: (hidden: Kind[]) => void;
  more: () => void;
  /** Asks the wallet again. The answer is put on screen by calling what this resolves to. */
  read: () => Promise<() => void>;
};

/** How long the list stays as it is after a pick, for the wallet's answer to come */
const PICK_WAITS = 250;

/**
 * The wallet keeps its payments apart from its mining rewards and is asked for the kinds shown, so a
 * payment is found however many blocks were mined since. The list on screen stays as it is until
 * the answer to a new pick is in, and then changes once. A wallet that reads the chain can take
 * seconds to answer: after a moment the rows of other kinds are taken off the list as it is, so
 * that a press on Sent never goes on showing what was mined, and `waiting` says more may come.
 */
function useHistory(): History {
  const [hidden, setHidden] = useState<readonly Kind[]>(keptHidden);
  const [list, setList] = useState<Transactions | null>(null);
  const [waiting, setWaiting] = useState(false);
  const want = useRef({ hidden, rows: ROWS });
  const turns = useRef({ asked: 0, shown: 0 });
  const picked = useRef(0);
  useEffect(() => () => clearTimeout(picked.current), []);

  const read = useCallback(async () => {
    const asked = want.current;
    const turn = (turns.current.asked += 1);
    // Every kind is asked for as "any", which also brings kinds a later version of the wallet knows
    const kinds = asked.hidden.length === 0 ? [] : KINDS.filter((kind) => !asked.hidden.includes(kind));
    const answer = await api.transactions(kinds, asked.rows).catch(() => null);
    return () => {
      // An answer to what is no longer asked, or an older one than what is shown, is dropped
      if (!answer || want.current !== asked || turn < turns.current.shown) return;
      turns.current.shown = turn;
      clearTimeout(picked.current);
      setWaiting(false);
      setList(answer);
    };
  }, []);

  const ask = (next: { hidden: readonly Kind[]; rows: number }) => {
    want.current = next;
    void read().then((put) => put());
  };
  return {
    list,
    hidden,
    waiting,
    read,
    show: (next) => {
      setHidden(next);
      try {
        localStorage.setItem(HIDDEN, JSON.stringify(next));
      } catch {
        // The pick then lasts until the wallet is closed
      }
      clearTimeout(picked.current);
      picked.current = window.setTimeout(() => {
        setWaiting(true);
        // What is on screen and is of a kind no longer shown goes now; the rest stays until the answer
        setList((now) => now && { rows: now.rows.filter((row) => next.length === 0 || (KINDS.includes(row.type as Kind) && !next.includes(row.type as Kind))), more: now.more });
      }, PICK_WAITS);
      ask({ hidden: next, rows: ROWS });
    },
    more: () => ask({ hidden: want.current.hidden, rows: Math.min(want.current.rows + ROWS, ROWS_AT_MOST) }),
  };
}

/** The finer pick: every kind with a tick box, in a small window under its button. A tick counts at once. */
function MoreKinds({ hidden, show }: { hidden: readonly Kind[]; show: (hidden: Kind[]) => void }) {
  const button = useRef<HTMLButtonElement>(null);
  const ticks = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [place, setPlace] = useState<CSSProperties>();
  // Lit when what is shown is none of the presses beside it
  const own = !showsAll(hidden) && !GROUPS.some(([, kinds]) => showsOnly(hidden, kinds));

  useLayoutEffect(() => {
    const at = button.current?.getBoundingClientRect();
    const size = ticks.current?.getBoundingClientRect();
    if (!open || !at || !size) return setPlace(undefined);
    const edge = 12;
    const left = Math.max(edge, Math.min(at.right - size.width, window.innerWidth - size.width - edge));
    const below = at.bottom + 6;
    const above = at.top - 6 - size.height;
    setPlace({ left, top: below + size.height > window.innerHeight - edge && above >= edge ? above : below });
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const close = () => setOpen(false);
    const press = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!button.current?.contains(target) && !ticks.current?.contains(target)) close();
    };
    const key = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    document.addEventListener("pointerdown", press, true);
    document.addEventListener("keydown", key);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("pointerdown", press, true);
      document.removeEventListener("keydown", key);
      window.removeEventListener("resize", close);
    };
  }, [open]);

  const tick = (kind: Kind) => {
    const next = KINDS.filter((each) => (each === kind ? !hidden.includes(each) : hidden.includes(each)));
    // With the last tick taken away there would be nothing to show: that is "All" again
    show(next.length === KINDS.length ? [...QUIET] : next);
  };

  return (
    <>
      <button ref={button} type="button" className={`more-kinds ${own ? "on" : ""}`} aria-haspopup="dialog" aria-expanded={open} aria-label="More kinds" onClick={() => setOpen(!open)}>
        <Icon name="filter" />
        <span>More</span>
      </button>
      {open &&
        createPortal(
          <div ref={ticks} role="dialog" aria-label="Kinds shown" className="ticks" style={place ?? { left: 0, top: 0, visibility: "hidden" }}>
            {KINDS.map((kind) => (
              <label key={kind}>
                <input type="checkbox" checked={!hidden.includes(kind)} onChange={() => tick(kind)} />
                {KIND_WORDS[kind]}
              </label>
            ))}
          </div>,
          document.body,
        )}
    </>
  );
}

/**
 * The frame's line on what the network is doing (`children`). Where the wallet can go to the other network the words
 * are a press: it shows one button over the page, "Switch to" and the other network's name. The
 * same switch is in Settings. The button goes at a press elsewhere and at Escape.
 */
function NetworkLine({ data, children }: { data: Overview; children: ReactNode }) {
  const line = useRef<HTMLButtonElement>(null);
  const pick = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [place, setPlace] = useState<CSSProperties>();
  const [switching, setSwitching] = useState(false);
  const [error, setError] = useState("");

  useLayoutEffect(() => {
    const at = line.current?.getBoundingClientRect();
    const size = pick.current?.getBoundingClientRect();
    if (!open || !at || !size) return setPlace(undefined);
    const edge = 12;
    const left = Math.max(edge, Math.min(at.left, window.innerWidth - size.width - edge));
    const below = at.bottom + 6;
    const above = at.top - 6 - size.height;
    setPlace({ left, top: below + size.height > window.innerHeight - edge && above >= edge ? above : below });
    // Its size changes when it has something to say
  }, [open, error]);

  useEffect(() => {
    if (!open) return;
    const close = () => setOpen(false);
    const press = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!line.current?.contains(target) && !pick.current?.contains(target)) close();
    };
    const key = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    document.addEventListener("pointerdown", press, true);
    document.addEventListener("keydown", key);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("pointerdown", press, true);
      document.removeEventListener("keydown", key);
      window.removeEventListener("resize", close);
    };
  }, [open]);

  // A wallet that runs one network only says it in plain words, with nothing to press
  if (data.test_network === undefined) return <div className="status">{children}</div>;

  const other = data.test_network ? "Mainnet" : "Testnet";
  // The desktop app is on the other network when this comes back; a wallet in a browser starts again there
  const go = () => {
    setSwitching(true);
    setError("");
    api.setTestNetwork(!data.test_network).then(
      () => {
        setSwitching(false);
        setOpen(false);
      },
      (err) => {
        setSwitching(false);
        setError(message(err));
      },
    );
  };

  return (
    <>
      <button
        ref={line}
        type="button"
        className="status"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => {
          setError("");
          setOpen(!open);
        }}
      >
        {children}
        <Icon name="down" />
      </button>
      {open &&
        createPortal(
          <div ref={pick} role="dialog" aria-label="Network" className="network-pick" style={place ?? { left: 0, top: 0, visibility: "hidden" }}>
            <button type="button" disabled={switching} onClick={go}>
              <Icon name="move" />
              Switch to {other}
            </button>
            <Bar active={switching} />
            {error && <div className="note error">{error}</div>}
          </div>,
          document.body,
        )}
    </>
  );
}

/** Which kinds the list shows: one press for the common ones, and the finer pick beside them */
function KindPicks({ hidden, show }: { hidden: readonly Kind[]; show: (hidden: Kind[]) => void }) {
  return (
    <div className="picks">
      <div className="segments compact" role="group" aria-label="Kinds shown">
        <button type="button" className={showsAll(hidden) ? "on" : ""} aria-pressed={showsAll(hidden)} onClick={() => show([...QUIET])}>
          All
        </button>
        {GROUPS.map(([name, kinds]) => {
          const on = showsOnly(hidden, kinds);
          return (
            <button type="button" key={name} className={on ? "on" : ""} aria-pressed={on} onClick={() => show(KINDS.filter((kind) => !kinds.includes(kind)))}>
              {name}
            </button>
          );
        })}
      </div>
      <MoreKinds hidden={hidden} show={show} />
    </div>
  );
}

/** The mark of a row: what it was where that has a mark of its own, and else the way the coins went */
function glyphOf(row: ActivityRow): string {
  if (row.type === "mined" || row.type === "combined") return row.type;
  if (row.direction === "swap") return "turn";
  return row.direction === "move" ? "move" : row.direction === "in" ? "receive" : "send";
}

function TransactionList({ history, landed, now, explore, reading }: { history: History; landed: ActivityRow[]; now: number; explore: boolean; reading: boolean }) {
  const [exact, toggle] = useExact();
  const { list, hidden } = history;
  // What was sent and is in no block yet comes first. It was sent, so it says so, and that it is on its way.
  const sentOnes = useOnWay(landed);
  // The ones the node let go, or that could not be made: they were not sent
  const lost = new Map(sentOnes.filter((sent) => sent.lost).map((sent) => [sent.id, sent.why ?? ""]));
  // The ones the wallet is still making: nothing was sent yet
  const making = new Set(sentOnes.filter((sent) => sent.making).map((sent) => sent.id));
  const coming = sentOnes
    .map((sent): ActivityRow => {
      const from = sent.from === "private";
      // A swap says what it pays. What came for it is the chain's to say, in the row that takes this one's place
      if (sent.swap) return { id: sent.id, kind: "Swap", type: "swapped", direction: "swap", amount: sent.amount, private: false, time: sent.time, ...(sent.asset ? { asset: sent.asset } : {}) };
      return {
        id: sent.id,
        // One that was not sent after all, or not yet, is named as what it was to be
        kind:
          sent.lost || sent.making
          ? sent.own
            ? from
              ? "Move to public"
              : "Move to private"
            : from
              ? "Private payment"
              : "Payment"
          : sent.own
            ? from
              ? "Moved to public"
              : "Moved to private"
            : from
              ? "Sent privately"
              : "Sent",
        type: sent.own ? (from ? "moved_to_public" : "moved_to_private") : from ? "sent_privately" : "sent",
        direction: sent.own ? "move" : "out",
        amount: sent.amount,
        private: sent.own || from,
        time: sent.time,
        ...(sent.asset ? { asset: sent.asset } : {}),
      };
    })
    .filter((row) => !hidden.includes(row.type as Kind));
  // Nothing is drawn before the wallet has answered once: an empty list would say there is nothing
  if (!list) return null;
  const rows = [...coming, ...list.rows.filter((row) => !coming.some((sent) => sent.id === row.id))];
  // An empty list says "none" only when that is known: not while the wallet still owes the answer
  // to a pick, and not while a restored wallet has yet to read the chain
  if (rows.length === 0 && (history.waiting || reading)) {
    return (
      <div className="empty">
        <Bar active />
      </div>
    );
  }
  if (rows.length === 0) return <div className="empty">{hidden.every((kind) => QUIET.includes(kind)) ? "No transactions yet" : "No transactions of this kind"}</div>;
  return (
    <>
      {rows.map((row, index) => {
        // An amount of a token is read as dollars are; one of coins in short, and whole at a press
        const amount = row.asset ? { shown: cents(row.amount), props: { "data-exact": row.amount } } : figure(row.amount, exact, toggle);
        // Where not every amount of the row is the coin's, each says what it is of, on a phone too
        const named = row.asset !== undefined || row.paid !== undefined;
        // A swap that no block has yet shows what it pays, as a payment does
        const swapping = index < coming.length && row.direction === "swap";
        const way = swapping ? "out" : row.direction;
        // It was not sent after all, and why: as the wallet said where it could not make it, and
        // else that no block took it
        const notMade = index < coming.length && lost.has(row.id);
        const why = lost.get(row.id) || `No block took it and nothing left your wallet. ${swapping ? "Swap" : "Send it"} again.`;
        return (
          <div className={index < coming.length ? "tr coming" : "tr"} key={row.id + row.kind}>
            <div className={`glyph ${row.direction}`}>
              <Icon name={glyphOf(row)} />
            </div>
            <div>
              <div className="what">
                {row.kind}
                {index < coming.length &&
                  (notMade ? (
                    <span className="pending failed" title={why}>
                      {swapping ? "Not swapped" : "Not sent"}
                    </span>
                  ) : (
                    <span className="pending">{making.has(row.id) ? (swapping ? "Swapping" : "Sending") : "On its way"}</span>
                  ))}
              </div>
              {/* Which one, and its page on the explorer once a block has it: the explorer knows the main network alone */}
              {!(notMade && isMadeUp(row.id)) && (
                <div className="ref">
                  {isMadeUp(row.id) ? (
                    // No transaction was made yet: the line keeps its room
                    <span className="muted mono">&nbsp;</span>
                  ) : (
                    <Copy text={row.id} className="muted mono">
                      {shorten(row.id, 10, 8)}
                    </Copy>
                  )}
                  {explore && index >= coming.length && <Explore id={row.id} />}
                </div>
              )}
              {/* Why it was not sent, on a line of its own, whole at a press: a phone has no pointer to hold over the word. One that could not be made has no transaction, and this stands where that would */}
              {notMade && (
                <div className="memo">
                  <MemoSaid memo={why} />
                </div>
              )}
              {row.memo && (
                <div className="memo">
                  <MemoSaid memo={row.memo} />
                </div>
              )}
            </div>
            {/* A phone draws a very long amount smaller, by the two lengths, so that it and the words beside it stay whole */}
            <div
              className={`amt figure ${way} ${named ? "named" : ""}`}
              style={{ "--kind": row.kind.length + (index < coming.length ? 11 : 0), "--chars": amount.shown.length + 1 + (named ? (row.asset ?? TICKER).length + 1 : 0) } as CSSProperties}
              {...amount.props}
            >
              {way === "in" || way === "swap" ? "+" : way === "out" ? "-" : ""}
              {amount.shown} <span className="unit">{row.asset ?? TICKER}</span>
              {/* A swap: what was paid for it, under what came */}
              {row.paid && (
                <span className="paid">
                  -{row.paid.asset ? cents(row.paid.amount) : brief(row.paid.amount)} <span className="unit">{row.paid.asset ?? TICKER}</span>
                </span>
              )}
            </div>
            <div className="age" title={new Date(row.time).toLocaleString()}>
              {age(row.time, now)}
            </div>
          </div>
        );
      })}
      {list.more && list.rows.length < ROWS_AT_MOST && (
        <button type="button" className="show-more" onClick={history.more}>
          Show more
        </button>
      )}
    </>
  );
}

/** How long the line for what can be spent stays after everything can be: longer than the ten seconds new rewards take */
const PART_STAYS = 20_000;
/** Said of what a wallet can send, where it holds less than it counts: in a browser, and in the app on a computer */
const COUNTED_ONLY =
  "__TAURI_INTERNALS__" in window
    ? "The app keeps your biggest mined coins ready to send and counts the rest."
    : "This browser counts most of your mined coins without holding them. To send those, use the Dahba app on a computer.";

/** What Home is drawn from before the wallet has said anything: no figure of it is shown */
const NOTHING_YET: Overview = {
  total: "0",
  public: "0",
  public_spendable: "0",
  private: "0",
  private_spendable: "0",
  private_pieces: 0,
  pieces_per_payment: 0,
  auto_combine: false,
  combining: false,
  public_address: "",
  private_address: "",
  activity: [],
  network: "",
  test: false,
  blocks: 0,
  peers: 0,
  up_to_date: false,
};

/** How long a payment's form has to stand unchanged before the payment is proven ahead of the press */
const PROVES_AHEAD_AFTER = 700;

/** In the place of a figure the wallet cannot tell yet: as tall as the figure, so nothing moves when it comes */
function Unread() {
  return <span className="unread" role="img" aria-label="Not read yet" />;
}

/** The coins Home lists where the wallet has dollars, by name, in the order of before anything was worth more */
const LISTED = ["dah", "dollar"] as const;
type Listed = (typeof LISTED)[number];
/** The order Home last listed them in: kept, so that a Home drawn before its figures are in is in that order */
const HOME_ORDER = "dahba.home.order";

/**
 * The coins in the order of what they are worth, the most first, to the cent. Two worth the same
 * cent stay in the order they were in, and so do all of them while the worth of one is not known
 * (its figures are still being read, or its market has no price): the list moves only when one
 * coin comes to be worth more than the one above it.
 */
function useOrder(worth: Record<Listed, number | null>): Listed[] {
  const [was, setWas] = useState<Listed[]>(() => {
    const last = kept<string[]>(HOME_ORDER);
    const known = Array.isArray(last) ? LISTED.filter((coin) => last.includes(coin)).sort((a, b) => last.indexOf(a) - last.indexOf(b)) : [];
    return [...known, ...LISTED.filter((coin) => !known.includes(coin))];
  });
  const cents = (coin: Listed) => Math.round((worth[coin] ?? 0) * 100);
  const now = LISTED.every((coin) => worth[coin] !== null) ? [...was].sort((a, b) => cents(b) - cents(a)) : was;
  const moved = now.join() !== was.join();
  useEffect(() => {
    if (!moved) return;
    setWas(now);
    keep(HOME_ORDER, now);
  });
  return now;
}

function Home({ data, act, reading, dollars }: { data: Overview; act: (action: Action) => void; reading: boolean; dollars: Dollars | null }) {
  const [exact, toggle] = useExact();
  // The figures of this screen go up while mining, so they keep their decimals and their width
  const total = figure(data.total, exact, toggle, true);
  const onWay = useOnWay(data.activity);
  const arriving = useArriving(dollars);
  // With a price, the wallet is a list of what it holds and the figure at the top is what all of
  // it is worth. The price is the market's, read off the chain.
  const price = dollars?.price ?? null;
  const held = dollars ? Number(dollars.token.held) : 0;
  // The wallet has yet to say what it holds of the dollar token: a bar stands where that comes
  const pending = dollars !== null && !dollars.settled;
  // In the list of coins Dahba is one line with one balance. Its two balances show under it at a
  // press on the line, and stay as they were left in this browser.
  const [parts, setParts] = useState(() => kept<boolean>(HOME_PARTS) === true);
  const showParts = () => {
    setParts(!parts);
    keep(HOME_PARTS, !parts);
  };
  const coming = arriving.reduce((total, deposit) => total + lands(deposit), 0n);
  // The dollar is one line with one balance as well, and opens on its two parts the same way.
  // An engine that names no parts holds all of it in public: its line does not open.
  const dollarParts = dollars?.settled && dollars.token.public !== undefined && dollars.token.private !== undefined ? { public: dollars.token.public, private: dollars.token.private } : null;
  const dollarKey = dollars ? partsKey(dollars.token.ticker) : "";
  const [dollarOpen, setDollarOpen] = useState(() => dollarKey !== "" && kept<boolean>(dollarKey) === true);
  const showDollarParts = () => {
    setDollarOpen(!dollarOpen);
    keep(dollarKey, !dollarOpen);
  };
  const dollarPart = (kind: Balance, amount: string) => (
    <div className="balance" data-part={`dollar-${kind}`}>
      <Kind kind={kind} />
      <div className="right">
        <div className="amount">{usd(Number(amount))}</div>
        <div className="muted">
          {cents(amount)} {dollars?.token.ticker}
        </div>
      </div>
    </div>
  );
  const dollarLine = dollars && (
    <>
      <DollarMark />
      <div className="coin-name">
        {dollarParts ? (
          <span className="coin-title">
            USD Coin
            <Icon name="down" />
          </span>
        ) : (
          "USD Coin"
        )}
        <span className="muted">$1.00</span>
      </div>
      <div className="right">
        {reading || pending ? (
          <div className="amount">
            <Unread />
          </div>
        ) : (
          <>
            <div className="amount">{usd(held)}</div>
            {coming > 0n ? (
              <div className="muted coming">+{units(String(coming), dollars.token.decimals)} on its way</div>
            ) : (
              <div className="muted">
                {cents(dollars.token.held)} {dollars.token.ticker}
              </div>
            )}
          </>
        )}
      </div>
    </>
  );
  // While mining, the newest rewards cannot be spent for some seconds, and then they can: the
  // line that says what can be spent would go and come back each time, so it stays a while
  const parted = { public: useLingering(data.public !== data.public_spendable, PART_STAYS), private: useLingering(data.private !== data.private_spendable, PART_STAYS) };
  // A wallet that mined a great deal counts most of those coins without holding them:
  // what it can send is less than what it has for good, so the line stays
  const countedOnly = (kind: Balance) => kind === "private" && (data.counted_only ?? 0) > 0;
  const balance = (kind: Balance, all: string, spendable: string) => {
    const [whole, free] = [figure(all, exact, toggle, true), figure(spendable, exact, toggle, true)];
    // What was moved here from the other balance and is in no block yet
    const moved = onWay.filter((sent) => sent.own && !sent.lost && !sent.making && !sent.asset && sent.from !== kind).map((sent) => sent.amount);
    const coming = figure(sum(moved), exact, toggle, true);
    return (
      <div className="balance">
        <Kind kind={kind} />
        <div className="right">
          {reading ? (
            <div className="amount">
              <Unread />
            </div>
          ) : dollars && price !== null ? (
            <>
              <div className="amount">{usd(Number(all) * price)}</div>
              <div className="muted figure" {...whole.props}>
                {whole.shown} {TICKER}
              </div>
            </>
          ) : (
            <div className="amount figure" {...whole.props}>
              {whole.shown} <span className="unit">{TICKER}</span>
            </div>
          )}
          {reading ? null : moved.length > 0 ? (
            <div className="muted coming figure" {...coming.props}>
              +{coming.shown} on its way
            </div>
          ) : (
            // Said only where it reads as another figure than the balance: twice the same says nothing
            (parted[kind] || countedOnly(kind)) &&
            free.shown !== whole.shown && (
              <div className="muted figure" {...free.props} {...(countedOnly(kind) ? { title: COUNTED_ONLY } : {})}>
                {free.shown} available
              </div>
            )
          )}
        </div>
      </div>
    );
  };
  // With dollars, each coin is a line with its worth, and the one worth the most comes first
  const order = useOrder({ dah: reading || price === null ? null : Number(data.total) * price, dollar: !dollars || reading || pending ? null : held });
  const coins: Record<Listed, ReactNode> = {
    dah: (
      <>
        <button type="button" className={parts ? "coin press open" : "coin press"} onClick={showParts} aria-expanded={parts} title={parts ? undefined : "Public and private"}>
          <img className="coin-logo" src={logo} alt="" />
          <div className="coin-name">
            <span className="coin-title">
              Dahba
              <Icon name="down" />
            </span>
            <span className="muted">{price !== null && usd(price)}</span>
          </div>
          <div className="right">
            {reading ? (
              <div className="amount">
                <Unread />
              </div>
            ) : (
              <>
                <div className="amount">{price !== null ? usd(Number(data.total) * price) : `${total.shown} ${TICKER}`}</div>
                {price !== null && (
                  <div className="muted" data-exact={data.total}>
                    {total.shown} {TICKER}
                  </div>
                )}
              </>
            )}
          </div>
        </button>
        {parts && balance("public", data.public, data.public_spendable)}
        {parts && balance("private", data.private, data.private_spendable)}
      </>
    ),
    dollar: (
      <>
        {dollarParts ? (
          <button type="button" className={dollarOpen ? "coin press open" : "coin press"} onClick={showDollarParts} aria-expanded={dollarOpen} title={dollarOpen ? undefined : "Public and private"} data-coin="dollar">
            {dollarLine}
          </button>
        ) : (
          <div className="coin" data-coin="dollar">
            {dollarLine}
          </div>
        )}
        {dollarParts && dollarOpen && dollarPart("public", dollarParts.public)}
        {dollarParts && dollarOpen && dollarPart("private", dollarParts.private)}
      </>
    ),
  };
  return (
    <div className="page">
      <div>
        <h2>{price !== null ? "Total value" : "Total balance"}</h2>
        {/*
          A phone sizes the whole amount so that it stays on one line. It goes by the length of the whole
          coins and counts all eight decimals, so the size holds while the decimals come and go.
        */}
        {reading ? (
          <div className="total">
            <Unread />
            {price === null && <small>{TICKER}</small>}
          </div>
        ) : price !== null ? (
          <div className="total" data-usd style={{ "--chars": usd(Number(data.total) * price + held).length + 2 } as CSSProperties}>
            {usd(Number(data.total) * price + held)}
          </div>
        ) : (
          <div className="total figure" style={{ "--chars": exact ? pretty(data.total).split(".")[0].length + 9 : total.shown.length } as CSSProperties} {...total.props}>
            {total.shown}
            <small>{TICKER}</small>
          </div>
        )}
      </div>
      <div className={dollars ? "actions four" : "actions"}>
        <button className="btn primary" onClick={() => act("send")}>
          <Icon name="send" />
          Send
        </button>
        <button className="btn" onClick={() => act("receive")}>
          <Icon name="receive" />
          Receive
        </button>
        {dollars && (
          <button className="btn" onClick={() => act("swap")}>
            <Icon name="turn" />
            Swap
          </button>
        )}
        <button className="btn" onClick={() => act("move")}>
          <Icon name="move" />
          Move
        </button>
      </div>

      <div className={dollars ? "card balances coins" : "card balances"}>
        {dollars ? (
          order.map((coin) => <Fragment key={coin}>{coins[coin]}</Fragment>)
        ) : (
          <>
            {balance("public", data.public, data.public_spendable)}
            {balance("private", data.private, data.private_spendable)}
          </>
        )}
      </div>
    </div>
  );
}

/**
 * The window that pays: to an address (Send), or with `own` from one of the wallet's balances to the
 * other (Move). It prices itself as it is filled in, and its one button sends.
 */
/** How many decimals a coin has */
const COIN_DECIMALS = 8;

/** Whether a text is a private address of Dahba, to which a payment can carry a note */
function isPrivateAddress(text: string): boolean {
  return /^dahba[a-z]*1z[0-9a-z]+$/.test(text.trim());
}

/** As much of a note as the wallet takes, in bytes of UTF-8, cut between two letters */
function fitMemo(text: string): string {
  const encoder = new TextEncoder();
  if (encoder.encode(text).length <= MEMO_BYTES) return text;
  let fitted = "";
  for (const sign of text) {
    if (encoder.encode(fitted + sign).length > MEMO_BYTES) break;
    fitted += sign;
  }
  return fitted;
}

/**
 * A note for the two sides of a private payment. Most payments have none, so it stands as a quiet
 * "+ Add note" until that is pressed, and goes back to it when it is left empty. Whether it is open
 * is the form's (`usePaymentMemo`). The window takes the room of the box at that press, and nothing
 * moves as the note is typed or when the payment goes out: the window's end does not show the
 * note, which is on the payment's line in Transactions.
 */
function MemoField({ value, onChange, open, onOpen, disabled }: { value: string; onChange: (value: string) => void; open: boolean; onOpen: (open: boolean) => void; disabled: boolean }) {
  const box = useRef<HTMLInputElement>(null);
  // Opened by a press, for words to be typed in it
  const pressed = useRef(false);
  useEffect(() => {
    if (open && pressed.current) box.current?.focus();
    pressed.current = false;
  }, [open]);
  if (!open)
    return (
      <button
        type="button"
        className="add-memo"
        onClick={() => {
          pressed.current = true;
          onOpen(true);
        }}
        disabled={disabled}
      >
        + Add note
      </button>
    );
  return (
    <input
      ref={box}
      className="memo-input"
      placeholder="Note"
      aria-label="Note"
      dir="auto"
      value={value}
      onChange={(event) => onChange(fitMemo(event.target.value))}
      onBlur={() => {
        if (value.trim() !== "") return;
        onChange("");
        onOpen(false);
      }}
      autoComplete="off"
      disabled={disabled}
    />
  );
}

/**
 * The note of a payment in a form: shown where the payment `takes` one (an address that is private),
 * and one typed for an address that is not stays in view, for the wallet to say why it cannot go:
 * it is never left out. `open`: its box is there, from the press of "+ Add note" until it is left
 * empty. `goes`: it has words, and goes with the payment.
 */
function usePaymentMemo(takes: boolean, shownAtAll: boolean) {
  const [memo, setMemo] = useState("");
  const [opened, setOpened] = useState(false);
  const shown = shownAtAll && (takes || memo !== "");
  // Gone with the address it was for: "+ Add note" again for the next one
  useEffect(() => {
    if (!shown) setOpened(false);
  }, [shown]);
  return { memo, setMemo, shown, open: shown && (opened || memo !== ""), setOpen: setOpened, goes: shown && memo.trim() !== "" };
}

/**
 * A note sent with a payment, on the payment's line in Transactions: the words as they were typed,
 * which nothing makes a link. A long one is cut at the line's end, and a press shows it whole, on a
 * phone too.
 */
function MemoSaid({ memo }: { memo: string }) {
  const [whole, setWhole] = useState(false);
  const toggle = () => setWhole((was) => !was);
  return (
    <span
      className={whole ? "memo-said whole" : "memo-said"}
      dir="auto"
      title={whole ? undefined : memo}
      role="button"
      tabIndex={0}
      // Words marked with the mouse, to be copied, leave it as it was
      onClick={() => {
        if (getSelection()?.toString()) return;
        toggle();
      }}
      onKeyDown={(event) => {
        if (event.key !== "Enter" && event.key !== " ") return;
        event.preventDefault();
        toggle();
      }}
    >
      {memo}
    </span>
  );
}

/**
 * `sizer`: the form alone, for another window to be as tall as this one (see `Stack`). `beside`: the
 * form of the window's other coin, for this one to be as tall as it.
 */
/**
 * The box an address is typed or pasted into. On a phone's or a tablet's browser it has the camera
 * at its end (`SCANS`): a press on it is `onScan`, and the form puts `Scan` over itself.
 */
function AddressInput({ value, onChange, placeholder, missing, missed, disabled, onScan }: { value: string; onChange: (value: string) => void; placeholder: string; missing: boolean; missed: number; disabled: boolean; onScan: () => void }) {
  return (
    <div className={SCANS ? "address-input scans" : "address-input"}>
      <input
        className={`mono ${missedClass(missing, missed)}`}
        placeholder={placeholder}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        spellCheck={false}
        autoCapitalize="off"
        autoCorrect="off"
        disabled={disabled}
        data-first
      />
      {SCANS && (
        <button type="button" className="scan" onClick={onScan} disabled={disabled} aria-label="Scan a QR code">
          <Icon name="scan" />
        </button>
      )}
    </div>
  );
}

/** Whether Send pays privately, kept for the next time it opens: one pick for every coin */
const SEND_PRIVATE = "dahba.send.private";

/** The side a payment starts on: private, unless that was switched off the last time */
function sendStartsOn(): Balance {
  try {
    return localStorage.getItem(SEND_PRIVATE) === "off" ? "public" : "private";
  } catch {
    return "private";
  }
}

function keepSendPrivate(on: boolean) {
  try {
    localStorage.setItem(SEND_PRIVATE, on ? "on" : "off");
  } catch {
    // A browser that keeps nothing starts on private the next time
  }
}

function Pay({ data, own, coins, worth, sizer = false, beside, onClose }: { data: Overview; own: boolean; coins?: ReactNode; worth: number | null; sizer?: boolean; beside?: ReactNode; onClose: () => void }) {
  const spendable = (kind: Balance) => (kind === "public" ? data.public_spendable : data.private_spendable);
  // A move starts on the balance that has something in it. A payment is private unless that was
  // switched off the last time: it comes out of both balances as one, so either way can pay it.
  const [from, setFrom] = useState<Balance>(() => {
    if (own) return Number(spendable("public")) > 0 || !(Number(spendable("private")) > 0) ? "public" : "private";
    return sendStartsOn();
  });
  // What a payment can come out of: both balances as one (what the side it leaves from lacks, the
  // other sends over first). A move is out of the balance it names.
  const payable = own ? spendable(from) : fromUnits((toUnits(data.public_spendable, COIN_DECIMALS) ?? 0n) + (toUnits(data.private_spendable, COIN_DECIMALS) ?? 0n), COIN_DECIMALS);
  // The key private payments are proven with is built while the form is filled in, where it is
  // not built yet: the first private payment then does not wait for it
  useEffect(() => {
    if (!sizer) void api.warmUp().catch(() => undefined);
  }, []);
  const [to, setTo] = useState("");
  // The camera is over the form, looking for the QR code of an address
  const [scanning, setScanning] = useState(false);
  const [amount, setAmount] = useState("");
  // A note for whoever is paid, where the address is a private one
  const note = usePaymentMemo(isPrivateAddress(to), !own && takesMemos());
  const { memo, setMemo } = note;
  const memoGoes = note.goes;
  // The last price stays on screen while the next one is worked out, so the figures never blink.
  // `quoted` is the payment it was worked out for: only a price for what is on screen now is sent.
  const [quote, setQuote] = useState<Quote | null>(null);
  const [quoted, setQuoted] = useState("");
  const [error, setError] = useState("");
  const [stage, setStage] = useState<"edit" | "sending" | "sent">("edit");
  // How many times the button was pressed with a field still empty
  const [missed, setMissed] = useState(0);
  // How many of a payment's transactions have gone out, for one sent as several
  const [sentCount, setSentCount] = useState(0);
  useEffect(() => {
    const stop = listen<{ done: number; total: number }>("send-progress", (event) => setSentCount(event.payload.done));
    return () => void stop.then((off) => off());
  }, []);
  const [sentId, setSentId] = useState("");
  // What the payment that went out cost, as it was priced at the press
  const [paid, setPaid] = useState<Quote | null>(null);
  // The form's height, kept for what replaces it, so that the window does not change size
  const form = useRef<HTMLFormElement>(null);
  const [formHeight, setFormHeight] = useState(0);

  const payment: Payment = { from, amount, ...(own ? {} : { to: to.trim() }), ...(memoGoes ? { memo } : {}) };
  const noAmount = !(Number(amount) > 0);
  const noAddress = !own && to.trim() === "";
  const complete = !noAmount && !noAddress;
  const key = JSON.stringify(payment);
  // The whole balance was taken at a press on it: what of it can be sent goes in its place
  const [all, setAll] = useState(false);
  // That amount, once it was worked out: the most the other way of sending carries is another
  const [fitted, setFitted] = useState("");
  const takeAll = () => {
    setAmount(payable);
    setAll(true);
  };
  const setPrivate = (on: boolean) => {
    setFrom(on ? "private" : "public");
    keepSendPrivate(on);
    if (all || (fitted !== "" && amount === fitted)) takeAll();
  };
  /**
   * The most of the balance this payment can send: the fee comes out of the same balance, and it
   * is the wallet that knows it. Asked what a little less than everything costs, a little more
   * each time, until it fits; with the fee known, everything but the fee.
   */
  const most = async (): Promise<string | null> => {
    const whole = toUnits(payable, COIN_DECIMALS);
    if (whole === null) return null;
    for (const under of ["0.02", "0.1", "0.5", "2", "10"]) {
      const less = whole - (toUnits(under, COIN_DECIMALS) ?? 0n);
      if (less <= 0n) return null;
      const priced = await api.quote({ ...payment, amount: fromUnits(less, COIN_DECIMALS) }).catch(() => null);
      if (!priced) continue;
      const rest = whole - (toUnits(priced.fee, COIN_DECIMALS) ?? 0n);
      if (rest <= less) return fromUnits(less, COIN_DECIMALS);
      return api.quote({ ...payment, amount: fromUnits(rest, COIN_DECIMALS) }).then(
        () => fromUnits(rest, COIN_DECIMALS),
        () => fromUnits(less, COIN_DECIMALS),
      );
    }
    return null;
  };

  const price = (result: Quote) => {
    setQuote(result);
    setQuoted(key);
  };

  // What the form was when its payment was turned down. The reason stays under it until the form
  // is changed or sent again: pricing it anew, which goes well, once took the reason away a
  // quarter of a second after it was shown.
  const refusedAs = useRef<string | null>(null);
  // Price the payment a moment after the typing stops
  useEffect(() => {
    if (refusedAs.current !== key) refusedAs.current = null;
    if (!complete) {
      setQuote(null);
      setError("");
      return;
    }
    let stale = false;
    const timer = setTimeout(async () => {
      if (all && amount === payable) {
        const fits = await most();
        if (stale) return;
        setAll(false);
        setFitted(fits ?? "");
        // The amount changes, and is priced as any that was typed
        if (fits) return setAmount(fits);
      }
      api
        .quote(payment)
        .then((result) => {
          if (stale) return;
          price(result);
          if (refusedAs.current === null) setError("");
        })
        .catch((err) => {
          if (stale) return;
          setQuote(null);
          setError(message(err));
        });
    }, 250);
    // Once the form has stood as it is for a moment, the payment is proven while it is read: the
    // proof is most of the wait of a private payment, and the press then only has to send it.
    // What cannot be paid is not proven, and an app from before this has no such call.
    const ahead = setTimeout(() => void api.proveAhead(payment).catch(() => undefined), PROVES_AHEAD_AFTER);
    return () => {
      stale = true;
      clearTimeout(timer);
      clearTimeout(ahead);
    };
    // `key` stands for every field of the payment. A payment that could not be priced is priced
    // again when the balance it is paid from changes: right after a payment the coins are on their
    // way back as change, and "not enough funds" stops being so a moment later.
  }, [key, complete, error ? payable : ""]);

  const open = useOpen();
  const pressed = useRef(false);
  const send = async () => {
    if (!complete) return setMissed((count) => count + 1);
    if (pressed.current) return;
    pressed.current = true;
    setStage("sending");
    setSentCount(0);
    // Back to the form, which says why. The fee may be what changed, so the current one is shown
    const refused = (err: unknown) => {
      refusedAs.current = key;
      setError(message(err));
      setStage("edit");
      api
        .quote(payment)
        .then(price)
        .catch(() => undefined);
    };
    let making = "";
    try {
      // Pressed before the price for the last keystroke came in: ask for it now
      let current = quote;
      if (!current || quoted !== key) {
        current = await api.quote(payment);
        price(current);
      }
      refusedAs.current = null;
      setError("");
      // The window says at the press what is being done, and can be closed: the payment is made
      // behind it. Making a private one is seconds of proving in a browser, and nobody has to
      // watch a button for them. The list of transactions carries it meanwhile (`makingNow`).
      making = makingNow({ amount, from, own, time: Date.now() });
      setPaid(current);
      setSentId("");
      setFormHeight(form.current?.getBoundingClientRect().height ?? 0);
      setStage("sent");
      const id = await api.send(payment, current.fee);
      madeNow(making, { id, amount, from, own, time: Date.now() });
      setSentId(id);
    } catch (err) {
      if (making && err instanceof SentInPart) {
        // A payment in several transactions stopped part of the way. What went is on its way as
        // any payment, and the form is back with the rest as its amount: sent again as it stands,
        // it pays what is still owed and nothing twice. With the window closed the list has both.
        const left = fromUnits((toUnits(amount, COIN_DECIMALS) ?? 0n) - (toUnits(err.paid, COIN_DECIMALS) ?? 0n), COIN_DECIMALS);
        const went = { id: err.id, amount: err.paid, from, own, time: Date.now() };
        if (open.current) {
          madeNow(making, went);
          refusedAs.current = JSON.stringify({ ...payment, amount: left });
          setAll(false);
          setAmount(left);
          setError(err.why);
          setStage("edit");
        } else partlyMadeNow(making, went, left, err.why);
        return;
      }
      // Whoever is still at the window is told there, on the form as it was filled in. With the
      // window closed the list says "Not sent", and why.
      if (!making || open.current) {
        if (making) madeNow(making);
        refused(err);
      } else notMadeNow(making, message(err));
    } finally {
      pressed.current = false;
    }
  };

  const other = (kind: Balance): Balance => (kind === "public" ? "private" : "public");
  const sending = stage === "sending";
  const several = quote !== null && quote.transactions > 1;
  // Under the form, where the payment is more than one transaction: that the other balance sends
  // coins over first, and how much. It is what the payment waits for, so it is what is said.
  // What the other balance brings over first goes by itself, unsaid
  const steps = !several || quote.brings ? "" : `${sending ? `${sentCount} of ` : ""}${quote.transactions} transactions`;
  const title = own ? "Move" : "Send";
  // What the typed amount is worth, beside it in its box
  const typedWorth = worthOf(amount, worth);

  // What the window turns into at the press. `unseen`: under the form, where it only gives the
  // window its height (see `Stack`): the end has more lines than a short form, and a window that
  // opened as tall as its form grew by them under the hand when the payment went out.
  const end = (unseen = false) => {
    // The node has it; it is done when the chain has taken it in. The node says so within a second
    // (`landed`), and the activity shows it once the wallet has read that far, some seconds later.
    // Before that the wallet is still making it (`sentId` is empty): nothing was sent yet, and it says so
    const made = sentId !== "";
    const landed = made && ((data.landed ?? []).includes(sentId) || data.activity.some((row) => row.id === sentId));
    return (
      <>
        <div className="form" style={unseen ? undefined : { minHeight: formHeight }}>
          <Outcome title={landed ? (own ? "Moved" : "Sent") : made ? "On its way" : own ? "Moving" : "Sending"} state={landed ? "done" : "coming"} icon={own ? "move" : "send"}>
            <Sum>
              <Amount value={unseen ? amount || "0" : amount} price={worth} />
            </Sum>
            {own && (
              <div className="muted">
                <Kind kind={other(from)} />
              </div>
            )}
          </Outcome>
          <div className="lines">
            {!own && (
              <>
                <div className="row">
                  <span className="muted">Private</span>
                  <span>{from === "private" ? "On" : "Off"}</span>
                </div>
                <div className="row">
                  <span className="muted">To</span>
                  <Copy text={to.trim()} className="mono">
                    {shorten(to.trim(), 10, 8)}
                  </Copy>
                </div>
              </>
            )}
            <div className="row">
              <span className="muted">Network fee</span>
              <span>{paid && <Amount value={paid.fee} price={worth} />}</span>
            </div>
            <div className="row">
              <span className="muted">Total</span>
              <span>{paid && <Amount value={paid.total} price={worth} />}</span>
            </div>
            <div className="row">
              <span className="muted">Transaction</span>
              <div className={landed ? "ref" : "ref early"}>
                {made ? (
                  <Copy text={sentId} className="mono">
                    {shorten(sentId, 6, 6)}
                  </Copy>
                ) : (
                  <span className="mono">&nbsp;</span>
                )}
                {onExplorer(data) && <Explore id={sentId} />}
              </div>
            </div>
          </div>
          <div className="foot">
            <button className="btn primary wide big" onClick={onClose}>
              Done
            </button>
          </div>
        </div>
      </>
    );
  };
  if (stage === "sent") return <Dialog onClose={onClose}>{end()}</Dialog>;

  const body = (
    <form
      ref={form}
      className={scanning ? "form scanning" : "form"}
      onSubmit={(event) => {
        event.preventDefault();
        void send();
      }}
    >
      {coins}
      {own ? (
        <div className="segments">
          {BALANCES.map((kind) => (
            <button type="button" key={kind} className={from === kind ? "on" : ""} onClick={() => setFrom(kind)} disabled={sending}>
              <span className="route">
                <Kind kind={kind} />
                <Icon name="arrow" />
                <Kind kind={other(kind)} />
              </span>
              <small>
                <Amount value={spendable(kind)} />
              </small>
            </button>
          ))}
        </div>
      ) : (
        // Whether it is paid privately, where a payment of dollars has its network. One switch:
        // the wallet's two balances pay as one.
        <PrivateLine className="privacy" on={from === "private"} onChange={setPrivate} about={PRIVATE_SEND} disabled={sending} />
      )}
      {!own && (
        <label className="field">
          <span className="row between">
            To
            {quote?.to_private && <Kind kind="private" />}
          </span>
          <AddressInput value={to} onChange={setTo} placeholder="Address" missing={noAddress} missed={missed} disabled={sending} onScan={() => setScanning(true)} />
        </label>
      )}
      <label className="field">
        {own ? (
          "Amount"
        ) : (
          <span className="row between">
            Amount
            <button type="button" className="link small" onClick={takeAll} disabled={sending}>
              <Amount value={payable} />
            </button>
          </span>
        )}
        <div className="amount-input">
          <input
            className={missedClass(noAmount, missed)}
            inputMode="decimal"
            placeholder="0"
            value={amount}
            onChange={(event) => setAmount(cleanAmount(event.target.value))}
            disabled={sending}
            data-first={own ? true : undefined}
            style={typedWorth ? { paddingRight: 62 + typedWorth.length * 8 } : undefined}
          />
          <span>
            {typedWorth && <small className="worth">{typedWorth} </small>}
            {TICKER}
          </span>
        </div>
      </label>
      {note.shown && <MemoField value={memo} onChange={setMemo} open={note.open} onOpen={note.setOpen} disabled={sending} />}
      <div className="lines">
        <div className="row">
          <span className="muted">Network fee</span>
          <span>{quote && <Amount value={quote.fee} price={worth} />}</span>
        </div>
        <div className="row">
          <span className="muted">Total</span>
          <span>{quote && <Amount value={quote.total} price={worth} />}</span>
        </div>
      </div>
      <div className="foot">
        <p className={`note ${error ? "error" : ""}`}>{error || steps}</p>
        <Button busy={sending}>{title}</Button>
      </div>
      {scanning && (
        <Scan
          onRead={(address) => {
            setTo(address);
            setScanning(false);
          }}
          onClose={() => setScanning(false)}
        />
      )}
    </form>
  );
  // (as a sizer: the form and its end, for the window of the other coin to be as tall as both)
  if (sizer)
    return (
      <Stack unseen end={end(true)}>
        {body}
      </Stack>
    );
  return (
    <Dialog title={title} busy={sending} onClose={onClose}>
      <Stack beside={beside} end={end(true)}>
        {body}
      </Stack>
    </Dialog>
  );
}

/** Whether the Receive window showed the private address last, kept for the next time it opens, whichever coin */
const RECEIVE_KIND = "dahba.receive";

function receivedPrivately(): boolean {
  try {
    return localStorage.getItem(RECEIVE_KIND) === "private";
  } catch {
    return false;
  }
}

function keepReceivedPrivately(on: boolean) {
  try {
    localStorage.setItem(RECEIVE_KIND, on ? "private" : "public");
  } catch {
    // The pick then lasts for this opening only
  }
}

/**
 * The window of the wallet's address for coins. One address at a time: the public one, or at the
 * Private switch the private one, as for dollars on Dahba. `coins`: the pick of the coin, where
 * the wallet has dollars too; the window then keeps the room of their pick of networks around the
 * code, so that it is one size whichever coin is picked.
 */
function Receive({ data, coins, onClose }: { data: Overview; coins?: ReactNode; onClose: () => void }) {
  const [privately, setPrivately] = useState(receivedPrivately);
  const [error, setError] = useState("");
  const [making, setMaking] = useState(false);
  const value = privately ? data.private_address : data.public_address;

  const pick = (next: boolean) => {
    setPrivately(next);
    setError("");
    keepReceivedPrivately(next);
  };
  const fresh = () => {
    setError("");
    setMaking(true);
    (privately ? api.newPrivateAddress() : api.newPublicAddress()).catch((err) => setError(message(err))).finally(() => setMaking(false));
  };

  return (
    <Dialog title="Receive" onClose={onClose}>
      {coins}
      <div className="qr-room">
        {coins && (
          <div className="room" aria-hidden inert>
            <NetworkPick chains={["dahba"]} chain="dahba" pick={() => {}} />
            <div className="qr">
              <span style={{ width: 156, height: 156, display: "block" }} />
            </div>
          </div>
        )}
        <div className="qr">
          <QRCodeSVG value={value} size={156} level="M" />
        </div>
      </div>
      <AddressLine value={value} />
      <div className="under-address">
        <PrivateLine on={privately} onChange={pick} about={PRIVATE_RECEIVE} />
        <NewAddress busy={making} onPress={fresh} />
      </div>
      <div className="foot">
        <p className="note error">{error}</p>
        {/* The room of the bar a payment of dollars in has, so that the window is one size whichever coin is picked */}
        {coins && <Steps of={DEPOSIT_STEPS.length} at={null} />}
      </div>
    </Dialog>
  );
}

/* ---------- dollars ---------- */

/** What the wallet knows of dollars on its network. A network without them has none of this. */
type Dollars = {
  /** The desk of the network */
  at: string;
  info: Info;
  /** The token that stands for a dollar, as the wallet reads it off the chain, with what the wallet holds */
  token: TokenRow;
  /** Dollars for one coin, from the market on the chain; null while the market has no price */
  price: number | null;
  /** The address the wallet's dollars are paid to: its first, the same in every app of the same phrase */
  address: string;
  /**
   * False for what this app showed last, standing in until the wallet has said what it holds: the
   * screen is drawn as it will be, with bars where its figures come. It holds nothing and has no address.
   */
  settled: boolean;
};

/** The network and the token this app showed dollars for last, kept for the next opening */
const DESK_SHOWN = "dahba.desk.shown";

/** What the desk last said of itself, kept so that the next opening does not wait for it */
const DESK_INFO = "dahba.desk";
/** Set once the wallet has asked where to pay dollars in: from then on it listens for them */
const DESK_ASKED = "dahba.desk.asked";
/** A desk that did not answer, or did not name its token, is asked again after this long, in milliseconds */
const DESK_ASKED_AGAIN_AFTER = 10_000;

function kept<T>(key: string): T | null {
  try {
    return JSON.parse(localStorage.getItem(key) ?? "null") as T | null;
  } catch {
    return null;
  }
}

function keep(key: string, value: unknown) {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // It is then known until the wallet is closed
  }
}

const keptInfo = (at: string) => {
  const was = kept<{ at: string; info: Info }>(DESK_INFO);
  return was?.at === at ? was.info : null;
};

/**
 * The dollars of the wallet's network. The token, its price and what the wallet holds are read off
 * the chain by the wallet itself: `tokens`, read together with its balances whenever the wallet says
 * something changed. The desk is asked once which token it is.
 */
function useDollars(network: string | undefined, upToDate: boolean, tokens: Tokens | null): Dollars | null {
  // Before the wallet has said which network it is on, the one this app showed dollars for last
  const [shown] = useState(() => kept<{ network: string; token: TokenRow }>(DESK_SHOWN));
  const at = network ? deskOf(network) : shown ? deskOf(shown.network) : null;
  const [info, setInfo] = useState<Info | null>(() => (at ? keptInfo(at) : null));
  useEffect(() => {
    if (!at) return setInfo(null);
    let alive = true;
    let again: ReturnType<typeof setTimeout> | undefined;
    setInfo(keptInfo(at));
    // A desk that cannot be reached, or that does not name its token (it has just started), is
    // asked again. Its answer without a token does not take the place of one that named it: Home
    // would go back to the two balances of before, for as long as the app stays open.
    const ask = () =>
      desk
        .info(at)
        .then((told) => {
          if (!alive) return;
          if (told.token) {
            setInfo(told);
            keep(DESK_INFO, { at, info: told });
          } else {
            setInfo((was) => (was?.token ? was : told));
            again = setTimeout(ask, DESK_ASKED_AGAIN_AFTER);
          }
        })
        .catch(() => {
          if (alive) again = setTimeout(ask, DESK_ASKED_AGAIN_AFTER);
        });
    ask();
    return () => {
      alive = false;
      clearTimeout(again);
    };
  }, [at]);
  const token = info?.token && tokens?.on ? tokens.tokens.find((row) => row.id === info.token) : undefined;
  const [id, ticker, decimals, tokenPrice] = [token?.id, token?.ticker, token?.decimals, token?.price];
  useEffect(() => {
    if (network && token) keep(DESK_SHOWN, { network, token: { ...token, held: "0" } });
    // Kept anew when what the screen is drawn from changes, not with every balance
  }, [network, id, ticker, decimals, tokenPrice]);
  if (!at || !info) return null;
  if (token && tokens) return { at, info, token, price: token.price > 0 ? 1 / token.price : null, address: tokens.first_address, settled: true };
  // A wallet that has read the chain and shows no tokens has none to show (it began late on a node
  // that dropped the first blocks): it is the wallet of before dollars
  if (tokens && upToDate) return null;
  // The wallet cannot say yet what it holds: it has not answered, or it is still reading the chain,
  // which can take minutes. The desk says which token the dollar is and what a coin costs, so Home
  // is drawn as it will be, with a bar where the dollars come: it does not go back to the two
  // balances of before every time the wallet reads.
  const last = shown && (network === undefined || network === shown.network) && shown.token.id === info.token ? shown.token : null;
  if (!last && info.token && info.ticker && info.decimals !== null && typeof info.price === "number" && info.price > 0) {
    const standIn: TokenRow = { id: info.token, name: info.ticker, ticker: info.ticker, decimals: info.decimals, price: 1 / info.price, coins: "0", in_market: "0", held: "0" };
    return { at, info, token: standIn, price: info.price, address: "", settled: false };
  }
  if (last) {
    return { at, info, token: last, price: last.price > 0 ? 1 / last.price : null, address: "", settled: false };
  }
  return null;
}

/**
 * What a swap that just went out changes, for the balances to show at once: the wallet itself
 * reads it off the chain some seconds later. `heldBefore`: the dollars the chain's figures held
 * when it went out. While they still say that, the swap is not in them. `privately`: as much of
 * `tokens` and of `coins` as is the private balance's, where the swap went straight out of it:
 * all of both, since what it pays leaves that balance and what it brings comes into it.
 */
type Ahead = { ids: string[]; heldBefore: string; decimals: number; tokens: bigint; coins: bigint; privately: { tokens: bigint; coins: bigint }; price: number; time: number };

/** A swap that went out as `traded`, priced as `cost`, on top of one that is still ahead of the chain */
function aheadOf(traded: Traded, cost: SwapQuote, decimals: number, heldBefore: string, was: Ahead | null): Ahead {
  const sompi = (amount: string) => (amount.startsWith("-") ? -1n : 1n) * (toUnits(amount.replace("-", ""), 8) ?? 0n);
  const buy = cost.side === "buy";
  // Of several transactions the earlier ones are in the chain's figures by now: the trade is the
  // last, with its share of the fee, and a buy's deposit is its own
  const fee = sompi(cost.network_fee) / BigInt(Math.max(1, cost.transactions));
  const under = buy || cost.transactions === 1 ? sompi(cost.under) : 0n;
  const coins = (buy ? -sompi(traded.coins) : sompi(traded.coins)) - under - fee;
  const tokens = (buy ? 1n : -1n) * (toUnits(traded.tokens, decimals) ?? 0n);
  // A swap straight out of the private balance is its one transaction, and its price names the
  // balance that pays (`brings`): what it pays leaves the private balance, what it brings comes
  // into it, and what the public balance holds stays where it is
  const straight = cost.transactions === 1 && cost.brings?.from === "private";
  const paid = { tokens: straight ? tokens : 0n, coins: straight ? coins : 0n };
  const on = was && was.heldBefore === heldBefore ? was : null;
  const privately = { tokens: paid.tokens + (on?.privately.tokens ?? 0n), coins: paid.coins + (on?.privately.coins ?? 0n) };
  return { ids: [...(on?.ids ?? []), traded.id], heldBefore, decimals, tokens: tokens + (on?.tokens ?? 0n), coins: coins + (on?.coins ?? 0n), privately, price: cost.price_after, time: Date.now() };
}

const plus = (amount: string, more: bigint, decimals: number): string => {
  const now = toUnits(amount, decimals);
  return now === null ? amount : fromUnits(now + more > 0n ? now + more : 0n, decimals);
};

/**
 * The balances with a swap that the chain's figures do not have yet. A swap pays from the public
 * balance and pays into it; one straight out of the private balance pays from that and into it.
 */
function coinsAhead(data: Overview, ahead: Ahead): Overview {
  const paid = ahead.privately.coins;
  const open = { total: plus(data.total, ahead.coins, 8), public: plus(data.public, ahead.coins - paid, 8) };
  return paid === 0n ? { ...data, ...open } : { ...data, ...open, private: plus(data.private, paid, 8) };
}

/**
 * The dollars with such a swap: what is held, and the price it leaves the market at. Where the
 * wallet names the two parts of what it holds, a buy comes to the public one, and a sale leaves
 * that one first and the private one for the rest. A swap straight out of the private part
 * changes that one alone.
 */
function dollarsAhead(dollars: Dollars, ahead: Ahead): Dollars {
  const price = ahead.price > 0 ? ahead.price : dollars.token.price;
  const token = { ...dollars.token, held: plus(dollars.token.held, ahead.tokens, ahead.decimals), price };
  const open = toUnits(dollars.token.public ?? "", ahead.decimals);
  if (open !== null && dollars.token.private !== undefined) {
    const openly = ahead.tokens - ahead.privately.tokens;
    const lacks = open + openly < 0n ? open + openly : 0n;
    token.public = plus(dollars.token.public ?? "0", openly, ahead.decimals);
    token.private = plus(dollars.token.private, lacks + ahead.privately.tokens, ahead.decimals);
  }
  return { ...dollars, token, price: price > 0 ? 1 / price : null };
}

/**
 * The dollars on their way into the wallet: paid in on another chain, and not yet on Dahba. Only a
 * wallet that has asked where to pay in listens, and it is told: nothing is asked on a timer.
 */
function useArriving(dollars: Dollars | null): Deposit[] {
  const [deposits, setDeposits] = useState<Deposit[]>([]);
  const [privately, setPrivately] = useState<Deposit[]>([]);
  const [at, first] = [dollars?.at, dollars?.address];
  // The address the wallet shows to pay in at: its first, or the newest it asked for
  const address = useSyncExternalStore(watchAsked, () => (first ? paidInAt(first) : ""));
  const asked = useSyncExternalStore(watchAsked, () => (address ? askedNow() === address : false));
  // And the private address it last asked deposit addresses for, where it asked for any
  const hidden = useSyncExternalStore(watchAsked, () => (first ? askedPrivatelyNow(first) : ""));
  const arriving = (account: Account) => account.deposits.filter((deposit) => deposit.status === "arriving");
  useEffect(() => {
    if (!at || !address || !asked) return setDeposits([]);
    return live(at, { address }, { account: (account) => setDeposits(arriving(account)) });
  }, [at, address, asked]);
  useEffect(() => {
    if (!at || !hidden) return setPrivately([]);
    return live(at, { address: hidden }, { account: (account) => setPrivately(arriving(account)) });
  }, [at, hidden]);
  return privately.length > 0 ? [...deposits, ...privately] : deposits;
}

/**
 * The Dahba address dollars are paid in for. Every wallet has one from its first address, the same
 * in every app that holds the seed phrase. A wallet that asked for a new one is paid in at that
 * from then on, in this app: the addresses of before stay good, and what is paid to them comes
 * to the wallet all the same.
 */
const DESK_PAID_AT = "dahba.desk.paid-at";
function paidInAt(first: string): string {
  const was = kept<{ first: string; address: string }>(DESK_PAID_AT);
  return was && was.first === first && typeof was.address === "string" && was.address ? was.address : first;
}

const askedWatchers = new Set<() => void>();
const askedNow = () => kept<string>(DESK_ASKED);
const watchAsked = (watcher: () => void) => {
  askedWatchers.add(watcher);
  return () => void askedWatchers.delete(watcher);
};
function hasAsked(address: string) {
  if (askedNow() === address) return;
  keep(DESK_ASKED, address);
  for (const watcher of askedWatchers) watcher();
}

/**
 * The private address this app last asked the desk deposit addresses for, kept with the wallet's
 * first address so that another wallet in this app does not take it for its own. What is paid in
 * for it is watched from Home too.
 */
const DESK_ASKED_PRIVATE = "dahba.desk.asked-private";
function askedPrivatelyNow(first: string): string {
  const was = kept<{ first: string; address: string }>(DESK_ASKED_PRIVATE);
  return was && was.first === first && typeof was.address === "string" ? was.address : "";
}
function hasAskedPrivately(first: string, address: string) {
  if (askedPrivatelyNow(first) === address) return;
  keep(DESK_ASKED_PRIVATE, { first, address });
  for (const watcher of askedWatchers) watcher();
}

/**
 * The addresses the desk takes dollars in at for a Dahba address, and what is on its way to them:
 * asked once, and from then on the desk says when a payment comes in. With another address the
 * ones of before stay until the new ones are told: they stay good, and nothing goes blank.
 */
function useDepositAddresses(at: string, address: string | null, heard: { failed: (why: string) => void; asked: (address: string) => void }): Account | null {
  const [account, setAccount] = useState<Account | null>(null);
  const tell = useRef(heard);
  tell.current = heard;
  useEffect(() => {
    if (!address) return;
    let alive = true;
    let close = () => undefined as void;
    desk
      .account(at, address)
      .then((told) => {
        if (!alive) return;
        setAccount(told);
        tell.current.asked(address);
        close = live(at, { address }, { account: setAccount });
      })
      .catch((err) => alive && tell.current.failed(message(err)));
    return () => {
      alive = false;
      close();
    };
  }, [at, address]);
  return account;
}

/** The mark of USD Coin */
function DollarMark() {
  return (
    <svg className="coin-logo" viewBox="0 0 32 32" aria-hidden>
      <circle cx="16" cy="16" r="16" fill="#2775ca" />
      <path
        d="M12.6 6.3a10.3 10.3 0 0 0 0 19.4M19.4 6.3a10.3 10.3 0 0 1 0 19.4M19.3 13.2c-.3-1.3-1.5-2.1-3.3-2.1-2 0-3.2.9-3.2 2.4 0 3.4 6.6 1.5 6.6 5 0 1.5-1.3 2.5-3.4 2.5-2 0-3.3-.9-3.5-2.4M16 9v2.1m0 9.9v2"
        fill="none"
        stroke="#fff"
        strokeWidth="1.9"
        strokeLinecap="round"
      />
    </svg>
  );
}

/** The mark of a coin of the wallet: Dahba's own, or USD Coin's */
function CoinMark({ dollar }: { dollar: boolean }) {
  return dollar ? <DollarMark /> : <img className="coin-logo" src={logo} alt="" />;
}

/** A coin of the wallet by its mark and its ticker */
function CoinName({ dollar, ticker }: { dollar: boolean; ticker: string }) {
  return (
    <span className="coin-tag">
      <CoinMark dollar={dollar} />
      {ticker}
    </span>
  );
}

/** The choice of which coin a window is about, at the top of it */
function CoinPick({ dollar, pick, ticker, disabled = false }: { dollar: boolean; pick: (dollar: boolean) => void; ticker: string; disabled?: boolean }) {
  return (
    <div className="segments across" role="group" aria-label="Coin">
      {[false, true].map((each) => (
        <button type="button" key={String(each)} className={dollar === each ? "on" : ""} onClick={() => pick(each)} disabled={disabled}>
          <CoinName dollar={each} ticker={each ? ticker : TICKER} />
        </button>
      ))}
    </div>
  );
}

/** An amount with no more decimals than say something at its size: from 100 up two, under that six. Cut, never rounded up. */
function inShort(amount: string): string {
  const [whole, fraction = ""] = amount.split(".");
  const kept = fraction.slice(0, whole.length >= 3 ? 2 : 6).replace(/0+$/, "");
  return kept ? `${whole}.${kept}` : whole;
}

/** A little under an amount, in the same decimals: what a swap must bring for it to go out */
function atLeast(amount: string, decimals: number): string {
  const all = toUnits(amount, decimals);
  return all === null ? "0" : fromUnits((all * 99n) / 100n, decimals);
}

/** From this much worse than the market's price, a swap says in red what that costs */
const IMPACT_WARNS = 0.05;
/** From here its button says that it is pressed all the same */
const IMPACT_IS_LARGE = 0.15;

/**
 * How much of what a swap pays is lost to the price it trades at, as a part of one: the pool's
 * price moves against a trade while it goes through, the more the larger the trade is beside the
 * pool. It is what is paid, at the market's price, less what comes back, over what is paid: never
 * more than all of it. The pool's fee is not in it: that has its own line.
 */
function impactOf(quote: SwapQuote): number | null {
  const [tokens, coins, fee] = [Number(quote.tokens), Number(quote.coins), Number(quote.market_fee)];
  const buy = quote.side === "buy";
  // What traded for what, before the fee
  const [moved, paid] = quote.fee_in_tokens ? [buy ? tokens + fee : tokens - fee, coins] : [tokens, buy ? coins - fee : coins + fee];
  if (!(quote.price_now > 0) || !(moved > 0) || !(paid > 0)) return null;
  const price = paid / moved;
  // `price` and the market's are coins for one token: a buy pays coins, a sale gets them
  return Math.max(0, buy ? 1 - quote.price_now / price : 1 - price / quote.price_now);
}

/** A part of one as a percentage with the digits that say something: 0.31%, 31.2% */
function percent(part: number): string {
  const of100 = part * 100;
  if (of100 < 0.01) return "<0.01%";
  return `${of100.toFixed(of100 < 10 ? 2 : 1)}%`;
}

/**
 * The window that swaps coins for dollars and back. It prices itself as it is filled in, and its
 * one button swaps. Whatever the swap takes first, the wallet does by itself.
 */
function Swap({ data, dollars, onSwapped, onClose }: { data: Overview; dollars: Dollars; onSwapped: (traded: Traded, cost: SwapQuote) => void; onClose: () => void }) {
  const { token, price } = dollars;
  // A swap out of coins pays them out of both balances as one: what one lacks, the other brings
  const coins = fromUnits((toUnits(data.private_spendable, 8) ?? 0n) + (toUnits(data.public_spendable, 8) ?? 0n), 8);
  // "buy" pays coins for dollars, "sell" pays dollars for coins. Starts on what the wallet has.
  const [side, setSide] = useState<Side>(() => (Number(token.held) > 0 && !(Number(coins) > 0) ? "sell" : "buy"));
  const [amount, setAmount] = useState("");
  const [quote, setQuote] = useState<SwapQuote | null>(null);
  const [quoted, setQuoted] = useState("");
  const [error, setError] = useState("");
  const [stage, setStage] = useState<"edit" | "sending" | "sent">("edit");
  const [missed, setMissed] = useState(0);
  const [sentCount, setSentCount] = useState(0);
  const [traded, setTraded] = useState<Traded | null>(null);
  // What the trade that went out cost, as it was priced at the press
  const [cost, setCost] = useState<SwapQuote | null>(null);
  const form = useRef<HTMLFormElement>(null);
  const [formHeight, setFormHeight] = useState(0);
  const open = useOpen();
  // From the press until its swap is made, or could not be
  const pressed = useRef(false);
  useEffect(() => {
    const stop = listen<{ done: number; total: number }>("send-progress", (event) => setSentCount(event.payload.done));
    return () => void stop.then((off) => off());
  }, []);

  const buy = side === "buy";
  const [pays, gets] = buy ? [TICKER, token.ticker] : [token.ticker, TICKER];
  const swap: SwapOf = { token: token.id, side, amount };
  const complete = Number(amount) > 0;
  const key = JSON.stringify(swap);
  const priced = (result: SwapQuote) => {
    setQuote(result);
    setQuoted(key);
  };

  // The key proofs are made with is built by the time the window opens, where the wallet did
  // not build it when it was unlocked. An app from before this has no such call.
  useEffect(() => {
    if (stage === "edit") void api.warmUp().catch(() => undefined);
  }, [stage]);

  // Price the swap a moment after the typing stops
  useEffect(() => {
    if (!complete) {
      setQuote(null);
      setError("");
      return;
    }
    let stale = false;
    let ahead: ReturnType<typeof setTimeout> | undefined;
    let made: (() => void) | undefined;
    // The proof made ahead. Not of a swap that was pressed: the press makes its proof, and one
    // asked for after it would be of a second swap like it. And not beside another payment that
    // is being made behind its window: that one's proof has the cores, and what it spends is not
    // this swap's to spend. It waits for that one to be made.
    const prove = () => {
      if (pressed.current) return;
      if (!makingAny()) return void api.swapAhead(swap).catch(() => undefined);
      made ??= watchOnWay(() => {
        if (makingAny()) return;
        made?.();
        made = undefined;
        prove();
      });
    };
    const timer = setTimeout(() => {
      api
        .swapQuote(swap)
        .then((result) => {
          if (stale) return;
          priced(result);
          setError("");
          // Once the price has stood for a moment, the swap itself is proven while it is read.
          // One the pool is short for is never sent, and not proven.
          if (!shortOf(result)) ahead = setTimeout(prove, PROVES_AHEAD_AFTER - 250);
        })
        .catch((err) => {
          if (stale) return;
          setQuote(null);
          setError(message(err));
        });
    }, 250);
    return () => {
      stale = true;
      clearTimeout(timer);
      clearTimeout(ahead);
      made?.();
    };
    // `key` stands for every field of the swap
  }, [key, complete]);

  const brings = (of: SwapQuote) => (buy ? of.tokens : of.coins);
  // A swap straight out of the private balance, which brings what it brings into it too: the coin
  // under it opens the coin's private side for good, where its first private buy pays that
  const straight = (of: SwapQuote) => of.transactions === 1 && of.brings?.from === "private";
  // A pool gives no more than it holds, and its price for an amount past that is for less than was
  // typed. Such a price is no swap: the window says the pool is short and sends nothing.
  const payDecimals = buy ? 8 : token.decimals;
  const shortOf = (of: SwapQuote) => (toUnits(buy ? of.coins : of.tokens, payDecimals) ?? 0n) < (toUnits(amount, payDecimals) ?? 0n);
  // What a pool that is short holds of what it gives: its price takes all of it, and the pool's
  // fee is part of that where the fee is in the coin it gives
  const heldBy = (of: SwapQuote) => {
    const decimals = buy ? token.decimals : 8;
    const fee = of.fee_in_tokens === buy ? (toUnits(of.market_fee, decimals) ?? 0n) : 0n;
    const all = fromUnits((toUnits(brings(of), decimals) ?? 0n) + fee, decimals);
    return buy ? cents(all) : pretty(inShort(all));
  };
  const send = async () => {
    if (!complete) return setMissed((count) => count + 1);
    if (pressed.current) return;
    pressed.current = true;
    setStage("sending");
    setSentCount(0);
    let making = "";
    try {
      // Pressed before the price for the last keystroke came in: ask for it now
      let current = quote;
      if (!current || quoted !== key) {
        current = await api.swapQuote(swap);
        priced(current);
      }
      setError("");
      if (shortOf(current)) return setStage("edit");
      // The window says at the press what is being done, and can be closed: the swap is made
      // behind it, as a payment is (see `Send`). Out of the private balance that is seconds of
      // proving in a browser, more on a phone, and nobody has to watch a button for them. The
      // list of transactions carries it meanwhile, by what it pays.
      const paying = { amount, from: current.brings?.from ?? "public", own: false, swap: true, ...(buy ? {} : { asset: token.ticker }) };
      making = makingNow({ ...paying, time: Date.now() });
      setCost(current);
      setTraded(null);
      setFormHeight(form.current?.getBoundingClientRect().height ?? 0);
      setStage("sent");
      const done = await api.swap(swap, atLeast(brings(current), buy ? token.decimals : 8));
      madeNow(making, { ...paying, id: done.id, time: Date.now() });
      onSwapped(done, current);
      setTraded(done);
    } catch (err) {
      // Whoever is still at the window is told there, on the form as it was filled in, with the
      // price as it is now: it may be what changed. With the window closed the list says
      // "Not swapped", and why.
      if (!making || open.current) {
        if (making) madeNow(making);
        setError(message(err));
        setStage("edit");
        api
          .swapQuote(swap)
          .then(priced)
          .catch(() => undefined);
      } else notMadeNow(making, message(err));
    } finally {
      pressed.current = false;
    }
  };

  const turn = () => {
    setSide(buy ? "sell" : "buy");
    setAmount("");
    setQuote(null);
    setError("");
  };
  // All of the dollars; of the coins, all but what stays under the dollars and what the fees take.
  // Or a part of that.
  const fill = (percent: number) => {
    if (buy) {
      const most = Math.floor((Math.max(0, Math.floor(Number(coins)) - 6) * percent) / 100);
      return setAmount(most > 0 ? String(most) : "");
    }
    const all = toUnits(token.held, token.decimals) ?? 0n;
    setAmount(all > 0n ? fromUnits((all * BigInt(percent)) / 100n, token.decimals) : "");
  };
  // What an amount of either coin is worth in dollars, for the line under it
  const worth = (of: string, dollar: boolean) => (Number(of) > 0 ? (dollar ? usd(Number(of)) : price !== null ? usd(Number(of) * price) : "") : "");
  const balanceOf = (dollar: boolean) => (dollar ? `${cents(token.held)} ${token.ticker}` : `${pretty(buy ? coins : data.total)} ${TICKER}`);
  const sending = stage === "sending";
  const several = quote !== null && quote.transactions > 1;
  const answer = quote && quoted === key ? quote : null;
  // Of a price for less than was typed nothing is shown but how much the pool can take
  const short = answer !== null && shortOf(answer);
  const shown = short ? null : answer;
  const impact = shown ? impactOf(shown) : null;
  const warns = impact !== null && impact >= IMPACT_WARNS;
  // What the price impact costs, in dollars: that part of what is paid
  const lost = warns && shown ? (buy ? (price !== null ? Number(shown.coins) * price * impact : null) : Number(shown.tokens) * impact) : null;
  const said = sending
    ? ""
    : short && answer
      ? `Not enough liquidity for this swap. The pool has ${heldBy(answer)} ${gets}, enough for ${pretty(inShort(buy ? answer.coins : answer.tokens))} ${pays}.`
      : lost !== null
        ? `You lose about ${usd(lost)} to price impact.`
        : "";

  if (stage === "sent" && cost) {
    // The node has it once it says what was traded. Before that the wallet is still making it:
    // what comes is what its price said, and it has no transaction yet
    const [got, gave] = traded ? (buy ? [traded.tokens, traded.coins] : [traded.coins, traded.tokens]) : [brings(cost), amount];
    return (
      <Dialog onClose={onClose}>
        <div className="form" style={{ minHeight: formHeight }}>
          <Outcome title={traded ? "Swapped" : "Swapping"} state={traded ? "done" : "coming"} icon="turn" progress={!traded && cost.transactions > 1 ? sentCount / cost.transactions : undefined}>
            <Sum dollar={buy}>
              {pretty(got)} <span className="unit">{gets}</span>
            </Sum>
            <div className="muted on">
              for{" "}
              <span className="named">
                <CoinMark dollar={!buy} />
                {pretty(gave)} {pays}
              </span>
            </div>
          </Outcome>
          <div className="lines">
            <div className="row">
              <span className="muted">Pool fee</span>
              <span>{cost && `${pretty(cost.market_fee)} ${cost.fee_in_tokens ? token.ticker : TICKER}`}</span>
            </div>
            <div className="row">
              <span className="muted">Network fee</span>
              <span>{cost && <Amount value={cost.network_fee} />}</span>
            </div>
            <div className="row">
              <span className="muted">Transaction</span>
              <div className={traded ? "ref" : "ref early"}>
                {traded ? (
                  <Copy text={traded.id} className="mono">
                    {shorten(traded.id, 6, 6)}
                  </Copy>
                ) : (
                  <span className="mono">&nbsp;</span>
                )}
                {onExplorer(data) && <Explore id={traded?.id ?? ""} />}
              </div>
            </div>
          </div>
          <div className="foot">
            <button className="btn primary wide big" onClick={onClose}>
              Done
            </button>
          </div>
        </div>
      </Dialog>
    );
  }

  return (
    <Dialog title="Swap" busy={sending} onClose={onClose}>
      <form
        ref={form}
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void send();
        }}
      >
        <div className="swap-boxes">
          <label className={`swap-box ${missedClass(!complete, missed)}`}>
            <span className="row between">
              <span className="swap-name">You pay</span>
              <span className="swap-fills">
                <button type="button" className="link small" onClick={() => fill(50)} disabled={sending}>
                  50%
                </button>
                <button type="button" className="link small" onClick={() => fill(100)} disabled={sending}>
                  Max
                </button>
              </span>
            </span>
            <span className="swap-amount">
              <input
                inputMode="decimal"
                placeholder="0"
                value={amount}
                onChange={(event) => setAmount(buy ? cleanAmount(event.target.value) : cleanUnits(event.target.value, token.decimals))}
                // Read only, not disabled, while it swaps: Safari greys a disabled box out whatever
                // its colour says, and what is paid should look as what is got does
                readOnly={sending}
                data-first
              />
              <CoinName dollar={!buy} ticker={pays} />
            </span>
            <span className="row between swap-under">
              <span>{worth(amount, !buy)}</span>
              <span>Balance {balanceOf(!buy)}</span>
            </span>
          </label>
          <button type="button" className="turn" onClick={turn} disabled={sending} aria-label={`Swap ${gets} for ${pays}`} title="The other way">
            <Icon name="arrowDown" />
          </button>
          <div className="swap-box">
            <span className="row between">
              <span className="swap-name">You get</span>
            </span>
            <span className="swap-amount">
              <output className={shown ? "" : "none"} title={shown ? `${pretty(brings(shown))} ${gets}` : undefined}>
                {shown ? pretty(inShort(brings(shown))) : "0"}
              </output>
              <CoinName dollar={buy} ticker={gets} />
            </span>
            <span className="row between swap-under">
              <span>{shown ? worth(brings(shown), buy) : ""}</span>
              <span>Balance {buy ? balanceOf(true) : `${pretty(data.total)} ${TICKER}`}</span>
            </span>
          </div>
        </div>
        <div className="lines">
          <div className="row">
            <span className="muted">Price</span>
            <div className="ref">
              <span>{shown && shown.price > 0 ? `1 ${TICKER} = ${usd(1 / shown.price)}` : price !== null ? `1 ${TICKER} = ${usd(price)}` : ""}</span>
              {/* The chart of this price, in the browser: on the main network, which is the one it is of */}
              {onExplorer(data) && (
                <a
                  className="explore"
                  href={CHART_LINK}
                  target="_blank"
                  rel="noopener noreferrer"
                  aria-label="Chart"
                  title="Chart"
                  onClick={(event) => {
                    if (__WEB__) return;
                    event.preventDefault();
                    void api.chart().catch(() => {});
                  }}
                >
                  <Icon name="chart" />
                </a>
              )}
            </div>
          </div>
          <div className="row">
            <span className="muted">Price impact</span>
            <span className={warns ? "warns" : undefined}>{impact !== null && percent(impact)}</span>
          </div>
          <div className="row">
            <span className="muted">Pool fee</span>
            <span>{shown && `${pretty(shown.market_fee)} ${shown.fee_in_tokens ? token.ticker : TICKER}`}</span>
          </div>
          <div className="row">
            <span className="muted">Network fee</span>
            <span>{shown && <Amount value={shown.network_fee} />}</span>
          </div>
          {shown && shown.under !== "0" && (
            <div className="row">
              {straight(shown) ? (
                <span className="muted" title={`The first private buy of ${token.ticker} pays it, once`}>
                  Opening fee
                </span>
              ) : (
                <span className="muted">{shown.under.startsWith("-") ? "Deposit refund" : "Refundable deposit"}</span>
              )}
              <span>
                <Amount value={shown.under.replace("-", "")} />
              </span>
            </div>
          )}
        </div>
        <div className="foot">
          <p className={`note ${error || said ? "error" : ""}`}>{error || said || (several && !quote.brings ? `${quote.transactions} transactions` : "")}</p>
          <Button busy={sending} disabled={short}>
            {impact !== null && impact >= IMPACT_IS_LARGE ? "Swap anyway" : "Swap"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

const CHAIN_NAMES: Record<Network, string> = { dahba: "Dahba", solana: "Solana", base: "Base" };

/** The choice of where dollars go or come in: Dahba first, then the chains the desk pays on */
function NetworkPick({ chains, chain, pick, disabled = false }: { chains: Network[]; chain: Network; pick: (chain: Network) => void; disabled?: boolean }) {
  return (
    <div className="segments across" role="group" aria-label="Network">
      {chains.map((each) => (
        <button type="button" key={each} className={chain === each ? "on" : ""} onClick={() => pick(each)} disabled={disabled}>
          <span className="coin-tag">
            <ChainMark chain={each} />
            {CHAIN_NAMES[each]}
          </span>
        </button>
      ))}
    </div>
  );
}

/** Which network the Send window paid dollars out on last, kept for the next time it opens */
const SEND_CHAIN = "dahba.send.chain";

/**
 * The window that sends dollars: on Dahba, where they stay dollars on Dahba, or on another chain,
 * where they are paid out as USDC. Which one is picked, never read off the address: chains write
 * their addresses alike. With `own` it moves them between the wallet's own two balances instead.
 */
function PayDollars({ data, dollars, coins, own = false, sizer = false, beside, onClose }: { data: Overview; dollars: Dollars; coins: ReactNode; own?: boolean; sizer?: boolean; beside?: ReactNode; onClose: () => void }) {
  const { token, info, at, price } = dollars;
  const [to, setTo] = useState("");
  // The camera is over the form, looking for the QR code of an address
  const [scanning, setScanning] = useState(false);
  const [amount, setAmount] = useState("");
  // What paying out to the address costs, for an address of another chain
  const [payout, setPayout] = useState<PayoutFee | null>(null);
  const [quote, setQuote] = useState<TokenQuote | null>(null);
  const [quoted, setQuoted] = useState("");
  const [error, setError] = useState("");
  const [stage, setStage] = useState<"edit" | "sending" | "sent">("edit");
  const [missed, setMissed] = useState(0);
  const [sentCount, setSentCount] = useState(0);
  const [sentId, setSentId] = useState("");
  // How far a payment out is, as the desk tells it
  const [out, setOut] = useState<Withdrawal | null>(null);
  // What the payment that went out cost, as it was priced at the press
  const [cost, setCost] = useState<TokenQuote | null>(null);
  const form = useRef<HTMLFormElement>(null);
  const [formHeight, setFormHeight] = useState(0);
  useEffect(() => {
    const stop = listen<{ done: number; total: number }>("send-progress", (event) => setSentCount(event.payload.done));
    return () => void stop.then((off) => off());
  }, []);

  const chains: Network[] = ["dahba", ...info.chains.map((each) => each.chain)];
  const [chain, setChain] = useState<Network>(() => {
    const was = kept<Network>(SEND_CHAIN);
    return was && chains.includes(was) ? was : "dahba";
  });
  const pick = (next: Network) => {
    setChain(next);
    keep(SEND_CHAIN, next);
  };
  // The two parts of the balance, where the engine says them: one before that pays out of all it holds
  const parts = token.private !== undefined;
  const partHeld = (kind: Balance) => (!parts ? token.held : kind === "public" ? (token.public ?? "0") : (token.private ?? "0"));
  // A move starts on the part that has something in it. A payment is private unless that was
  // switched off the last time, as one of coins is: it comes out of both parts as one.
  const [from, setFrom] = useState<Balance>(() => (!own ? sendStartsOn() : Number(partHeld("public")) > 0 || !(Number(partHeld("private")) > 0) ? "public" : "private"));
  const setPrivate = (on: boolean) => {
    setFrom(on ? "private" : "public");
    keepSendPrivate(on);
  };
  // Private is a way of paying on Dahba. What is paid out on another chain is public there: it
  // comes out of the public part first.
  const privately = parts && chain === "dahba" && from === "private";
  const paidFrom = parts ? { from: privately ? ("private" as const) : ("public" as const) } : {};
  // A payment out of the private part carries two proofs: one for the dollars, one for the coins
  // that pay its fee. The second is the same whomever the payment is to, so it is made as soon as
  // the form stands open, and the payment waits for the first alone once it is typed. Asked again
  // when an address is typed: one that is public is paid in another way than a private one.
  const typedTo = !own && chain === "dahba" && /^dahba[a-z]*1[0-9a-z]{58,}$/.test(to.trim()) ? to.trim() : "";
  const spendsPrivate = parts && (own ? from === "private" : privately);
  useEffect(() => {
    if (sizer || !parts || stage !== "edit") return;
    void api.warmUp().catch(() => undefined);
    if (!spendsPrivate) return;
    const coins = own ? { token: token.id, from } : typedTo ? { token: token.id, from, to: typedTo } : { token: token.id, from, unaddressed: true };
    const ahead = setTimeout(() => void api.tokenCoinsAhead(coins).catch(() => undefined), 150);
    return () => clearTimeout(ahead);
  }, [sizer, parts, spendsPrivate, own, from, typedTo, token.id, stage]);
  // What a payment can come out of: both parts as one (what the part it leaves from lacks, the
  // other sends over first). A move is out of the part it names.
  const payable = own ? partHeld(from) : token.held;
  const address = to.trim();
  // A note for whoever is paid, as with coins (`Pay`): on Dahba, to a private address
  const note = usePaymentMemo(isPrivateAddress(address), !own && chain === "dahba" && takesMemos());
  const { memo, setMemo } = note;
  const memoGoes = note.goes;
  const noAmount = !(Number(amount) > 0);
  const noAddress = !own && address === "";
  const complete = !noAmount && !noAddress;
  const key = JSON.stringify([own, chain, address, amount, !parts ? "" : own ? from : privately, memoGoes ? memo : ""]);

  /** The payment on Dahba: to the address itself, or to the desk with a note that says where to pay out */
  const priceIt = async (): Promise<[TokenPayment, TokenQuote, PayoutFee | null]> => {
    let fee: PayoutFee | null = null;
    // A move names the balance it leaves and no address: it goes to the wallet's other one
    if (own) {
      const payment: TokenPayment = { token: token.id, from, amount };
      return [payment, await api.tokenQuote(payment), null];
    }
    let payment: TokenPayment = { token: token.id, ...paidFrom, to: address, amount, ...(memoGoes ? { memo } : {}) };
    if (chain !== "dahba") {
      if (!isAddressOn(chain, address)) throw `That is not a ${CHAIN_NAMES[chain]} address.`;
      if (!info.send_to) throw "Dollars cannot be paid out right now.";
      fee = await desk.payoutFee(at, chain, address);
      // A desk that pays that address on another chain than the one picked is not paid through
      if (fee.chain !== chain) throw `Dollars cannot be paid out on ${CHAIN_NAMES[chain]} right now.`;
      if (fee.paused) throw `${CHAIN_NAMES[fee.chain]} is paused right now. Try again later.`;
      const all = toUnits(amount, token.decimals);
      if (all === null || all <= BigInt(fee.fee)) throw `Send more than the payout fee of ${units(fee.fee, token.decimals)} ${token.ticker}.`;
      payment = { token: token.id, ...paidFrom, to: info.send_to, amount, note: fee.note };
    }
    return [payment, await api.tokenQuote(payment), fee];
  };
  const priced = (result: TokenQuote, fee: PayoutFee | null) => {
    setQuote(result);
    setPayout(fee);
    setQuoted(key);
  };

  // As for coins (`Pay`): the reason a payment was turned down stays until the form is changed
  const refusedAs = useRef<string | null>(null);
  // Price the payment a moment after the typing stops
  useEffect(() => {
    if (refusedAs.current !== key) refusedAs.current = null;
    if (!complete) {
      setQuote(null);
      setPayout(null);
      setError("");
      return;
    }
    let stale = false;
    let ahead: ReturnType<typeof setTimeout> | undefined;
    const timer = setTimeout(() => {
      priceIt()
        .then(([payment, result, fee]) => {
          if (stale) return;
          priced(result, fee);
          if (refusedAs.current === null) setError("");
          // Once the form has stood as it is for a moment, a payment that takes a proof is proven
          // while it is read, as a payment of coins is. An engine from before this has no such call.
          if (parts) ahead = setTimeout(() => void api.tokenProveAhead(payment).catch(() => undefined), PROVES_AHEAD_AFTER - 250);
        })
        .catch((err) => {
          if (stale) return;
          setQuote(null);
          setError(message(err));
        });
    }, 250);
    return () => {
      stale = true;
      clearTimeout(timer);
      clearTimeout(ahead);
    };
    // `key` stands for every field of the payment. One that could not be priced is priced again
    // when the part it is paid from changes: dollars on their way in stop lacking a moment later.
  }, [key, complete, error ? payable : ""]);

  // A payment out is followed to its end: the desk says when it moves on
  useEffect(() => {
    if (stage !== "sent" || !payout || !sentId) return;
    return live(at, { withdrawal: sentId }, { withdrawal: setOut });
  }, [stage, sentId]);

  const open = useOpen();
  const pressed = useRef(false);
  const send = async () => {
    if (!complete) return setMissed((count) => count + 1);
    if (pressed.current) return;
    pressed.current = true;
    setStage("sending");
    setSentCount(0);
    let making = "";
    try {
      // Priced again at the press: the fee of the other chain is the one of this moment
      const [payment, result, fee] = await priceIt();
      priced(result, fee);
      refusedAs.current = null;
      setError("");
      // As for coins (`Pay`): the window says at the press what is being done and can be closed,
      // and the payment is made behind it
      making = makingNow({ amount, from: (own ? from === "private" : privately) ? "private" : "public", own, time: Date.now(), asset: token.ticker });
      setCost(result);
      setSentId("");
      setFormHeight(form.current?.getBoundingClientRect().height ?? 0);
      setStage("sent");
      const id = await api.tokenSend(payment);
      // Its row comes with its block, a moment later: the wallet lists a token's payments from the chain
      madeNow(making);
      setSentId(id);
    } catch (err) {
      if (!making || open.current) {
        if (making) madeNow(making);
        refusedAs.current = key;
        setError(message(err));
        setStage("edit");
      } else notMadeNow(making, message(err));
    } finally {
      pressed.current = false;
    }
  };

  const sending = stage === "sending";
  const several = quote !== null && quote.transactions > 1;
  const shown = quote && quoted === key ? quote : null;
  const fee = shown ? payout : null;
  const arrives = fee ? fromUnits((toUnits(amount, token.decimals) ?? 0n) - BigInt(fee.fee), token.decimals) : amount;
  // Coins that go along with the dollars, where the payment carries some
  const under = shown !== null && shown.under !== "0" && !shown.under.startsWith("-");

  // What the window turns into at the press. `unseen`: under the form, where it only gives the
  // window its height (see `Stack`)
  const end = (unseen = false) => {
    const paid = out?.status === "paid";
    const held = out?.status === "held" ? out.why || "It was not paid out." : "";
    const confirming = out?.status === "confirming" ? out : null;
    // Before the wallet has made it (`sentId` is empty) nothing was sent yet, and it says so
    const made = sentId !== "";
    const title = !made ? (own ? "Moving" : "Sending") : own ? "Moved" : !payout ? "Sent" : paid ? "Paid" : held ? "Not paid" : "On its way";
    return (
      <>
        <div className="form" style={unseen ? undefined : { minHeight: formHeight }}>
          <Outcome
            title={title}
            state={!made ? "coming" : !payout || paid ? "done" : held ? "failed" : "coming"}
            progress={confirming ? confirming.blocks / Math.max(1, confirming.of) : undefined}
            icon={own ? "move" : "send"}
          >
            <Sum dollar>
              {cents(arrives)} <span className="unit">{payout ? "USDC" : token.ticker}</span>
            </Sum>
            {/* Where it went: the other balance, or the network it was paid on, which was picked
                (as picked, and not as priced: the end stands unseen under the form from the start) */}
            {own ? (
              <div className="muted">
                <Kind kind={from === "public" ? "private" : "public"} />
              </div>
            ) : (
              <OnChains chains={[chain]} />
            )}
          </Outcome>
          <div className="lines">
            {parts && !own && !payout && (
              <div className="row">
                <span className="muted">Private</span>
                <span>{privately ? "On" : "Off"}</span>
              </div>
            )}
            {!own && (
              <div className="row">
                <span className="muted">To</span>
                <Copy text={address} className="mono">
                  {payout ? shorten(address, 6, 6) : shorten(address, 10, 8)}
                </Copy>
              </div>
            )}
            {payout && (
              <div className="row">
                <span className="muted">Payout fee</span>
                <span>{`${units(payout.fee, token.decimals)} USDC`}</span>
              </div>
            )}
            <div className="row">
              <span className="muted">Network fee</span>
              <span>{cost && <Amount value={cost.network_fee} price={price} />}</span>
            </div>
            <div className="row">
              <span className="muted">Transaction</span>
              <div className={made ? "ref" : "ref early"}>
                {made ? (
                  <Copy text={sentId} className="mono">
                    {shorten(sentId, 6, 6)}
                  </Copy>
                ) : (
                  <span className="mono">&nbsp;</span>
                )}
                {onExplorer(data) && <Explore id={sentId} />}
              </div>
            </div>
            {payout && (
              <div className="row">
                <span className="muted">{paid ? `On ${CHAIN_NAMES[payout.chain]}` : "Status"}</span>
                {out?.status === "paid" && out.out_tx ? (
                  <Copy text={out.out_tx} className="mono">
                    {shorten(out.out_tx, 6, 6)}
                  </Copy>
                ) : (
                  <span>{confirming ? `Confirming, ${Math.min(99, Math.floor((confirming.blocks / Math.max(1, confirming.of)) * 100))}%` : out?.status === "sending" ? `Sending on ${CHAIN_NAMES[payout.chain]}` : held ? "" : "Confirming"}</span>
                )}
              </div>
            )}
          </div>
          <div className="foot">
            {held && <p className="note error">{held}</p>}
            <button className="btn primary wide big" onClick={onClose}>
              Done
            </button>
          </div>
        </div>
      </>
    );
  };
  if (stage === "sent") return <Dialog onClose={onClose}>{end()}</Dialog>;

  const body = (
    <form
      ref={form}
      className={scanning ? "form scanning" : "form"}
      onSubmit={(event) => {
        event.preventDefault();
        void send();
      }}
    >
      {coins}
      {own ? (
        <div className="segments" role="group" aria-label="Move">
          {BALANCES.map((kind) => (
            <button type="button" key={kind} className={from === kind ? "on" : ""} onClick={() => setFrom(kind)} disabled={sending} data-from={kind}>
              <span className="route">
                <Kind kind={kind} />
                <Icon name="arrow" />
                <Kind kind={kind === "public" ? "private" : "public"} />
              </span>
              <small>
                {cents(partHeld(kind))} {token.ticker}
              </small>
            </button>
          ))}
        </div>
      ) : (
        <>
          <NetworkPick chains={chains} chain={chain} pick={pick} disabled={sending} />
          {/* Whether it is paid privately, as in a payment of coins: one switch, and the wallet's
              two parts pay as one. It is a way of paying on Dahba: on another network its room stays. */}
          {parts && (
            <PrivateLine className="privacy" on={privately} onChange={setPrivate} about={PRIVATE_SEND} disabled={sending} spare={chain !== "dahba"} />
          )}
          <label className="field">
            To
            <AddressInput value={to} onChange={setTo} placeholder={`${CHAIN_NAMES[chain]} address`} missing={noAddress} missed={missed} disabled={sending} onScan={() => setScanning(true)} />
          </label>
        </>
      )}
      <label className="field">
        <span className="row between">
          Amount
          <button type="button" className="link small" onClick={() => setAmount(payable)} disabled={sending}>
            {cents(payable)} {token.ticker}
          </button>
        </span>
        <div className="amount-input">
          <input
            className={missedClass(noAmount, missed)}
            inputMode="decimal"
            placeholder="0"
            value={amount}
            onChange={(event) => setAmount(cleanUnits(event.target.value, token.decimals))}
            disabled={sending}
            data-first={own ? true : undefined}
          />
          <span>{token.ticker}</span>
        </div>
      </label>
      {/* The lines, in the room of as many as the form ever has (a payout on Solana or Base has two
          more), so that the window is one size whichever network is picked. On Dahba a note's
          "+ Add note", and its box, stand in that room: the window does not move for them. */}
      <div className="lines-room">
        <div className="noted">
          {note.shown && <MemoField value={memo} onChange={setMemo} open={note.open} onOpen={note.setOpen} disabled={sending} />}
          <div className="lines">
            {!own && chain !== "dahba" && (
              <>
                <div className="row">
                  <span className="muted">Payout fee</span>
                  <span>{fee && `${units(fee.fee, token.decimals)} USDC`}</span>
                </div>
                <div className="row">
                  <span className="muted">They get</span>
                  <span>{fee && `${cents(arrives)} USDC`}</span>
                </div>
              </>
            )}
            <div className="row">
              <span className="muted">Network fee</span>
              <span>{shown && <Amount value={shown.network_fee} price={price} />}</span>
            </div>
            {under && (
              <div className="row">
                <span className="muted">{own ? "Set aside" : "Sent with it"}</span>
                <span>
                  <Amount value={shown.under} price={price} />
                </span>
              </div>
            )}
          </div>
        </div>
        <div className="lines room" aria-hidden>
          {Array.from({ length: own ? 2 : 4 }, (_, at) => (
            <div className="row spare" key={at}>
              <span>{"\u00a0"}</span>
            </div>
          ))}
        </div>
      </div>
      <div className="foot">
        <p className={`note ${error ? "error" : ""}`}>{error || (several && !quote.brings ? `${sending ? `${sentCount} of ` : ""}${quote.transactions} transactions` : "")}</p>
        <Button busy={sending}>{own ? "Move" : "Send"}</Button>
      </div>
      {scanning && (
        <Scan
          onRead={(address) => {
            setTo(address);
            setScanning(false);
          }}
          onClose={() => setScanning(false)}
        />
      )}
    </form>
  );
  // The form and its end, for the window of the other coin to be as tall as both
  if (sizer)
    return (
      <Stack unseen end={end(true)}>
        {body}
      </Stack>
    );
  return (
    <Dialog title={own ? "Move" : "Send"} busy={sending} onClose={onClose}>
      <Stack beside={beside} end={end(true)}>
        {body}
      </Stack>
    </Dialog>
  );
}

/** Whether Dahba's two balances show under it on Home */
const HOME_PARTS = "dahba.home.parts";
/** The same for a token that has two parts, by its ticker */
const partsKey = (ticker: string) => `${HOME_PARTS}.${ticker.toLowerCase()}`;

/** Which network the Receive window showed last for dollars, kept for the next time it opens */
const RECEIVE_CHAIN = "dahba.receive.chain";

/**
 * The window that takes dollars in: the wallet's own address on Dahba, and an address on Solana
 * and one on Base, which are this wallet's for good. USDC paid to any shows in the wallet as dollars.
 */
/**
 * What a payment in goes through, as the bar shows it piece by piece: it arrives on its chain (the
 * first piece is full as soon as it is seen), it is taken in, and it is paid out on Dahba. Each
 * says what is happening while its piece moves.
 */
const DEPOSIT_STEPS: ((chain: string) => string)[] = [(chain) => `seen on ${chain}`, (chain) => `arrived on ${chain}`, () => "on its way to your wallet"];

function ReceiveDollars({ data, dollars, coins, onClose }: { data: Overview; dollars: Dollars; coins: ReactNode; onClose: () => void }) {
  const { at, info, token } = dollars;
  // On Dahba, then on the chains the desk takes them in on
  const chains: Network[] = ["dahba", ...info.chains.map((each) => each.chain)];
  // A wallet that picked none yet is shown where dollars come in from outside
  const [chain, setChain] = useState<Network>(() => {
    const was = kept<Network>(RECEIVE_CHAIN);
    return was && chains.includes(was) ? was : (info.chains[0]?.chain ?? "dahba");
  });
  // On Dahba dollars come in at a public address or, at a switch, at the wallet's private one,
  // where the engine has the private part of tokens. Private is no network: it is a kind of
  // Dahba address.
  const hasPrivate = token.private !== undefined;
  // From another chain they come in at the private address as well, where the desk says its
  // keeper hands dollars to one: the deposit addresses shown are then that address's own
  const privateIn = hasPrivate && info.private_in === true;
  const [toPrivate, setToPrivate] = useState(receivedPrivately);
  const privately = hasPrivate && toPrivate && (chain === "dahba" || privateIn);
  const [error, setError] = useState("");
  // The address of the wallet's that the dollars are paid in for
  const [paidAt, setPaidAt] = useState(() => paidInAt(dollars.address));
  // The private address deposit addresses were asked for: from the moment they are to be shown
  const [privateFor, setPrivateFor] = useState<string | null>(null);
  const showsPrivateIn = privately && chain !== "dahba";
  useEffect(() => {
    if (showsPrivateIn) setPrivateFor(data.private_address);
  }, [showsPrivateIn, data.private_address]);
  const openAccount = useDepositAddresses(at, paidAt, {
    failed: setError,
    asked: (address) => {
      setError("");
      hasAsked(address);
    },
  });
  const privateAccount = useDepositAddresses(at, privateFor, {
    failed: setError,
    asked: (address) => {
      setError("");
      hasAskedPrivately(dollars.address, address);
    },
  });
  // The one whose addresses are shown, and the payments in of both
  const account = showsPrivateIn ? privateAccount : openAccount;
  const deposits = [...(openAccount?.deposits ?? []), ...(privateAccount?.deposits ?? [])];
  const [making, setMaking] = useState(false);
  // The payments in seen on their way while this window is open: once they are all in the wallet,
  // the window says what was received
  const [watched, setWatched] = useState<string[]>([]);
  const foot = useRef<HTMLDivElement>(null);
  const tall = useRef(0);
  useEffect(() => {
    const coming = deposits.filter((deposit) => deposit.status === "arriving" && !watched.includes(deposit.id)).map((deposit) => deposit.id);
    if (coming.length > 0) setWatched([...watched, ...coming]);
  }, [openAccount, privateAccount, watched]);
  // The room the window's own part takes, for what was received to stand in
  useEffect(() => {
    const [end, first] = [foot.current, foot.current?.parentElement?.children[1]];
    if (end && first) tall.current = end.getBoundingClientRect().bottom - first.getBoundingClientRect().top;
  });
  // A new address on each chain: for a new address of the wallet's own. The ones of before stay good.
  const fresh = async () => {
    setError("");
    setMaking(true);
    try {
      // The private address is the wallet's own, the same for coins and for every token. Where
      // it is shown through another chain, its deposit addresses are asked for as it changes.
      if (privately) return void (await api.newPrivateAddress());
      const made = await api.newPublicAddress();
      // Asked here, so that an address the desk gives none for is not kept
      await desk.account(at, made);
      keep(DESK_PAID_AT, { first: dollars.address, address: made });
      setPaidAt(made);
    } catch (err) {
      setError(message(err));
    } finally {
      setMaking(false);
    }
  };

  const pick = (next: Network) => {
    setChain(next);
    setError("");
    keep(RECEIVE_CHAIN, next);
  };
  const pickPrivate = (next: boolean) => {
    setToPrivate(next);
    setError("");
    keepReceivedPrivately(next);
  };
  // On Dahba dollars are paid to the wallet's own address: the one they are paid in for, or its
  // private one. On another chain, to the deposit address the desk has for that one.
  const value = chain === "dahba" ? (privately ? data.private_address : paidAt) : account ? account[chain] : "";
  const paused = info.chains.find((each) => each.chain === chain)?.paused ?? false;
  const arriving = deposits.filter((deposit) => deposit.status === "arriving");
  const said = error || (paused ? `${CHAIN_NAMES[chain]} is paused right now.` : "");
  // How far what is on its way is: the one that is least far, where there are several
  const least = arriving.reduce<Deposit | null>((least, deposit) => (least && (least.step ?? 1) <= (deposit.step ?? 1) ? least : deposit), null);
  const step = least ? Math.min(DEPOSIT_STEPS.length - 1, Math.max(1, least.step ?? 1)) : null;
  const onWay = `${units(String(arriving.reduce((total, deposit) => total + lands(deposit), 0n)), token.decimals)} USDC`;
  const came = deposits.filter((deposit) => deposit.status === "done" && watched.includes(deposit.id));

  if (came.length > 0 && arriving.length === 0) {
    // Where they were sent in: Solana is where they were paid, and the payer is somebody else
    const on = [...new Set(came.map((deposit) => deposit.chain))];
    const sum = (part: (deposit: Deposit) => bigint) => came.reduce((total, deposit) => total + part(deposit), 0n);
    // What was paid in, what the desk kept for the coins it paid out for it, and the coins that
    // came with it for the first network fees: what was sent less the fee is what came
    const [sent, fee, gift] = [sum((deposit) => BigInt(deposit.amount)), sum((deposit) => BigInt(deposit.fee ?? "0")), sum((deposit) => BigInt(deposit.coins ?? "0"))];
    return (
      <Dialog onClose={onClose}>
        <div className="form" style={{ minHeight: tall.current }}>
          <Outcome title="Received" icon="receive">
            <Sum dollar>
              {units(String(sum(lands)), token.decimals)} <span className="unit">{token.ticker}</span>
            </Sum>
            <OnChains chains={on} />
          </Outcome>
          {fee + gift > 0n && (
            <div className="lines">
              <div className="row">
                <span className="muted">Sent</span>
                <span>
                  {units(String(sent), token.decimals)} {token.ticker}
                </span>
              </div>
              <div className="row">
                <span className="muted">Deposit fee</span>
                <span>
                  {units(String(fee), token.decimals)} {token.ticker}
                </span>
              </div>
              {gift > 0n && (
                <div className="row">
                  <span className="muted">For network fees</span>
                  <span>
                    <Amount value={fromUnits(gift, 8)} price={dollars.price} />
                  </span>
                </div>
              )}
            </div>
          )}
          <div className="foot">
            <button className="btn primary wide big" onClick={onClose}>
              Done
            </button>
          </div>
        </div>
      </Dialog>
    );
  }

  return (
    <Dialog title="Receive" onClose={onClose}>
      {coins}
      <NetworkPick chains={chains} chain={chain} pick={pick} />
      <div className={`qr ${value ? "" : "waiting"}`}>{value ? <QRCodeSVG value={value} size={156} level="M" /> : <span style={{ width: 156, height: 156, display: "block" }} />}</div>
      <AddressLine value={value} />
      <div className="under-address">
        {hasPrivate && <PrivateLine on={privately} onChange={pickPrivate} about={PRIVATE_RECEIVE} spare={chain !== "dahba" && !privateIn} />}
        <NewAddress busy={making} onPress={() => void fresh()} />
      </div>
      <div className="foot" ref={foot}>
        <p className={`note ${said ? "error" : ""}`}>
          {said || (least && step !== null ? `${onWay} ${DEPOSIT_STEPS[step](CHAIN_NAMES[least.chain])}` : `Send USDC on ${CHAIN_NAMES[chain]} only.`)}
        </p>
        <Steps of={DEPOSIT_STEPS.length} at={step} />
      </div>
    </Dialog>
  );
}

/** How many seconds of hashrate the small chart holds */
const RATES_KEPT = 60;
/** What the app answers a start with while it mines */
const ALREADY_MINING = "Already mining.";
/** A figure this soon after the mining ended is a late one of it */
const LATE_FIGURES = 3000;
/** No figure for this long: mining this page did not start has ended (an app that says when it ends is not waited on this long) */
const QUIET_MEANS_ENDED = 15000;

/**
 * The hashrate of the last minute as a line, the newest at the right. It moves a step with each
 * figure the app tells, so it shows work being done; with nothing to show it is a flat line.
 */
function Spark({ values }: { values: number[] }) {
  const [width, height, top] = [240, 52, 6];
  const most = Math.max(...values, 1) * 1.15;
  const step = width / (RATES_KEPT - 1);
  const points = values.map((value, index) => [width - (values.length - 1 - index) * step, height - 1 - (value / most) * (height - 1 - top)] as const);
  const line = points.map(([x, y], index) => `${index ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`).join("");
  return (
    <svg className="spark" viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none" aria-hidden="true">
      <defs>
        <linearGradient id="spark-fill" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor="var(--gold)" stopOpacity="0.28" />
          <stop offset="1" stopColor="var(--gold)" stopOpacity="0" />
        </linearGradient>
      </defs>
      <path className="floor" d={`M0 ${height - 1}H${width}`} />
      {points.length > 1 && (
        <>
          <path className="area" d={`${line}V${height - 1}H${points[0][0].toFixed(1)}Z`} />
          <path className="line" d={line} />
        </>
      )}
    </svg>
  );
}

/** How many blocks the network aims at each second */
const BLOCKS_A_SECOND = 10;
/** How many seconds of mining, and how many blocks found in them, before the estimate goes by the blocks found */
const PACE_AFTER = 20;

/** One mining from its start: when it began, when its newest figure came, and its hashrate summed, counted and at its best */
type Run = { since: number; at: number; sum: number; count: number; best: number };

/** Coins as a figure that moves is read: two decimals that stay, 1,234.50 or 8.40M */
const moving = (coins: number) => brief(coins.toFixed(8), true);

/** A stretch of time in its two largest parts: 42s, 12m 05s, 3h 07m, 2d 4h */
function lasted(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  const two = (value: number) => String(value).padStart(2, "0");
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ${two(seconds % 60)}s`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h ${two(Math.floor((seconds % 3600) / 60))}m`;
  return `${Math.floor(seconds / 86400)}d ${Math.floor((seconds % 86400) / 3600)}h`;
}

/** How long one of something takes, in round words: 0.4 seconds, 12 seconds, 3 minutes, 5 hours, 3 days */
function takes(seconds: number): string {
  const count = (value: number, word: string) => `${value} ${word}${value === 1 ? "" : "s"}`;
  if (seconds < 9.95) return `${Math.max(0.1, seconds).toFixed(1)} seconds`;
  if (seconds < 90) return count(Math.round(seconds), "second");
  if (seconds < 5400) return count(Math.round(seconds / 60), "minute");
  if (seconds < 172800) return count(Math.round(seconds / 3600), "hour");
  return count(Math.round(seconds / 86400), "day");
}

/** What a block paid when this app last looked, and on which network: known at once at the next opening */
const REWARD = "dahba.reward";

/**
 * What one block pays on a network whose rewards are added up on the chain and paid out every
 * some thousand blocks: a wallet's reward there is many blocks' pay, of another size each time,
 * and says nothing of one block. A program that mines reads the figure off the very block it works
 * on and tells it (`MiningStats.reward`, `earning.rs` in the program). For a program that does not
 * tell yet (0.2.57 and older) it stands here: 1.79487291 coins on Mainnet until block 315,576,600,
 * about a year after such a program was last made.
 */
const PAYS_WHERE_ADDED_UP: Record<string, number> = { Mainnet: 1.79487291 };

/**
 * What one block pays while the program does not say it: before it has mined, or a program that
 * never says it (see above). What a program said when it last mined on this network is kept and
 * comes first. Then the figure above, where rewards are added up. Where every block is paid by
 * itself, the wallet's newest mining reward says it: asked when the mining figures are opened, and
 * for a wallet that has no reward yet, again with each change (`changed`) until its first one is
 * in. Null until then.
 */
function useReward(open: boolean, changed: number, network: string | undefined, said: number | null): number | null {
  const [told, setTold] = useState(() => kept<{ network: string; reward: number; said?: boolean }>(REWARD));
  useEffect(() => {
    if (said === null || !network || !(said > 0)) return;
    setTold((was) => (was && was.said && was.network === network && was.reward === said ? was : { network, reward: said, said: true }));
    keep(REWARD, { network, reward: said, said: true });
  }, [said, network]);
  const last = told && told.network === network && told.reward > 0 ? told : null;
  // Known without asking the wallet: what a program said, or the figure where rewards are added up
  const known = last?.said ? last.reward : network === undefined ? undefined : PAYS_WHERE_ADDED_UP[network];
  const reward = known !== undefined ? known : last ? last.reward : null;
  const again = reward === null ? changed : 0;
  useEffect(() => {
    if (!open || !network || known !== undefined || said !== null) return;
    let alive = true;
    api
      .transactions(["mined"], 1)
      .then((list) => {
        const newest = Number(list.rows[0]?.amount);
        if (!alive || !(newest > 0)) return;
        setTold({ network, reward: newest });
        keep(REWARD, { network, reward: newest });
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [open, again, network, known, said]);
  return reward;
}

function Mining({
  data,
  mining,
  mined,
  error,
  miner,
  stats,
  rates,
  finds,
  run,
  reward,
  price,
  mine,
  stop,
  mineWith,
}: {
  data: Overview;
  mining: Mining | null;
  mined: number;
  error: string;
  /** What mines here, the newest figures of a mining that is going on, and its hashrate second by second */
  miner: Miner | null;
  stats: MiningStats | null;
  rates: number[];
  /** How many blocks it had found at each of those seconds */
  finds: number[];
  /** The mining that is going on, or the last one */
  run: Run | null;
  /** What one block pays, and dollars for one coin: null where not known */
  reward: number | null;
  price: number | null;
  /** Takes the pick of what mines: "fastest", "processor" or a graphics card's name */
  mineWith: (how: string) => void;
  mine: (blocks: number) => void;
  stop: () => void;
}) {
  const many = 200;
  // The processor is at work, as against waiting for the chain or not mining at all
  const hashing = mining !== null && !mining.waiting;
  const [rate, rateUnit] = scaled(hashing ? (stats?.hashrate ?? 0) : 0);
  // While mining the app tells newer figures of the network than the ones it gave when asked
  const networkRate = (mining && stats ? stats.network_hashrate : null) ?? miner?.network_hashrate ?? null;
  const difficulty = (mining && stats ? stats.difficulty : null) ?? miner?.difficulty ?? null;
  // A card that was picked takes over some seconds into a mining: the mining's own figures say when
  const card = mining && stats && stats.card !== undefined ? stats.card : (miner?.card ?? null);
  const unit = ([figure, letter]: [string, string], of = "") => `${figure}${letter || of ? " " : ""}${letter}${of}`;
  // What this mining can expect: its part of the network's work, over the last minute so that the
  // figures stand still, is its part of the network's blocks
  const steady = hashing && rates.length > 0 ? rates.reduce((sum, each) => sum + each, 0) / rates.length : 0;
  // A mining that finds blocks all the time is measured by them: what it found over the last
  // minute is what it can expect. Among few miners that is not its part of the network's work:
  // a block then takes a moment to find, most of the time goes to handing it in and waiting for
  // the next, and every miner's work comes to about the network's. A mining that finds a block
  // now and then has too few to go by, and its part of the work is the better guess.
  //
  // A program that measures all of this itself says so (`earning.rs` there): the blocks a second
  // the mining can expect, the part of them the chain pays, and the coins a second that makes.
  // Then the screens show its figures and work nothing out. What follows here is for a program
  // that does not say them yet (0.2.57 and older).
  const measured = hashing && stats && stats.finds != null ? stats : null;
  const seconds = finds.length - 1;
  const lately = seconds > 0 ? finds[seconds] - finds[0] : 0;
  const pace = hashing && seconds >= PACE_AFTER && lately >= PACE_AFTER ? Math.min(BLOCKS_A_SECOND, lately / seconds) : null;
  const found = measured ? Math.min(BLOCKS_A_SECOND, measured.finds ?? 0) : pace !== null ? pace : networkRate ? Math.min(1, steady / networkRate) * BLOCKS_A_SECOND : 0;
  // The network's figure is taken over its last blocks, so right after a start it can be below this app's own
  const share = measured || pace !== null ? (found / BLOCKS_A_SECOND) * 100 : hashing && stats && networkRate ? Math.min(100, (stats.hashrate / networkRate) * 100) : 0;
  // The part of this mining's blocks that the chain pays: all of them until the program has asked
  const paidPart = mining && stats && stats.kept != null ? Math.min(1, Math.max(0, stats.kept)) : 1;
  // Coins, and what they come to in dollars where the coin has a price
  const worth = (coins: number | null) =>
    coins !== null && (
      <span className="earns">
        {price !== null && <span className="muted">{usd(coins * price)}</span>}
        <b>
          {moving(coins)} {TICKER}
        </b>
      </span>
    );
  // Until the wallet has had a reward, what a block pays is not known, and no coins are said
  const paid = (blocks: number) => (reward === null ? null : blocks * reward);
  // Never more than all miners together are paid, whatever was told
  const whole = reward === null ? Infinity : BLOCKS_A_SECOND * reward;
  const earned = (seconds: number) =>
    measured && measured.earns != null ? worth(Math.min(whole, Math.max(0, measured.earns)) * seconds) : worth(paid(found * paidPart * seconds));
  // One block is found in a moment, so what stays on screen afterwards is what tells that it was.
  // It stays through the next single block too, so that the line does not go out and come back.
  const counting = mining !== null && mining.total !== 1;
  const blocks = (count: number) => `${count.toLocaleString()} ${count === 1 ? "block" : "blocks"}`;
  // What this mining found, or the one before it
  const blocksFound = mining ? mining.done : mined;
  // On the real network the app first has to find the others and fetch the blocks it lacks. It
  // says how far that is, and it mines through the network's own node meanwhile when it can.
  const fetched = mining?.fetched ?? null;
  const left = mining?.left ?? null;
  const time =
    left === null ? "" : left < 60 ? ", less than a minute left" : left < 5400 ? `, about ${Math.ceil(left / 60)} min left` : `, about ${Math.round(left / 3600)} hours left`;
  // Under one percent no figure is told: "0%" reads as a wait that does not move
  const percent = fetched === null ? 0 : Math.floor(fetched * 100);
  const far = fetched === null ? "" : percent < 1 ? time : `: ${percent}%${time}`;
  const waiting = mining?.waiting ? (data.peers || fetched ? `Catching up with the network${far}` : "Looking for the network") : "";
  const said = error
    ? error
    : waiting
      ? waiting
      : counting
        ? mining.total
          ? `${mining.done.toLocaleString()} of ${mining.total.toLocaleString()} blocks`
          : fetched === null
            ? blocks(mining.done)
            : // With no node to fetch from yet, nothing is coming in: that is not told as getting the chain
              !data.peers && percent < 1
              ? `${blocks(mining.done)}. Looking for the network`
              : `${blocks(mining.done)}. Getting the chain${far}`
        : mined
          ? `Mined ${blocks(mined)}`
          : "";
  return (
    <div className="page">
      <h1>Mining</h1>
      <div className="card column">
        {!data.test && (
          <div className="mining-now">
            <div>
              <div className={`mining-word ${hashing ? "on" : ""}`}>
                <i />
                {hashing ? "Mining" : mining ? "Starting" : "Not mining"}
              </div>
              <div className="mining-rate">
                <b>{rate}</b> <span className="unit">{rateUnit}H/s</span>
              </div>
            </div>
            <Spark values={hashing ? rates : []} />
          </div>
        )}
        {data.test ? (
          <div className="actions two">
            <button className="btn primary" disabled={mining !== null} onClick={() => mine(many)}>
              Mine {many} blocks
            </button>
            <button className="btn" disabled={mining !== null} onClick={() => mine(1)}>
              Mine 1 block
            </button>
          </div>
        ) : (
          // The real network: mining goes on until it is stopped
          <div className="actions two">
            <button className={`btn steady ${mining ? "" : "primary"}`} onClick={() => (mining ? stop() : mine(0))}>
              {mining ? "Stop mining" : "Start mining"}
            </button>
          </div>
        )}
        {/* The bar is for what has an end: a set number of blocks, the wait for the chain, or the chain coming in while the app mines. Mining itself has none. */}
        <Bar
          active={mining !== null && (data.test || Boolean(mining.waiting) || fetched !== null)}
          progress={mining && mining.total && mining.done > 0 ? mining.done / mining.total : fetched !== null && fetched > 0 ? fetched : undefined}
        />
        <p className={`note ${error ? "error" : counting ? "" : "ok"}`}>{said}</p>
      </div>
      {!data.test && (
        <>
          <div className="card list facts">
            <div className="item">
              <span className="muted">Estimated per minute</span>
              {earned(60)}
            </div>
            <div className="item">
              <span className="muted">Estimated per hour</span>
              {earned(3600)}
            </div>
            <div className="item">
              <span className="muted">Estimated per day</span>
              {earned(86400)}
            </div>
            <div className="item">
              <span className="muted">A block about every</span>
              <b>{found > 0 && takes(1 / found)}</b>
            </div>
          </div>
          <div className="card list facts">
            <div className="item">
              <span className="muted">Time mining</span>
              <b>{lasted(run ? run.at - run.since : 0)}</b>
            </div>
            <div className="item">
              <span className="muted">Blocks found</span>
              <b>{blocksFound.toLocaleString()}</b>
            </div>
            <div className="item">
              <span className="muted">Coins mined</span>
              {worth(paid(blocksFound * paidPart))}
            </div>
            <div className="item">
              <span className="muted">Average hashrate</span>
              <b>{unit(scaled(run ? run.sum / run.count : 0), "H/s")}</b>
            </div>
            <div className="item">
              <span className="muted">Best hashrate</span>
              <b>{unit(scaled(run?.best ?? 0), "H/s")}</b>
            </div>
          </div>
          <div className="card list facts">
            {miner && miner.cards?.length > 0 && (
              <div className="item">
                <span className="muted">Mine with</span>
                <select className="pick" aria-label="Mine with" value={miner.with} onChange={(event) => mineWith(event.target.value)}>
                  <option value="fastest">Fastest</option>
                  <option value="processor">Processor</option>
                  {miner.cards.map((name) => (
                    <option key={name} value={name}>
                      {name}
                    </option>
                  ))}
                </select>
              </div>
            )}
            {card ? (
              <div className="item">
                <span className="muted">Graphics card</span>
                <b>{card}</b>
              </div>
            ) : (
              <>
                {miner?.processor !== "" && (
                  <div className="item">
                    <span className="muted">Processor</span>
                    <b>{miner?.processor}</b>
                  </div>
                )}
                <div className="item">
                  <span className="muted">Threads</span>
                  <b>{miner && `${miner.threads} of ${miner.of_threads}`}</b>
                </div>
              </>
            )}
            <div className="item">
              <span className="muted">Algorithm</span>
              <b>{miner?.algorithm}</b>
            </div>
            <div className="item">
              <span className="muted">Block reward</span>
              <b>{reward !== null && `${pretty(String(reward))} ${TICKER}`}</b>
            </div>
            <div className="item">
              <span className="muted">Network hashrate</span>
              <b>{networkRate !== null && unit(scaled(networkRate), "H/s")}</b>
            </div>
            <div className="item">
              <span className="muted">Your share</span>
              <b>{share > 0 && share < 0.01 ? "Under 0.01%" : `${share >= 99.95 || share === 0 ? share.toFixed(0) : share >= 9.995 ? share.toFixed(1) : share.toFixed(2)}%`}</b>
            </div>
            <div className="item">
              <span className="muted">Difficulty</span>
              <b>{difficulty !== null && unit(scaled(difficulty))}</b>
            </div>
          </div>
        </>
      )}
    </div>
  );
}

/** What the desktop app knows about a newer version of itself, and the presses that act on it */
type Update = {
  status: UpdateStatus | null;
  /** How much of the newer version has arrived, from 0 to 1, when the server said how large it is */
  progress?: number;
  installing: boolean;
  checking: boolean;
  /** What the last press came to, when there is something to say */
  said: string;
  failed: boolean;
  check: () => void;
  /** Asks like `check`, and says nothing when there is nothing newer */
  look: () => void;
  install: () => void;
  setAutomatic: (on: boolean) => void;
};

/** When a key or a button was last pressed in this window (`useTouches`) */
let lastTouch = 0;
/** How long nothing must have been pressed before the window counts as at rest */
const RESTS_AFTER = 3_000;
/**
 * Whether the window's page can be loaded anew this moment without taking anything from whoever
 * is at it: the wallet's own places are on screen (not the steps of making a wallet, nor the
 * password), no window is open over them, no button is at work, no seed phrase is shown, no box
 * is being typed into, and nothing was pressed in the last seconds. A window that a test drives by
 * a script (`e2e/wallet.js`) is never at rest: the script is at it.
 */
function atRest(): boolean {
  const typing = document.activeElement;
  return (
    (window as { dahbaDriven?: boolean }).dahbaDriven !== true &&
    Date.now() - lastTouch >= RESTS_AFTER &&
    document.querySelector(".nav.active") !== null &&
    document.querySelector("dialog[open], .btn.working, [data-holds]") === null &&
    // A payment that is being made behind a closed window is told of on this page alone
    !makingAny() &&
    !((typing instanceof HTMLInputElement || typing instanceof HTMLTextAreaElement) && typing.value !== "")
  );
}
/** How often an open window asks whether there is something newer. The program asks by itself every five minutes */
const UPDATE_ASKS_EVERY = 60_000;
/** How soon the window tries again after newer screens could not be shown, twice as long each time, an hour at most */
const TAKES_AGAIN_AFTER = 60_000;
/**
 * When this window last took newer screens by itself, kept over the reload they come with. It
 * takes the next ones no sooner than `TAKES_AGAIN_AFTER` later, whatever the program says is on
 * offer: a page is never loaded anew over and over.
 */
const TOOK_AT = "dahba.took-screens";
function tookLately(): boolean {
  try {
    return Date.now() - Number(sessionStorage.getItem(TOOK_AT) ?? 0) < TAKES_AGAIN_AFTER;
  } catch {
    return false;
  }
}

/**
 * Tells the desktop app when a key or a button is pressed in its window, whatever the window shows.
 * The app takes an update by itself when nobody is at the window.
 */
function useTouches() {
  // At most once in ten seconds, however much is typed
  useEffect(() => {
    if (__WEB__) return;
    let told = 0;
    const touched = () => {
      lastTouch = Date.now();
      if (Date.now() - told < 10_000) return;
      told = Date.now();
      // A program from before it took updates by itself has no ear for this
      api.touched().catch(() => undefined);
    };
    const kinds = ["pointerdown", "keydown", "wheel"] as const;
    for (const kind of kinds) window.addEventListener(kind, touched, { capture: true, passive: true });
    return () => {
      for (const kind of kinds) window.removeEventListener(kind, touched, { capture: true });
    };
  }, []);
}

function useUpdate(): Update {
  const [status, setStatus] = useState<UpdateStatus | null>(null);
  const [progress, setProgress] = useState<number | undefined>(undefined);
  const [installing, setInstalling] = useState(false);
  const [checking, setChecking] = useState(false);
  const [said, setSaid] = useState("");
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    // A browser always has the newest page
    if (__WEB__) return;
    let alive = true;
    const refresh = () =>
      void api
        .updateStatus()
        .then((now) => alive && setStatus(now))
        .catch(() => undefined);
    refresh();
    const stops = [
      listen("update-changed", refresh),
      listen<UpdateProgress>("update-progress", ({ payload }) => setProgress(payload.total ? payload.done / payload.total : undefined)),
    ];
    void Promise.all(stops).then(refresh);
    return () => {
      alive = false;
      for (const stop of stops) void stop.then((off) => off());
    };
  }, []);

  // An open window asks every minute, so that what was published is in it a minute later and not
  // five. Only where the app updates by itself: with that switch off, it asks at a press.
  const automatic = status?.automatic === true;
  useEffect(() => {
    if (__WEB__ || !automatic) return;
    const timer = setInterval(() => void api.checkForUpdate().then(setStatus).catch(() => undefined), UPDATE_ASKS_EVERY);
    return () => clearInterval(timer);
  }, [automatic]);

  // Newer screens for this version are shown as soon as the window is at rest (`atRest`), not
  // after minutes with nobody at it: they come without a restart, the wallet stays open, a mining
  // goes on and the place is kept. A whole new version starts the app again: that one stays with
  // the program's own moment, or the press.
  const small = automatic && status?.small === true && !status.available && !status.installing;
  useEffect(() => {
    if (__WEB__ || !small) return;
    let taking = false;
    let failures = 0;
    let notBefore = 0;
    const timer = setInterval(() => {
      if (taking || Date.now() < notBefore || tookLately() || !atRest()) return;
      taking = true;
      try {
        sessionStorage.setItem(TOOK_AT, String(Date.now()));
      } catch {
        // A window that may keep nothing still has the wait after a failure
      }
      // When it works the page is loaded anew and this never comes back
      api
        .installUpdate()
        .catch(() => {
          failures += 1;
          notBefore = Date.now() + Math.min(TAKES_AGAIN_AFTER * 2 ** (failures - 1), 3_600_000);
        })
        .finally(() => {
          taking = false;
        });
    }, 1_000);
    return () => clearInterval(timer);
  }, [small]);

  const fail = (err: unknown) => {
    setSaid(message(err));
    setFailed(true);
  };
  const check = () => {
    setChecking(true);
    setSaid("");
    setFailed(false);
    api
      .checkForUpdate()
      .then((now) => {
        setStatus(now);
        if (!now.available && !now.small) setSaid("This is the newest version");
      })
      .catch(fail)
      .finally(() => setChecking(false));
  };
  const look = () =>
    void api
      .checkForUpdate()
      .then(setStatus)
      .catch(() => undefined);
  const install = () => {
    setInstalling(true);
    setProgress(undefined);
    setSaid("");
    setFailed(false);
    // When it works the app closes and the new one opens, so this only ever comes back with a failure
    api
      .installUpdate()
      .catch(fail)
      .finally(() => setInstalling(false));
  };
  const setAutomatic = (on: boolean) => {
    setStatus((now) => now && { ...now, automatic: on });
    api.setCheckUpdates(on).catch(() => setStatus((now) => now && { ...now, automatic: !on }));
  };
  // Also one the app takes by itself shows as under way
  return { status, progress, installing: installing || status?.installing === true, checking, said, failed, check, look, install, setAutomatic };
}

function Settings({ data, hasPassword, extras, update, syncing, onLock }: { data: Overview; hasPassword: boolean; extras: Extras; update: Update; syncing: boolean; onLock?: () => void }) {
  const [password, setPassword] = useState("");
  const [phrase, setPhrase] = useState("");
  const [error, setError] = useState("");
  const [missed, setMissed] = useState(0);
  const [miningKey, setMiningKey] = useState("");
  const [miningKeyError, setMiningKeyError] = useState("");
  // Whether the computer opens the app at sign-in; null where the app does not offer that
  const [opens, setOpens] = useState<boolean | null>(null);
  const [opensError, setOpensError] = useState("");
  useEffect(() => {
    if (!__WEB__) api.opensWithComputer().then(setOpens, () => {});
  }, []);
  const switchOpens = (on: boolean) => {
    setOpensError("");
    setOpens(on);
    api.setOpensWithComputer(on).catch((err) => {
      setOpens(!on);
      setOpensError(String(err));
    });
  };
  // Whoever opens Settings for an update finds it there: the app asks at once, as it does by
  // itself now and then, unless that is switched off
  const asks = !__WEB__ && update.status?.automatic === true;
  useEffect(() => {
    if (asks) update.look();
  }, [asks]);
  // The switch moves on the press; it goes back if the wallet could not take the change
  const [auto, setAuto] = useState(data.auto_combine);
  useEffect(() => setAuto(data.auto_combine), [data.auto_combine]);
  const [combining, setCombining] = useState(false);
  const [combineError, setCombineError] = useState("");
  // The switch goes back if the wallet could not go to the other network
  const [testNetwork, setTestNetwork] = useState(data.test_network === true);
  useEffect(() => setTestNetwork(data.test_network === true), [data.test_network]);
  const [networkError, setNetworkError] = useState("");
  // Whether the app tells Dahba what failed in it (see `diagnostics.ts`). Kept on this computer or in this browser.
  const [shares, setShares] = useState(sharing);
  const switchShares = (on: boolean) => {
    setSharing(on);
    setShares(on);
  };

  const switchNetwork = (on: boolean) => {
    setTestNetwork(on);
    setNetworkError("");
    api.setTestNetwork(on).catch((err) => {
      setTestNetwork(!on);
      setNetworkError(message(err));
    });
  };

  const showMiningKey = () => {
    setMiningKeyError("");
    api
      .miningKey()
      .then(setMiningKey)
      .catch((err) => setMiningKeyError(message(err)));
  };

  const reveal = async () => {
    if (hasPassword && !password) return setMissed((count) => count + 1);
    setError("");
    try {
      setPhrase(await api.seedPhrase(password));
      setPassword("");
      setMissed(0);
    } catch (err) {
      setError(message(err));
    }
  };

  const switchAuto = (on: boolean) => {
    setAuto(on);
    setCombineError("");
    api.setAutoCombine(on).catch((err) => {
      setAuto(!on);
      setCombineError(message(err));
    });
  };

  const combine = () => {
    setCombining(true);
    setCombineError("");
    api
      .combine()
      .catch((err) => setCombineError(message(err)))
      .finally(() => setCombining(false));
  };

  return (
    <div className="page">
      <h1>Settings</h1>
      <div className="card list">
        <div className="item">
          <div>
            <div className="name">Seed phrase</div>
            <div className="note error">{error}</div>
          </div>
          {phrase ? (
            <div className="row">
              <CopyButton text={phrase} className="copy-words" />
              <button className="btn" onClick={() => setPhrase("")}>
                Hide
              </button>
            </div>
          ) : (
            <form
              className="row"
              onSubmit={(event) => {
                event.preventDefault();
                void reveal();
              }}
            >
              {hasPassword && <PasswordInput value={password} onChange={setPassword} placeholder="Password" className={missedClass(!password, missed)} />}
              <button className="btn">Show</button>
            </form>
          )}
        </div>
        {phrase && (
          <div className="item open" data-holds="">
            <Words phrase={phrase} />
          </div>
        )}
        {extras.miningKey !== false && (
          <div className="item">
            <div>
              <Name info="Paste this key into a miner and the coins it mines come to this wallet. The key can see what this wallet receives. It cannot spend.">Mining key</Name>
              <div className="note error">{miningKeyError}</div>
            </div>
            {miningKey ? (
              <div className="row">
                <Copy text={miningKey} className="mono">
                  {shorten(miningKey, 16, 10)}
                </Copy>
                <button className="btn" onClick={() => setMiningKey("")}>
                  Hide
                </button>
              </div>
            ) : (
              <button className="btn" onClick={showMiningKey}>
                Show
              </button>
            )}
          </div>
        )}
        <div className="item switched">
          <div>
            <Name
              info={`Each mined block arrives as its own piece, and one payment can use up to ${data.pieces_per_payment} pieces. When this is on, the wallet combines pieces in the background, so a large amount can go out in one payment. Each combining pays a network fee.`}
            >
              Combine mined coins automatically
            </Name>
            <div className="note error">{combineError}</div>
          </div>
          <Toggle on={auto} onChange={switchAuto} label="Combine mined coins automatically" />
        </div>
        {!auto && (
          <div className="item">
            <div>
              <div className="name">Mined coins</div>
              <div className="note">{data.private_pieces.toLocaleString()} pieces</div>
            </div>
            <Button className="btn" busy={combining} disabled={data.private_pieces < 2} onClick={combine}>
              Combine {Math.min(data.private_pieces, data.pieces_per_payment)}
            </Button>
          </div>
        )}
        {!__WEB__ && update.status && (
          <>
            <div className="item">
              <div>
                <div className="name">Updates</div>
                <div className={`note ${update.failed ? "error" : ""}`}>
                  {update.said ||
                    (update.status.available
                      ? `Dahba ${update.status.available} is ${update.status.needed ? "needed to keep going" : "ready"}`
                      : update.status.small
                        ? "A small update is ready"
                        : "")}
                </div>
              </div>
              {update.status.available || update.status.small ? (
                <button className="btn" disabled={update.installing} onClick={update.install}>
                  Update now
                </button>
              ) : (
                <button className="btn" disabled={update.checking} onClick={update.check}>
                  Check
                </button>
              )}
            </div>
            <div className="item switched">
              <div>
                <div className="name">Update automatically</div>
              </div>
              <Toggle on={update.status.automatic} onChange={update.setAutomatic} label="Update automatically" />
            </div>
          </>
        )}
        {opens !== null && (
          <div className="item switched">
            <div>
              <Name info="Dahba opens when you sign in to this computer. Mining that was going on starts again by itself.">Open when the computer starts</Name>
              <div className="note error">{opensError}</div>
            </div>
            <Toggle on={opens} onChange={switchOpens} label="Open when the computer starts" />
          </div>
        )}
        {data.test_network !== undefined && (
          <div className="item switched">
            <div>
              <Name
                info={`A copy of Dahba for trying things out. Its coins are worth nothing, and it is started over now and then. Your wallet is the same on both networks, with a balance of its own on each.${__WEB__ ? " The wallet starts again when you switch." : ""}`}
              >
                Testnet
              </Name>
              <div className="note error">{networkError}</div>
            </div>
            <Toggle on={testNetwork} onChange={switchNetwork} label="Testnet" />
          </div>
        )}
        <div className="item switched">
          <div>
            <Name info="Tells Dahba what was done in the app and whether it worked, with the app's version, your system, language and country, so that problems can be found and fixed. A payment between public addresses is told as the chain shows it. Never your seed phrase, your password or your balance, and never the amount or the receiver of a private payment. If you ask for help, give your support code.">
              Share diagnostics
            </Name>
            {shares && (
              <div className="note">
                Support code <span className="support-code">{shownCode()}</span>
              </div>
            )}
          </div>
          <Toggle on={shares} onChange={switchShares} label="Share diagnostics" />
        </div>
        {extras.settings}
        {/* Locking is here and not among the places: a button there was pressed by mistake */}
        {onLock && (
          <div className="item">
            <div className="name">Lock wallet</div>
            <button type="button" className="btn" onClick={onLock}>
              Lock
            </button>
          </div>
        )}
      </div>
      {/* The node is the desktop app's; a browser has none to tell of */}
      {!__WEB__ && (
        <div className="card list facts">
          <div className="item">
            <span className="muted">Network</span>
            <b>{data.network}</b>
          </div>
          <div className="item">
            <span className="muted">Blocks</span>
            <b>{data.blocks.toLocaleString()}</b>
          </div>
          <div className="item">
            <span className="muted">Connected nodes</span>
            <b>{data.peers}</b>
          </div>
          <div className="item">
            <span className="muted">Wallet</span>
            <b>{syncing ? "Syncing" : "Up to date"}</b>
          </div>
        </div>
      )}
      <p className="muted">Dahba {__APP_VERSION__}</p>
    </div>
  );
}

function Wallet({ onLock, hasPassword, extras }: { onLock: () => void; hasPassword: boolean; extras: Extras }) {
  const [view, setView] = usePlace();
  // A place opens at its top, however far the one before it was scrolled
  const content = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    if (content.current) content.current.scrollTop = 0;
  }, [view]);
  const [action, setAction] = useState<Action | null>(null);
  // The balances as the wallet has read them off the chain
  const [real, setData] = useState<Overview | null>(() => first?.overview ?? null);
  const [tokens, setTokens] = useState<Tokens | null>(() => first?.tokens ?? null);
  // Read at the password screen for this opening alone: a later one asks for itself
  useEffect(() => void (first = null), []);
  const chain = useDollars(real?.network, real?.up_to_date ?? false, tokens);
  // A swap that went out shows at once, until the wallet has read it off the chain
  const [ahead, setAhead] = useState<Ahead | null>(null);
  const heldNow = chain?.settled ? chain.token.held : null;
  const held = useRef(heldNow);
  held.current = heldNow;
  const leads = ahead !== null && heldNow === ahead.heldBefore;
  // However long a block takes to take it, the swap stays on screen: a slow network must not show
  // the figures of before again. Only a swap that was not sent after all goes, found as a payment
  // is (`useNotSent`): in no block a good while after it went out, and twice in a row not held
  // by the node any more. Nothing was traded then, and the chain's figures are the true ones.
  const [aheadIsOld, setAheadIsOld] = useState(false);
  useEffect(() => {
    setAheadIsOld(false);
    if (!ahead) return;
    // The chain's figures have it: the dollars held say so
    if (!leads) return setAhead(null);
    const timer = setTimeout(() => setAheadIsOld(true), Math.max(0, ahead.time + ASKED_AFTER - Date.now()));
    return () => clearTimeout(timer);
  }, [ahead, leads]);
  const readUp = real?.up_to_date ?? false;
  useEffect(() => {
    if (!ahead || !aheadIsOld || !readUp) return;
    let [alive, misses] = [true, 0];
    const ask = () =>
      void api
        .waits(ahead.ids)
        .then((waiting) => {
          if (!alive) return;
          misses = waiting.length > 0 ? 0 : misses + 1;
          if (misses >= 2) setAhead(null);
        })
        .catch(() => undefined);
    ask();
    const timer = setInterval(ask, ASKS_EVERY);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [ahead, aheadIsOld, readUp]);
  const swapped = (traded: Traded, cost: SwapQuote) => {
    const [before, decimals] = [held.current, chain?.token.decimals];
    if (before === null || decimals === undefined) return;
    setAhead((was) => aheadOf(traded, cost, decimals, before, was));
  };
  const data = real && ahead && leads ? coinsAhead(real, ahead) : real;
  const dollars = chain && ahead && leads ? dollarsAhead(chain, ahead) : chain;
  const [now, setNow] = useState(Date.now());
  // Mining goes on while other screens are looked at, so what is known about it is kept here
  const [mining, setMining] = useState<Mining | null>(null);
  const [miningError, setMiningError] = useState("");
  // How many blocks the last mining found, said until the next one starts
  const [mined, setMined] = useState(0);
  // What mines here; while mining, the figures the app tells once a second, and its hashrate over the last minute
  const [miner, setMiner] = useState<Miner | null>(null);
  const [stats, setStats] = useState<MiningStats | null>(null);
  const [rates, setRates] = useState<number[]>([]);
  // How many blocks the mining had found at each of those seconds, and one more: what it found between them is its pace
  const [finds, setFinds] = useState<number[]>([]);
  const foundNow = useRef(0);
  const [run, setRun] = useState<Run | null>(null);
  // A figure that arrives after the mining ended belongs to nothing
  const hashing = useRef(false);
  // Mining that goes on in the app without this page having started it: the page is loaded anew
  // under it when newer screens arrive. Its end has no answer here, so the app's word for it is
  // waited for, and from an app that has no such word yet, its figures staying away.
  const taken = useRef(false);
  const quiet = useRef<ReturnType<typeof setTimeout>>(undefined);
  const endedAt = useRef(0);
  const ended = () => {
    clearTimeout(quiet.current);
    taken.current = false;
    hashing.current = false;
    endedAt.current = Date.now();
    setMining(null);
  };
  const takeOn = () => {
    if (hashing.current) return;
    taken.current = true;
    hashing.current = true;
    setMiningError("");
    setStats(null);
    setRates([]);
    setFinds([]);
    foundNow.current = 0;
    setRun(null);
    setMining((now) => now ?? { done: 0, total: 0 });
  };
  // Figures come once a second while the app mines
  const endsIfQuiet = (ms: number) => {
    clearTimeout(quiet.current);
    if (taken.current) quiet.current = setTimeout(ended, ms);
  };
  // The wallet is a step behind for a moment with every new block; only falling behind for longer is said
  const syncing = useLasting(data !== null && !data.up_to_date, 1500);
  const reading = useReading(data, syncing);
  // How far a wallet that reads the chain is, and about how long the rest takes
  const part = syncing && data?.read_part != null && data.read_part < 1 ? data.read_part : null;
  const left = useLeft(syncing ? data?.read_part : null);
  useNotSent(data);
  const update = useUpdate();
  const history = useHistory();
  // What a block pays: a program that mines reads it off the block it works on and says it
  const rewardSaid = (mining ? stats?.reward : null) ?? miner?.reward ?? null;
  const rewardUnsaid = useReward(!__WEB__ && view === "mining", now, data?.network, rewardSaid);
  const reward = rewardSaid ?? rewardUnsaid;
  // Which coin the Send and Receive windows are about: the wallet's own, until dollars are picked
  const [dollar, setDollar] = useState(false);

  // The backend says when something changed; nothing is asked on a timer, except again after a failure
  useEffect(() => {
    let alive = true;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const refresh = () => {
      clearTimeout(retry);
      // The balances, the tokens and the list of transactions are read together and change on
      // screen together. An app from before tokens has no answer for them: it has no dollars.
      const told = api.tokens().catch(() => null);
      Promise.all([api.overview(), history.read(), told])
        .then(([overview, putList, tokens]) => {
          if (!alive) return;
          onWayOn(overview.network);
          walletSays(overview);
          setData(overview);
          // What was read last stays where one reading fails
          if (tokens) setTokens(tokens);
          setNow(Date.now());
          putList();
        })
        .catch(() => {
          if (alive) retry = setTimeout(refresh, 1000);
        });
    };
    refresh();
    const stops = [
      listen("wallet-changed", refresh),
      listen<Mining>("mining-progress", (event) => {
        foundNow.current = event.payload.done;
        setMining((now) => now && event.payload);
      }),
      listen<number | null>("mining-ended", (event) => {
        if (!taken.current) return;
        if (event.payload !== null) setMined(event.payload);
        ended();
      }),
      listen<MiningStats>("mining-stats", (event) => {
        // Right after an end it is a late figure; any later, the app is mining
        if (!hashing.current && Date.now() - endedAt.current < LATE_FIGURES) return;
        takeOn();
        endsIfQuiet(QUIET_MEANS_ENDED);
        setStats(event.payload);
        setRates((now) => [...now, event.payload.hashrate].slice(-RATES_KEPT));
        setFinds((now) => [...now, foundNow.current].slice(-(RATES_KEPT + 1)));
        setRun((was) => {
          const [at, rate] = [Date.now(), event.payload.hashrate];
          return was ? { since: was.since, at, sum: was.sum + rate, count: was.count + 1, best: Math.max(was.best, rate) } : { since: at, at, sum: rate, count: 1, best: rate };
        });
      }),
    ];
    // A change told before the listening began would be missed, so ask once more when it has
    void Promise.all(stops).then(refresh);
    return () => {
      alive = false;
      clearTimeout(retry);
      clearTimeout(quiet.current);
      for (const stop of stops) void stop.then((off) => off());
    };
  }, []);

  const mine = (blocks: number) => {
    setMiningError("");
    setMining({ done: 0, total: blocks });
    setStats(null);
    setRates([]);
    setFinds([]);
    foundNow.current = 0;
    setRun(null);
    hashing.current = true;
    api
      .mine(blocks)
      .then((found) => {
        setMined(found);
        ended();
      })
      .catch((err) => {
        ended();
        // The app mines already, and this page did not know: now it does
        if (message(err) === ALREADY_MINING) {
          takeOn();
          endsIfQuiet(QUIET_MEANS_ENDED);
        } else setMiningError(message(err));
      });
  };
  // The pick shows at the press; what the app then says it mines with is what stays
  const mineWith = (how: string) => {
    setMiner((was) => was && { ...was, with: how });
    const asked = () =>
      api
        .miner()
        .then(setMiner)
        .catch(() => undefined);
    api.setMineWith(how).then(asked, asked);
  };
  // The node and the mining are the desktop app's. What mines is asked at the start, and again each
  // time the place with its figures is opened, since the network's figures move.
  useEffect(() => {
    if (__WEB__ || (view !== "mining" && miner !== null)) return;
    let alive = true;
    api
      .miner()
      .then((told) => {
        if (!alive) return;
        setMiner(told);
        if (told.mining) {
          takeOn();
          endsIfQuiet(QUIET_MEANS_ENDED);
        }
        // The app started again for a newer version of itself while it mined: it mines on
        else if (told.resumes && !hashing.current) mine(0);
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
    // Only a change of place asks again
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view]);
  const stopMining = () =>
    void api
      .stopMining()
      .then(() => endsIfQuiet(LATE_FIGURES))
      .catch(() => undefined);

  const places: [View, string][] = [
    ["home", "Home"],
    ["transactions", "Transactions"],
    ["mining", "Mining"],
    ["settings", "Settings"],
  ];
  // The node and the mining are the desktop app's; a browser has neither
  const nav = places.filter(([id]) => !(__WEB__ && id === "mining"));
  const close = () => {
    setAction(null);
    setDollar(false);
  };
  // A window is about dollars only once the wallet has said what it holds
  const paying = dollars && dollars.settled ? dollars : null;
  // Send, Move and Receive keep the shape they opened with. What the wallet holds of dollars can
  // come a moment after a window was opened (right after the app starts): taken on then, it would
  // add the coin pick's row to the open window and make it taller under the hand. A window that
  // opened without dollars has none until it is opened again; one that opened with them keeps the
  // last that were known. Swap goes by what is known now: it says so itself while that is nothing.
  const openedWith = useRef<{ action: Action; dollars: boolean } | null>(null);
  const lastPaying = useRef(paying);
  if (paying) lastPaying.current = paying;
  if (!action) openedWith.current = null;
  else if (openedWith.current?.action !== action) openedWith.current = { action, dollars: paying !== null };
  const shown = !action ? paying : openedWith.current?.dollars ? (paying ?? lastPaying.current) : null;
  const coins = shown ? <CoinPick dollar={dollar} pick={setDollar} ticker={shown.token.ticker} /> : undefined;
  // Whether the window that is open pays either coin: Send does, and Move where dollars have a private part
  const pays = action === "send" || (action === "move" && shown?.token.private !== undefined);
  // A page of the web wallet that is left while a payment is being made never makes it: the browser
  // asks first. The extension makes it in its own hidden page, which stays (its pages name their
  // `surface`), and the desktop app in its program.
  useEffect(() => {
    if (!__WEB__ || document.documentElement.dataset.surface) return;
    const ask = (event: BeforeUnloadEvent) => {
      if (makingAny()) event.preventDefault();
    };
    window.addEventListener("beforeunload", ask);
    return () => window.removeEventListener("beforeunload", ask);
  }, []);

  return (
    <div className="shell">
      <aside className="sidebar">
        {/* The mark and the name take the wallet home from any place */}
        <button className="brand" aria-label="Home" onClick={() => setView("home")}>
          <img src={logo} alt="" />
          <img className="wordmark" src={wordmark} alt="" />
        </button>
        {extras.tools && <div className="tools">{extras.tools}</div>}
        {nav.map(([id, label]) => (
          <button key={id} className={`nav ${view === id ? "active" : ""}`} onClick={() => setView(id)}>
            <Icon name={id} />
            {label}
          </button>
        ))}
        <div className="spacer" />
        {(update.status?.available || update.status?.small) && (
          <>
            <button className={`nav update ${update.status?.needed && !update.installing ? "needed" : ""}`} disabled={update.installing} onClick={update.install}>
              <Icon name="update" />
              {update.installing ? "Updating" : update.status?.needed ? "Update to keep going" : "Update now"}
            </button>
            <Bar active={update.installing} progress={update.progress} />
            {update.failed && <div className="note error">{update.said}</div>}
          </>
        )}
        {data ? (
          <NetworkLine data={data}>
            <span className={`dot ${syncing ? "busy" : ""}`} />
            {/* A wallet that follows the chain is connected, and says the network's name: it shows
                what it holds, pays and is paid. The mined coins of long ago that it still counts
                behind the screens (`checking_part`) come into the balance as they are found, and
                are no reason to say "Syncing": that count can take a wallet that mined for days
                an hour, and nothing waits for it. */}
            {syncing ? (
              <span>
                Syncing
                {data.test_network && <span className="wide"> testnet</span>}
                {part !== null && ` ${Math.floor(part * 100)}%`}
                {left !== null && <span className="left">, {about(left)}</span>}
              </span>
            ) : (
              data.network
            )}
          </NetworkLine>
        ) : (
          <div className="status" />
        )}
        <div className="version">Dahba {__APP_VERSION__}</div>
      </aside>
      <main className="content" ref={content}>
        {!data ? (
          // Before the wallet has answered, Home stands with bars where its figures will be
          view === "home" && <Home data={NOTHING_YET} act={setAction} reading dollars={dollars} />
        ) : view === "home" ? (
          <Home data={data} act={setAction} reading={reading} dollars={dollars} />
        ) : view === "transactions" ? (
          <div className="page">
            <div className="title-row">
              <h1>Transactions</h1>
              <KindPicks hidden={history.hidden} show={history.show} />
            </div>
            <div className="card table">
              <TransactionList history={history} landed={data.activity} now={now} explore={onExplorer(data)} reading={reading} />
            </div>
          </div>
        ) : view === "mining" ? (
          <Mining
            data={data}
            mining={mining}
            mined={mined}
            error={miningError}
            miner={miner}
            stats={stats}
            rates={rates}
            finds={finds}
            run={run}
            reward={reward}
            price={dollars?.price ?? null}
            mineWith={mineWith}
            mine={mine}
            stop={stopMining}
          />
        ) : (
          <Settings
            data={data}
            hasPassword={hasPassword}
            extras={extras}
            update={update}
            syncing={syncing}
            // The wallet that is opened again opens at Home, not at the row that locked it
            onLock={
              hasPassword && extras.lock !== false
                ? () => {
                    setView("home");
                    onLock();
                  }
                : undefined
            }
          />
        )}
      </main>
      {data && action === "receive" && (shown && dollar ? <ReceiveDollars data={data} dollars={shown} coins={coins} onClose={close} /> : <Receive data={data} coins={coins} onClose={close} />)}
      {/* Send and Move are one size whichever coin is picked: each coin's window holds the other's form unseen */}
      {data && shown && pays && dollar && (
        <PayDollars
          key={action}
          data={data}
          dollars={shown}
          coins={coins}
          own={action === "move"}
          beside={<Pay sizer data={data} own={action === "move"} coins={coins} worth={dollars?.price ?? null} onClose={close} />}
          onClose={close}
        />
      )}
      {data && (action === "move" || action === "send") && !(shown && pays && dollar) && (
        <Pay
          key={action}
          data={data}
          own={action === "move"}
          coins={pays ? coins : undefined}
          worth={dollars?.price ?? null}
          beside={pays && shown ? <PayDollars sizer data={data} dollars={shown} coins={coins} own={action === "move"} onClose={close} /> : undefined}
          onClose={close}
        />
      )}
      {data && paying && action === "swap" && <Swap data={data} dollars={paying} onSwapped={swapped} onClose={close} />}
      {/* Pressed while the wallet still reads the chain: it says so, and nothing is traded on figures it does not have */}
      {data && dollars && !paying && action === "swap" && (
        <Dialog title="Swap" onClose={close}>
          <div className="form">
            <p className="note">Your wallet is still reading the chain. Swap opens when it is up to date.</p>
            <Bar active />
            <button className="btn primary wide big" onClick={close}>
              Done
            </button>
          </div>
        </Dialog>
      )}
    </div>
  );
}

/**
 * Whether a scrollbar takes room from what it scrolls, as on Windows. On a Mac and on a phone it
 * lies over the page.
 */
function barsTakeRoom() {
  const probe = document.createElement("div");
  probe.style.cssText = "position:absolute;top:-99px;width:50px;height:50px;overflow:scroll";
  document.body.append(probe);
  const takes = probe.offsetWidth > probe.clientWidth;
  probe.remove();
  return takes;
}

/** Which screen the wallet was on, for a shell that draws it while the wallet starts */
const WAS = "dahba.was";
/** The end of the address that opens a locked wallet at the steps under "Forgot password?" */
const FORGOT = "#forgot";

function was(): "locked" | "open" | null {
  try {
    const kept = localStorage.getItem(WAS);
    return kept === "locked" || kept === "open" ? kept : null;
  } catch {
    return null;
  }
}

export function App(extras: Extras) {
  const [state, setState] = useState<"loading" | "welcome" | "locked" | "open">("loading");
  useTouches();
  // While the wallet starts, the screen it was last on stands already: its questions wait for the
  // wallet, and a wallet that turns out to be locked meanwhile shows the password box instead
  const [before] = useState(() => (extras.startsWhereItWas ? was() : null));
  const shown = state === "loading" ? before : state;
  useEffect(() => {
    if (state === "loading") return;
    try {
      if (state === "welcome") localStorage.removeItem(WAS);
      else localStorage.setItem(WAS, state);
    } catch {
      // The next start then shows the wallet's mark until it knows
    }
  }, [state]);
  const [hasPassword, setHasPassword] = useState(true);
  // Whether a wallet can take the place of a locked one. Yes until the program says otherwise (one
  // before 0.2.25 cannot), so that "Forgot password?" stands with the password box from the first
  // moment and does not arrive after it, when the wallet's engine has started.
  const [replaces, setReplaces] = useState(true);
  // The steps under "Forgot password?". The address says so too, for a screen that sends another there.
  const [forgot, setForgot] = useState(() => location.hash === FORGOT);
  useEffect(() => {
    const heard = () => location.hash === FORGOT && setForgot(true);
    addEventListener("hashchange", heard);
    return () => removeEventListener("hashchange", heard);
  }, []);
  const remembered = useCallback(() => {
    setForgot(false);
    if (location.hash === FORGOT) history.replaceState(null, "", location.pathname + location.search);
  }, []);
  // A wallet that is open, or none at all, has no password to have forgotten
  useEffect(() => {
    if (state === "open" || state === "welcome") remembered();
  }, [state, remembered]);
  const forgetting = shown === "locked" && forgot && replaces;

  // Told to the style sheet, which then keeps the bar's room on every page (`html.bars`)
  useLayoutEffect(() => {
    document.documentElement.classList.toggle("bars", barsTakeRoom());
  }, []);

  const check = useCallback(() => {
    api
      .status()
      .then((status) => {
        setHasPassword(status.has_password);
        setReplaces(status.replaces === true);
        setState(status.unlocked ? "open" : status.has_wallet ? "locked" : "welcome");
      })
      .catch(() => setTimeout(check, 500));
  }, []);

  useEffect(check, [check]);

  // The desktop app is told once its first screen is up: screens it took as an update and that
  // never get this far are dropped for the ones it was built with
  const up = state !== "loading";
  useEffect(() => {
    if (!__WEB__ && up) void api.screensReady().catch(() => undefined);
  }, [up]);

  // Where several screens show one wallet (the extension's popup, side panel and tab), one of them
  // or the clock may lock or open it under the others. They are told, and look again.
  useEffect(() => {
    const stop = listen("status-changed", check);
    return () => void stop.then((off) => off());
  }, [check]);

  const lock = () => void api.lock().then(check);

  return (
    <>
      <div className="titlebar" data-tauri-drag-region />
      {state === "welcome" && <Welcome onDone={check} />}
      {shown === "locked" && !forgetting && (
        <Unlock onDone={check} typeAtOnce={extras.typeAtOnce} onForgot={replaces ? (extras.forgot ?? (() => setForgot(true))) : undefined} />
      )}
      {forgetting && <Welcome replacing onDone={check} onBack={remembered} />}
      {shown === "open" && <Wallet onLock={lock} hasPassword={hasPassword} extras={extras} />}
      {/* Nothing known of this wallet yet: its mark, and a bar once that lasts, never an empty page */}
      {shown === null && (
        <div className="center">
          <div className="starting">
            <img src={logo} alt="" />
            <Bar active />
          </div>
        </div>
      )}
    </>
  );
}
