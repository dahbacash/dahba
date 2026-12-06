import { listen } from "@tauri-apps/api/event";
import { QRCodeSVG } from "qrcode.react";
import { type CSSProperties, type KeyboardEvent, type ReactNode, useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { createPortal } from "react-dom";
import {
  type ActivityRow,
  type Balance,
  type Kind,
  type Miner,
  type MiningStats,
  type Overview,
  type Payment,
  type Quote,
  type Transactions,
  type UpdateProgress,
  type UpdateStatus,
  type WordCount,
  KINDS,
  TICKER,
  WORD_COUNTS,
  age,
  api,
  brief,
  cleanAmount,
  explorerLink,
  inFull,
  pretty,
  scaled,
  shorten,
  sum,
} from "./api";
import logo from "./logo.svg";
import wordmark from "./wordmark.svg";
import { type OnWay, forgetOnWay, keepOnWay, onWayNow, onWayOn, sentNow, stillOnWay, watchOnWay } from "./onway";

/** The places the sidebar leads to */
type View = "home" | "transactions" | "network" | "settings";

/** What is done in a window over the place it was asked for */
type Action = "send" | "receive" | "move";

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
  /** Whether Lock is one of the places' buttons. Left out means yes; a shell that says no gives its own in `settings`. */
  lock?: boolean;
  /** Whether the password can be typed the moment the locked wallet shows, as in a popup opened for it */
  typeAtOnce?: boolean;
  /**
   * Whether the screen the wallet was last on is drawn while the wallet starts: a page in a browser
   * starts its engine anew at every refresh, and would be empty for that long. Left out means no.
   */
  startsWhereItWas?: boolean;
};

const BALANCES = ["public", "private"] as const;

/* ---------- small pieces ---------- */

const icons: Record<string, ReactNode> = {
  home: <path d="M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z" />,
  send: <path d="M5 19 19 5m0 0H8m11 0v11" />,
  receive: <path d="M19 5 5 19m0 0h11M5 19V8" />,
  move: <path d="M7 7h11m0 0-3-3m3 3-3 3M17 17H6m0 0 3-3m-3 3 3 3" />,
  transactions: <path d="M4 6h16M4 12h16M4 18h10" />,
  // What a row of the transactions was, where the way the coins went does not say it
  mined: <path d="M12 3 4.5 7.2v9.6L12 21l7.5-4.2V7.2zM4.5 7.2 12 11.5l7.5-4.3M12 11.5V21" />,
  combined: <path d="M6 4v3.5a6 6 0 0 0 6 6m6-9.5v3.5a6 6 0 0 1-6 6m0 0V20" />,
  filter: <path d="M4 5.5h16l-6.2 7.3v5.7l-3.6-1.8v-3.9z" />,
  network: (
    <>
      <circle cx="12" cy="5.5" r="2.3" />
      <circle cx="5.5" cy="18" r="2.3" />
      <circle cx="18.5" cy="18" r="2.3" />
      <path d="M10.9 7.5 6.6 16M13.1 7.5l4.3 8.5M7.8 18h8.4" />
    </>
  ),
  settings: <path d="M4 7h10m4 0h2M4 17h2m4 0h10M14 4v6M10 14v6" />,
  lock: <path d="M7 11V8a5 5 0 0 1 10 0v3M5 11h14v9H5z" />,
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
  clock: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 7.5V12l3 2" />
    </>
  ),
  close: <path d="M6 6l12 12M18 6 6 18" />,
  down: <path d="m6 9.5 6 6 6-6" />,
  // A page that opens outside the wallet
  out: <path d="M14 4.5h5.5V10M19.5 4.5 11 13M9.5 6.5H6A1.5 1.5 0 0 0 4.5 8v10A1.5 1.5 0 0 0 6 19.5h10a1.5 1.5 0 0 0 1.5-1.5v-3.5" />,
  info: (
    <>
      <circle cx="12" cy="12" r="9" />
      <path d="M12 11.2v5.3M12 7.7h.01" />
    </>
  ),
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

/** Says "Copied" for a moment after `copy` was called */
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

/** Text that copies itself when clicked, and says so on the spot without changing its size. */
function Copy({ text, children, className = "" }: { text: string; children: ReactNode; className?: string }) {
  const [copied, copy] = useCopied(text);
  return (
    <button type="button" className={`copy ${className}`} onClick={copy} title="Copy">
      <span className={copied ? "gone" : ""}>{children}</span>
      {copied && <span>Copied</span>}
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
function Explore({ id }: { id: string }) {
  const mark = useRef<HTMLAnchorElement>(null);
  const words = useRef<HTMLSpanElement>(null);
  const resting = useRef(0);
  const [over, setOver] = useState(false);
  const [place, setPlace] = useState<CSSProperties>();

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
  useEffect(() => () => clearTimeout(resting.current), []);

  const leave = () => {
    clearTimeout(resting.current);
    setOver(false);
  };
  return (
    <a
      ref={mark}
      className="explore"
      href={explorerLink(id)}
      target="_blank"
      rel="noopener noreferrer"
      aria-label="View on explorer"
      // A mouse that only passes over it shows nothing; a finger has no hover and presses
      onPointerEnter={(event) => {
        if (event.pointerType !== "mouse") return;
        clearTimeout(resting.current);
        resting.current = window.setTimeout(() => setOver(true), 140);
      }}
      onPointerLeave={leave}
      onClick={(event) => {
        leave();
        if (__WEB__) return;
        event.preventDefault();
        void api.explorer(id).catch(() => {});
      }}
    >
      <Icon name="out" />
      {/* Inside the link and not at the end of the page: a window over the screen covers what is drawn there */}
      {over && (
        <span ref={words} role="tooltip" className="info-text hint" style={place ?? { left: 0, top: 0, visibility: "hidden" }}>
          View on explorer
        </span>
      )}
    </a>
  );
}

/** A button that copies `text`. */
function CopyButton({ text, label = "Copy", className = "" }: { text: string; label?: string; className?: string }) {
  const [copied, copy] = useCopied(text);
  return (
    <button type="button" className={`btn ${className}`} onClick={copy}>
      {copied ? "Copied" : label}
    </button>
  );
}

function Amount({ value }: { value: string }) {
  return (
    <>
      {pretty(value)} <span className="unit">{TICKER}</span>
    </>
  );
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
 * page at a place worked out from the "i", so no row grows and nothing cuts it off.
 */
function Info({ label, children }: { label: string; children: ReactNode }) {
  const button = useRef<HTMLButtonElement>(null);
  const text = useRef<HTMLSpanElement>(null);
  const resting = useRef(0);
  const [pinned, setPinned] = useState(false);
  const [over, setOver] = useState(false);
  const [place, setPlace] = useState<CSSProperties>();
  const shown = pinned || over;

  useLayoutEffect(() => {
    const at = button.current?.getBoundingClientRect();
    const size = text.current?.getBoundingClientRect();
    if (!shown || !at || !size) return setPlace(undefined);
    const edge = 12;
    const left = Math.max(edge, Math.min(at.left + at.width / 2 - 26, window.innerWidth - size.width - edge));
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
  useEffect(() => () => clearTimeout(resting.current), []);

  return (
    <>
      <button
        ref={button}
        type="button"
        className="info"
        aria-label={`About: ${label}`}
        aria-expanded={shown}
        onClick={() => setPinned(!pinned)}
        onBlur={() => setPinned(false)}
        // A mouse that only passes over it shows nothing; a finger has no hover and presses
        onPointerEnter={(event) => {
          if (event.pointerType !== "mouse") return;
          clearTimeout(resting.current);
          resting.current = window.setTimeout(() => setOver(true), 140);
        }}
        onPointerLeave={() => {
          clearTimeout(resting.current);
          setOver(false);
        }}
      >
        <Icon name="info" />
      </button>
      {shown &&
        createPortal(
          <span ref={text} role="tooltip" className="info-text" style={place ?? { left: 0, top: 0, visibility: "hidden" }}>
            {children}
          </span>,
          document.body,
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

/** An on/off switch */
function Toggle({ on, onChange, label }: { on: boolean; onChange: (on: boolean) => void; label: string }) {
  return <input type="checkbox" role="switch" className="switch" checked={on} onChange={(event) => onChange(event.target.checked)} aria-label={label} />;
}

/**
 * A window over the screen. Its cross, Escape and a click beside it close it, except while `busy`.
 * What is marked `data-first` inside it is where typing starts.
 */
function Dialog({ title, busy = false, onClose, children }: { title: string; busy?: boolean; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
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
          <h1>{title}</h1>
          <button type="button" className="close" onClick={close} disabled={busy} aria-label="Close">
            <Icon name="close" />
          </button>
        </header>
        {children}
      </div>
    </dialog>
  );
}

/**
 * The words of a seed phrase. The style sheet numbers them, so that a click on a word picks the word
 * alone, without its number. With `steady`, 12 words take two columns, so that they fill
 * the same six rows as 24 words in four and nothing moves when one is swapped for the other.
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
}: {
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  className?: string;
  /** Typing starts here */
  first?: boolean;
}) {
  const [shown, setShown] = useState(false);
  return (
    <div className={`secret ${className}`}>
      <input type={shown ? "text" : "password"} value={value} onChange={(event) => onChange(event.target.value)} placeholder={placeholder} spellCheck={false} autoCapitalize="off" autoCorrect="off" autoFocus={first} />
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

function Welcome({ onDone }: { onDone: () => void }) {
  const [step, setStep] = useState<"start" | "create" | "restore">("start");
  const [phrase, setPhrase] = useState("");
  const [words, setWords] = useState<WordCount>(12);
  const [saved, setSaved] = useState(false);
  // How many times the wallet was asked for before the box was ticked: each one points at the box again
  const [missed, setMissed] = useState(0);
  const [password, setPassword] = useState("");
  const [again, setAgain] = useState("");
  // In a browser the wallet always has a password; how many times it was asked for without one
  const [missedPassword, setMissedPassword] = useState(0);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const begin = async (next: "create" | "restore") => {
    setError("");
    try {
      setPhrase(next === "create" ? await api.newSeedPhrase(words) : "");
      setSaved(false);
      setMissed(0);
      setStep(next);
    } catch (err) {
      setError(message(err));
    }
  };

  /** A new phrase of the other length. The words on screen are replaced, so they must be written down again. */
  const choose = async (count: WordCount) => {
    if (count === words) return;
    setError("");
    try {
      setPhrase(await api.newSeedPhrase(count));
      setWords(count);
      setSaved(false);
    } catch (err) {
      setError(message(err));
    }
  };

  const finish = async () => {
    if (step === "create" && !saved) return setMissed((count) => count + 1);
    if (__WEB__ && password.length < 8) return setMissedPassword((count) => count + 1);
    if (password && password.length < 8) return setError("Use a password of at least 8 characters, or none.");
    if (password !== again) return setError("The two passwords are different.");
    setBusy(true);
    setError("");
    try {
      await api.createWallet(phrase.trim(), password);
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

  if (step === "start") {
    return (
      <div className="center">
        <div className="box">
          <div className="hero">
            <img src={logo} alt="" />
            <h1>DAHBA $DAH</h1>
          </div>
          <button className="btn primary wide big" onClick={() => void begin("create")}>
            Create a new wallet
          </button>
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
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
            <path d="M15 5l-7 7 7 7" />
          </svg>
          Back
        </button>
        <div className="row between">
          <h1>{creating ? "Your seed phrase" : "Restore your wallet"}</h1>
          {creating && (
            <div className="segments compact">
              {WORD_COUNTS.map((count) => (
                <button key={count} className={count === words ? "on" : ""} onClick={() => void choose(count)}>
                  {count} words
                </button>
              ))}
            </div>
          )}
        </div>
        {creating ? (
          <>
            <p className="muted">Write these {words} words down in order. Anyone who has them can spend your coins.</p>
            <Words phrase={phrase} steady />
            <div>
              <CopyButton text={phrase} className="copy-words" />
            </div>
          </>
        ) : (
          <label className="field">
            Seed phrase
            <textarea rows={4} className="mono" placeholder="12 or 24 words" value={phrase} onChange={(event) => setPhrase(event.target.value)} spellCheck={false} />
          </label>
        )}
        <div className="pair">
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
            <PasswordInput value={password} onChange={setPassword} placeholder="At least 8 characters" className={missedClass(password.length < 8, missedPassword)} />
          </label>
          <label className="field">
            Password again
            <PasswordInput value={again} onChange={setAgain} />
          </label>
        </div>
        <p className={`note ${error ? "error" : ""}`}>{error || (__WEB__ ? "The password locks the wallet in this browser." : "The password locks the wallet on this computer.")}</p>
        <Bar active={busy} />
        {creating && (
          <label key={missed} className={`check ${missed && !saved ? "missed" : ""}`}>
            <input type="checkbox" checked={saved} onChange={(event) => setSaved(event.target.checked)} />I wrote the words down
            <span className="star" title="Required">
              *
            </span>
          </label>
        )}
        <button className="btn primary wide big" onClick={() => void finish()} disabled={busy}>
          {creating ? "Create wallet" : "Restore wallet"}
        </button>
      </div>
    </div>
  );
}

function Unlock({ onDone, typeAtOnce = false }: { onDone: () => void; typeAtOnce?: boolean }) {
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
          <Bar active={busy} />
          <button className="btn primary wide big" disabled={busy}>
            Unlock
          </button>
        </div>
      </form>
    </div>
  );
}

/* ---------- the wallet ---------- */

/* ---------- transactions ---------- */

/** The presses above the list. Each shows the kinds named, and "All" every kind. */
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
};
/** How many rows the list starts with, and how many "Show more" adds */
const ROWS = 200;
/** The most the wallet hands out at once */
const ROWS_AT_MOST = 2000;
/** The kinds not shown, kept in this browser. Kept by what is left out, so that a kind a later version adds shows. */
const HIDDEN = "dahba.transactions";

function keptHidden(): Kind[] {
  try {
    const list: unknown = JSON.parse(localStorage.getItem(HIDDEN) ?? "[]");
    const hidden = Array.isArray(list) ? KINDS.filter((kind) => list.includes(kind)) : [];
    return hidden.length < KINDS.length ? hidden : [];
  } catch {
    return [];
  }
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
  const own = hidden.length > 0 && !GROUPS.some(([, kinds]) => showsOnly(hidden, kinds));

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
    // With the last tick taken away there would be nothing to show: that is every kind again
    show(next.length === KINDS.length ? [] : next);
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
  // The wallet starts again on the other network, so this seldom comes back, and with an error when that failed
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
        <button type="button" className={hidden.length === 0 ? "on" : ""} aria-pressed={hidden.length === 0} onClick={() => show([])}>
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
  return row.direction === "move" ? "move" : row.direction === "in" ? "receive" : "send";
}

function TransactionList({ history, landed, now, explore, reading }: { history: History; landed: ActivityRow[]; now: number; explore: boolean; reading: boolean }) {
  const [exact, toggle] = useExact();
  const { list, hidden } = history;
  // What was sent and is in no block yet comes first, said as still going on
  const coming = useOnWay(landed)
    .map((sent): ActivityRow => {
      const from = sent.from === "private";
      return {
        id: sent.id,
        kind: sent.own ? (from ? "Moving to public" : "Moving to private") : from ? "Sending privately" : "Sending",
        type: sent.own ? (from ? "moved_to_public" : "moved_to_private") : from ? "sent_privately" : "sent",
        direction: sent.own ? "move" : "out",
        amount: sent.amount,
        private: sent.own || from,
        time: sent.time,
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
  if (rows.length === 0) return <div className="empty">{hidden.length === 0 ? "No transactions yet" : "No transactions of this kind"}</div>;
  return (
    <>
      {rows.map((row, index) => {
        const amount = figure(row.amount, exact, toggle);
        return (
          <div className={index < coming.length ? "tr coming" : "tr"} key={row.id + row.kind}>
            <div className={`glyph ${row.direction}`}>
              <Icon name={glyphOf(row)} />
            </div>
            <div>
              <div className="what">{row.kind}</div>
              {/* Which one, and its page on the explorer once a block has it: the explorer knows the main network alone */}
              <div className="ref">
                <Copy text={row.id} className="muted mono">
                  {shorten(row.id, 10, 8)}
                </Copy>
                {explore && index >= coming.length && <Explore id={row.id} />}
              </div>
            </div>
            {/* A phone draws a very long amount smaller, by the two lengths, so that it and the words beside it stay whole */}
            <div className={`amt figure ${row.direction}`} style={{ "--kind": row.kind.length, "--chars": amount.shown.length + 1 } as CSSProperties} {...amount.props}>
              {row.direction === "in" ? "+" : row.direction === "out" ? "-" : ""}
              {amount.shown} <span className="unit">{TICKER}</span>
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

/** In the place of a figure the wallet cannot tell yet: as tall as the figure, so nothing moves when it comes */
function Unread() {
  return <span className="unread" role="img" aria-label="Not read yet" />;
}

function Home({ data, act, reading }: { data: Overview; act: (action: Action) => void; reading: boolean }) {
  const [exact, toggle] = useExact();
  // The figures of this screen go up while mining, so they keep their decimals and their width
  const total = figure(data.total, exact, toggle, true);
  const onWay = useOnWay(data.activity);
  // While mining, the newest rewards cannot be spent for some seconds, and then they can: the
  // line that says what can be spent would go and come back each time, so it stays a while
  const parted = { public: useLingering(data.public !== data.public_spendable, PART_STAYS), private: useLingering(data.private !== data.private_spendable, PART_STAYS) };
  const balance = (kind: Balance, all: string, spendable: string) => {
    const [whole, free] = [figure(all, exact, toggle, true), figure(spendable, exact, toggle, true)];
    // What was moved here from the other balance and is in no block yet
    const moved = onWay.filter((sent) => sent.own && sent.from !== kind).map((sent) => sent.amount);
    const coming = figure(sum(moved), exact, toggle, true);
    return (
      <div className="balance">
        <Kind kind={kind} />
        <div className="right">
          {reading ? (
            <div className="amount">
              <Unread />
            </div>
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
            parted[kind] && (
              <div className="muted figure" {...free.props}>
                {free.shown} available
              </div>
            )
          )}
        </div>
      </div>
    );
  };
  return (
    <div className="page">
      <div>
        <h2>Total balance</h2>
        {/*
          A phone sizes the whole amount so that it stays on one line. It goes by the length of the whole
          coins and counts all eight decimals, so the size holds while the decimals come and go.
        */}
        {reading ? (
          <div className="total">
            <Unread />
            <small>{TICKER}</small>
          </div>
        ) : (
          <div className="total figure" style={{ "--chars": exact ? pretty(data.total).split(".")[0].length + 9 : total.shown.length } as CSSProperties} {...total.props}>
            {total.shown}
            <small>{TICKER}</small>
          </div>
        )}
      </div>
      <div className="actions">
        <button className="btn primary" onClick={() => act("send")}>
          <Icon name="send" />
          Send
        </button>
        <button className="btn" onClick={() => act("receive")}>
          <Icon name="receive" />
          Receive
        </button>
        <button className="btn" onClick={() => act("move")}>
          <Icon name="move" />
          Move
        </button>
      </div>

      <div className="card balances">
        {balance("public", data.public, data.public_spendable)}
        {balance("private", data.private, data.private_spendable)}
      </div>
    </div>
  );
}

/**
 * The window that pays: to an address (Send), or with `own` from one of the wallet's balances to the
 * other (Move). It prices itself as it is filled in, and its one button sends.
 */
function Pay({ data, own, onClose }: { data: Overview; own: boolean; onClose: () => void }) {
  const spendable = (kind: Balance) => (kind === "public" ? data.public_spendable : data.private_spendable);
  // Starts on the balance that has something in it
  const [from, setFrom] = useState<Balance>(() => (Number(spendable("public")) > 0 || !(Number(spendable("private")) > 0) ? "public" : "private"));
  const [to, setTo] = useState("");
  const [amount, setAmount] = useState("");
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
  // The form's height, kept for what replaces it, so that the window does not change size
  const form = useRef<HTMLFormElement>(null);
  const [formHeight, setFormHeight] = useState(0);

  const payment: Payment = { from, amount, ...(own ? {} : { to: to.trim() }) };
  const noAmount = !(Number(amount) > 0);
  const noAddress = !own && to.trim() === "";
  const complete = !noAmount && !noAddress;
  const key = JSON.stringify(payment);

  const price = (result: Quote) => {
    setQuote(result);
    setQuoted(key);
  };

  // Price the payment a moment after the typing stops
  useEffect(() => {
    if (!complete) {
      setQuote(null);
      setError("");
      return;
    }
    let stale = false;
    const timer = setTimeout(() => {
      api
        .quote(payment)
        .then((result) => {
          if (stale) return;
          price(result);
          setError("");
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
    };
    // `key` stands for every field of the payment
  }, [key, complete]);

  const send = async () => {
    if (!complete) return setMissed((count) => count + 1);
    setStage("sending");
    setSentCount(0);
    try {
      // Pressed before the price for the last keystroke came in: ask for it now
      let current = quote;
      if (!current || quoted !== key) {
        current = await api.quote(payment);
        price(current);
      }
      setError("");
      const id = await api.send(payment, current.fee);
      sentNow({ id, amount, from, own, time: Date.now() });
      setSentId(id);
      setFormHeight(form.current?.getBoundingClientRect().height ?? 0);
      setStage("sent");
    } catch (err) {
      setError(message(err));
      setStage("edit");
      // The fee may be what changed, so show the current one
      api
        .quote(payment)
        .then(price)
        .catch(() => undefined);
    }
  };

  const other = (kind: Balance): Balance => (kind === "public" ? "private" : "public");
  const sending = stage === "sending";
  const several = quote !== null && quote.transactions > 1;
  const title = own ? "Move" : "Send";

  if (stage === "sent") {
    // The node has it; it is done when a block has it, which is when the activity shows it
    const landed = data.activity.some((row) => row.id === sentId);
    return (
      <Dialog title={landed ? (own ? "Moved" : "Sent") : "On its way"} onClose={onClose}>
        <div className="form" style={{ minHeight: formHeight }}>
          <div className="done">
            <div className={landed ? "tick" : "tick coming"}>
              <Icon name={landed ? "check" : "clock"} />
            </div>
            <div className="sum">
              <Amount value={amount} />
            </div>
            <div className="muted">{own ? <Kind kind={other(from)} /> : <span className="mono">{shorten(to.trim(), 14, 10)}</span>}</div>
          </div>
          <div className="lines">
            <div className="row">
              <span className="muted">Transaction</span>
              <div className="ref">
                <Copy text={sentId} className="mono">
                  {shorten(sentId, 10, 8)}
                </Copy>
                {landed && onExplorer(data) && <Explore id={sentId} />}
              </div>
            </div>
          </div>
          <button className="btn primary wide big" onClick={onClose}>
            Done
          </button>
        </div>
      </Dialog>
    );
  }

  return (
    <Dialog title={title} busy={sending} onClose={onClose}>
      <form
        ref={form}
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void send();
        }}
      >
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
          <label className="field">
            <span className="row between">
              To
              {quote?.to_private && <Kind kind="private" />}
            </span>
            <input
              className={`mono ${missedClass(noAddress, missed)}`}
              placeholder="Address"
              value={to}
              onChange={(event) => setTo(event.target.value)}
              spellCheck={false}
              autoCapitalize="off"
              autoCorrect="off"
              disabled={sending}
              data-first
            />
          </label>
        )}
        <label className="field">
          Amount
          <div className="amount-input">
            <input
              className={missedClass(noAmount, missed)}
              inputMode="decimal"
              placeholder="0"
              value={amount}
              onChange={(event) => setAmount(cleanAmount(event.target.value))}
              disabled={sending}
              data-first={own ? true : undefined}
            />
            <span>{TICKER}</span>
          </div>
        </label>
        {!own && (
          <div className="field">
            From
            <div className="segments">
              {BALANCES.map((kind) => (
                <button type="button" key={kind} className={from === kind ? "on" : ""} onClick={() => setFrom(kind)} disabled={sending}>
                  <Kind kind={kind} />
                  <small>
                    <Amount value={spendable(kind)} />
                  </small>
                </button>
              ))}
            </div>
          </div>
        )}
        <div className="lines">
          <div className="row">
            <span className="muted">Network fee</span>
            <span>{quote && <Amount value={quote.fee} />}</span>
          </div>
          <div className="row">
            <span className="muted">Total</span>
            <span>{quote && <Amount value={quote.total} />}</span>
          </div>
        </div>
        <div className="foot">
          <p className={`note ${error ? "error" : ""}`}>{error || (several ? `${sending ? `${sentCount} of ` : ""}${quote.transactions} transactions` : "")}</p>
          <Bar active={sending} progress={sending && several ? sentCount / quote.transactions : undefined} />
          <button className="btn primary wide big" disabled={sending}>
            {title}
          </button>
        </div>
      </form>
    </Dialog>
  );
}

/** Which address the Receive window showed last, kept for the next time it opens */
const RECEIVE_KIND = "dahba.receive";

function Receive({ data, onClose }: { data: Overview; onClose: () => void }) {
  const [kind, setKind] = useState<Balance>(() => {
    try {
      return localStorage.getItem(RECEIVE_KIND) === "private" ? "private" : "public";
    } catch {
      return "public";
    }
  });
  const [error, setError] = useState("");
  const value = kind === "private" ? data.private_address : data.public_address;

  const pick = (next: Balance) => {
    setKind(next);
    setError("");
    try {
      localStorage.setItem(RECEIVE_KIND, next);
    } catch {
      // The pick then lasts for this opening only
    }
  };
  const fresh = () => {
    setError("");
    (kind === "private" ? api.newPrivateAddress() : api.newPublicAddress()).catch((err) => setError(message(err)));
  };

  return (
    <Dialog title="Receive" onClose={onClose}>
      <div className="segments">
        {BALANCES.map((each) => (
          <button type="button" key={each} className={kind === each ? "on" : ""} onClick={() => pick(each)}>
            <Kind kind={each} />
          </button>
        ))}
      </div>
      <div className="qr">
        <QRCodeSVG value={value} size={156} level="M" />
      </div>
      <div className="address mono">{value}</div>
      <div className="foot">
        <p className="note error">{error}</p>
        <CopyButton text={value} label="Copy address" className="primary wide big" />
        <button type="button" className="btn wide big" onClick={fresh}>
          New address
        </button>
      </div>
    </Dialog>
  );
}

/** How many seconds of hashrate the small chart holds */
const RATES_KEPT = 60;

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

function Network({
  data,
  mining,
  mined,
  syncing,
  error,
  miner,
  stats,
  rates,
  mine,
  stop,
}: {
  data: Overview;
  mining: Mining | null;
  mined: number;
  syncing: boolean;
  error: string;
  /** What mines here, the newest figures of a mining that is going on, and its hashrate second by second */
  miner: Miner | null;
  stats: MiningStats | null;
  rates: number[];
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
  // The network's figure is taken over its last blocks, so right after a start it can be below this app's own
  const share = hashing && stats && networkRate ? Math.min(100, (stats.hashrate / networkRate) * 100) : 0;
  const unit = ([figure, letter]: [string, string], of = "") => `${figure}${letter || of ? " " : ""}${letter}${of}`;
  // One block is found in a moment, so what stays on screen afterwards is what tells that it was.
  // It stays through the next single block too, so that the line does not go out and come back.
  const counting = mining !== null && mining.total !== 1;
  const blocks = (count: number) => `${count.toLocaleString()} ${count === 1 ? "block" : "blocks"}`;
  // On the real network the app first has to find the others and fetch the blocks it lacks. It
  // says how far that is, and it mines through the network's own node meanwhile when it can.
  const fetched = mining?.fetched ?? null;
  const left = mining?.left ?? null;
  const time =
    left === null ? "" : left < 60 ? ", less than a minute left" : left < 5400 ? `, about ${Math.ceil(left / 60)} min left` : `, about ${Math.round(left / 3600)} hours left`;
  const far = fetched === null ? "" : `: ${Math.floor(fetched * 100)}%${time}`;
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
            : `${blocks(mining.done)}. Getting the chain${far}`
        : mined
          ? `Mined ${blocks(mined)}`
          : "";
  return (
    <div className="page">
      <h1>Network</h1>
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
      <div className="card stack">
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
        <div className="card list facts">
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
          <div className="item">
            <span className="muted">Algorithm</span>
            <b>{miner?.algorithm}</b>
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
  return { status, progress, installing, checking, said, failed, check, look, install, setAutomatic };
}

function Settings({ data, hasPassword, extras, update }: { data: Overview; hasPassword: boolean; extras: Extras; update: Update }) {
  const [password, setPassword] = useState("");
  const [phrase, setPhrase] = useState("");
  const [error, setError] = useState("");
  const [missed, setMissed] = useState(0);
  const [miningKey, setMiningKey] = useState("");
  const [miningKeyError, setMiningKeyError] = useState("");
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
  // The wallet starts again on the other network; the switch goes back if it could not
  const [testNetwork, setTestNetwork] = useState(data.test_network === true);
  useEffect(() => setTestNetwork(data.test_network === true), [data.test_network]);
  const [networkError, setNetworkError] = useState("");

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
          <div className="item open">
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
            <button className="btn" disabled={combining || data.private_pieces < 2} onClick={combine}>
              Combine {Math.min(data.private_pieces, data.pieces_per_payment)}
            </button>
          </div>
        )}
        {!__WEB__ && update.status && (
          <>
            <div className="item">
              <div>
                <div className="name">Updates</div>
                <div className={`note ${update.failed ? "error" : ""}`}>
                  {update.said || (update.status.available ? `Dahba ${update.status.available} is ready` : update.status.small ? "A small update is ready" : "")}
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
                <div className="name">Check for updates automatically</div>
              </div>
              <Toggle on={update.status.automatic} onChange={update.setAutomatic} label="Check for updates automatically" />
            </div>
          </>
        )}
        {data.test_network !== undefined && (
          <div className="item switched">
            <div>
              <Name
                info={`A copy of Dahba for trying things out. Its coins are worth nothing, and it is started over now and then. Your wallet is the same on both networks, with a balance of its own on each. The ${__WEB__ ? "wallet" : "app"} starts again when you switch.`}
              >
                Testnet
              </Name>
              <div className="note error">{networkError}</div>
            </div>
            <Toggle on={testNetwork} onChange={switchNetwork} label="Testnet" />
          </div>
        )}
        {extras.settings}
      </div>
      <Bar active={combining || update.installing} progress={update.installing ? update.progress : undefined} />
      <p className="muted">Dahba {__APP_VERSION__}</p>
    </div>
  );
}

function Wallet({ onLock, hasPassword, extras }: { onLock: () => void; hasPassword: boolean; extras: Extras }) {
  const [view, setView] = useState<View>("home");
  const [action, setAction] = useState<Action | null>(null);
  const [data, setData] = useState<Overview | null>(null);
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
  // A figure that arrives after the mining ended belongs to nothing
  const hashing = useRef(false);
  // The wallet is a step behind for a moment with every new block; only falling behind for longer is said
  const syncing = useLasting(data !== null && !data.up_to_date, 1500);
  const reading = useReading(data, syncing);
  // How far a wallet that reads the chain is, and about how long the rest takes
  const part = syncing && data?.read_part != null && data.read_part < 1 ? data.read_part : null;
  const left = useLeft(syncing ? data?.read_part : null);
  const update = useUpdate();
  const history = useHistory();

  // The backend says when something changed; nothing is asked on a timer, except again after a failure
  useEffect(() => {
    let alive = true;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const refresh = () => {
      clearTimeout(retry);
      // The balances and the list of transactions are read together and change on screen together
      Promise.all([api.overview(), history.read()])
        .then(([overview, putList]) => {
          if (!alive) return;
          onWayOn(overview.network);
          setData(overview);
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
      listen<Mining>("mining-progress", (event) => setMining((now) => now && event.payload)),
      listen<MiningStats>("mining-stats", (event) => {
        if (!hashing.current) return;
        setStats(event.payload);
        setRates((now) => [...now, event.payload.hashrate].slice(-RATES_KEPT));
      }),
    ];
    // A change told before the listening began would be missed, so ask once more when it has
    void Promise.all(stops).then(refresh);
    return () => {
      alive = false;
      clearTimeout(retry);
      for (const stop of stops) void stop.then((off) => off());
    };
  }, []);

  const mine = (blocks: number) => {
    setMiningError("");
    setMining({ done: 0, total: blocks });
    setStats(null);
    setRates([]);
    hashing.current = true;
    api
      .mine(blocks)
      .then(setMined)
      .catch((err) => setMiningError(message(err)))
      .finally(() => {
        hashing.current = false;
        setMining(null);
      });
  };
  // The node and the mining are the desktop app's. What mines is asked at the start, and again each
  // time the place with its figures is opened, since the network's figures move.
  useEffect(() => {
    if (__WEB__ || (view !== "network" && miner !== null)) return;
    let alive = true;
    api
      .miner()
      .then((told) => alive && setMiner(told))
      .catch(() => undefined);
    return () => {
      alive = false;
    };
    // Only a change of place asks again
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view]);
  const stopMining = () => void api.stopMining().catch(() => undefined);

  const places: [View, string][] = [
    ["home", "Home"],
    ["transactions", "Transactions"],
    ["network", "Network"],
    ["settings", "Settings"],
  ];
  // The node and the mining are the desktop app's; a browser has neither
  const nav = places.filter(([id]) => !(__WEB__ && id === "network"));
  const close = () => setAction(null);

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className="brand">
          <img src={logo} alt="" />
          <img className="wordmark" src={wordmark} alt="Dahba" />
        </div>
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
            <button className="nav update" disabled={update.installing} onClick={update.install}>
              <Icon name="update" />
              {update.installing ? "Updating" : "Update now"}
            </button>
            <Bar active={update.installing} progress={update.progress} />
            {update.failed && <div className="note error">{update.said}</div>}
          </>
        )}
        {data ? (
          <NetworkLine data={data}>
            <span className={`dot ${syncing ? "busy" : ""}`} />
            {syncing ? (
              <span>
                {data.test_network ? "Syncing testnet" : "Syncing"}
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
        {hasPassword && extras.lock !== false && (
          <button className="nav" onClick={onLock}>
            <Icon name="lock" />
            Lock
          </button>
        )}
      </aside>
      <main className="content">
        {!data ? (
          // Before the wallet has answered, Home stands with bars where its figures will be
          view === "home" && <Home data={NOTHING_YET} act={setAction} reading />
        ) : view === "home" ? (
          <Home data={data} act={setAction} reading={reading} />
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
        ) : view === "network" ? (
          <Network data={data} mining={mining} mined={mined} syncing={syncing} error={miningError} miner={miner} stats={stats} rates={rates} mine={mine} stop={stopMining} />
        ) : (
          <Settings data={data} hasPassword={hasPassword} extras={extras} update={update} />
        )}
      </main>
      {data && action === "receive" && <Receive data={data} onClose={close} />}
      {data && (action === "send" || action === "move") && <Pay key={action} data={data} own={action === "move"} onClose={close} />}
    </div>
  );
}

/** Which screen the wallet was on, for a shell that draws it while the wallet starts */
const WAS = "dahba.was";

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

  const check = useCallback(() => {
    api
      .status()
      .then((status) => {
        setHasPassword(status.has_password);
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
      {shown === "locked" && <Unlock onDone={check} typeAtOnce={extras.typeAtOnce} />}
      {shown === "open" && <Wallet onLock={lock} hasPassword={hasPassword} extras={extras} />}
      {/* Nothing known of this browser yet: the wallet's mark, never an empty page */}
      {shown === null && extras.startsWhereItWas && (
        <div className="center">
          <img className="starting" src={logo} alt="" />
        </div>
      )}
    </>
  );
}
