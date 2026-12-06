/**
 * The extension's background worker. It holds no wallet and no keys. It does four small things:
 * opens the wallet in a tab when the extension is installed, makes sure the engine's page is
 * there when a wallet page asks, keeps the toolbar button opening what was picked (the popup
 * or the side panel), and stands between a website and the wallet: what a site asks goes
 * through here, and anything the person has not allowed yet opens a window that asks them.
 * What a connected site reads (the tokens that trade, what a trade would come to) it asks the
 * engine's page for; what sends anything is asked of the person first, every time.
 */
import { READS, SITES, connectedSites, disconnectSite, parts, type Request } from "./sites";

const ENGINE = "offscreen.html";
const POPUP = "popup.html";
const TAB = "tab.html";
/** What the toolbar button opens: "popup" or "panel" */
const SURFACE = "surface";

/** `chrome.storage.session`: what sites asked that the person has not answered yet, by key */
const ASKING = "asking";
/** `chrome.storage.session`: the pages of connected sites that asked something, by tab and frame, each with its site */
const WATCHING = "watching";
/** The background worker's own line to the engine's page: it asks for a site, and is no screen */
const SITE_LINE = "dahba-wallet-site";
const LOCKED = "The wallet is locked.";
const NO_ANSWER = "The wallet did not answer.";
/** The window that asks: as large as the popup */
const ASK_WINDOW = { width: 380, height: 628 };
type Asking = Request & { tabId: number; frameId: number; id: number; windowId?: number };
type Sender = chrome.runtime.Sender;

let making: Promise<void> | undefined;

/** The engine's page: one hidden page that the popup, the side panel and a tab all talk to */
async function engine(): Promise<void> {
  if (await chrome.offscreen.hasDocument()) return;
  making ??= chrome.offscreen
    .createDocument({
      url: ENGINE,
      reasons: ["WORKERS"],
      justification: "Runs the wallet engine (WebAssembly) in a worker, so that the popup, the side panel and a tab share one wallet.",
    })
    .finally(() => (making = undefined));
  try {
    await making;
  } catch (error) {
    // Two pages asked at once and the other one was first
    if (!(await chrome.offscreen.hasDocument())) throw error;
  }
}

async function surface(pick?: string): Promise<void> {
  const kept = pick ?? (await chrome.storage.local.get(SURFACE))[SURFACE];
  const panel = kept === "panel" && chrome.sidePanel !== undefined;
  await chrome.sidePanel?.setPanelBehavior({ openPanelOnActionClick: panel });
  await chrome.action.setPopup({ popup: panel ? "" : POPUP });
}

// Every time the browser starts this worker
void surface().catch(() => undefined);
chrome.runtime.onStartup.addListener(() => void surface().catch(() => undefined));

chrome.runtime.onInstalled.addListener(({ reason }) => {
  // A new wallet is made in a tab: a popup closes at a click beside it, seed phrase and all
  if (reason === "install") void chrome.tabs.create({ url: chrome.runtime.getURL(TAB) });
});

/** One of the extension's own pages, and not its file in a website's page */
const ownPage = (sender: Sender) => sender.id === chrome.runtime.id && (sender.url ?? "").startsWith(chrome.runtime.getURL(""));

async function asking(): Promise<Record<string, Asking>> {
  return ((await chrome.storage.session.get(ASKING))[ASKING] as Record<string, Asking> | undefined) ?? {};
}

/** Takes a question off the list and gives it back, if it was still there */
async function answered(key: string): Promise<Asking | undefined> {
  const all = await asking();
  const asked = all[key];
  if (!asked) return undefined;
  delete all[key];
  await chrome.storage.session.set({ [ASKING]: all });
  return asked;
}

function tellSite(asked: Asking, ok: boolean, value: unknown) {
  void chrome.tabs.sendMessage(asked.tabId, { type: "site-answer", id: asked.id, ok, value }, { frameId: asked.frameId }).catch(() => undefined);
}

/**
 * Asks the wallet engine one thing and lets go of it again. The engine's page is there while the
 * wallet is open, so where there is none the wallet is locked: a site's question never starts it.
 */
async function askEngine(command: string, args?: Record<string, unknown>): Promise<unknown> {
  if (!(await chrome.offscreen.hasDocument())) throw LOCKED;
  return new Promise((resolve, reject) => {
    const port = chrome.runtime.connect({ name: SITE_LINE });
    let over = false;
    const end = (ok: boolean, value: unknown) => {
      if (over) return;
      over = true;
      port.disconnect();
      (ok ? resolve : reject)(value);
    };
    port.onMessage.addListener((message) => {
      if (message.type === "ready") port.postMessage({ type: "ask", id: 1, command, args });
      else if (message.type === "failed") end(false, message.error);
      else if (message.type === "answer") end(message.ok === true, message.value);
    });
    port.onDisconnect.addListener(() => {
      void chrome.runtime.lastError;
      end(false, NO_ANSWER);
    });
  });
}

const said = (error: unknown) => (typeof error === "string" ? error : NO_ANSWER);

async function watching(): Promise<Record<string, string>> {
  return ((await chrome.storage.session.get(WATCHING))[WATCHING] as Record<string, string> | undefined) ?? {};
}

/** Tells the engine's page whether a page of a connected site is open: only then does it tell of changes */
function watched(on: boolean) {
  void chrome.runtime.sendMessage({ type: "site-watch", on }).catch(() => undefined);
}

/** A page of a connected site asked something: from now on it is told when the wallet changes */
async function watch(tabId: number, frameId: number, origin: string): Promise<void> {
  const pages = await watching();
  const key = `${tabId}:${frameId}`;
  if (pages[key] === origin) return;
  pages[key] = origin;
  await chrome.storage.session.set({ [WATCHING]: pages });
  watched(true);
}

/** Something in the wallet changed: the open pages of connected sites are told, and read again what they show */
async function tellSites(): Promise<void> {
  const [pages, sites] = [await watching(), await connectedSites()];
  let gone = false;
  for (const [key, origin] of Object.entries(pages)) {
    const [tabId, frameId] = key.split(":").map(Number);
    const told = sites[origin] !== undefined && (await chrome.tabs.sendMessage(tabId, { type: "site-event", event: "changed", origin }, { frameId }).then(() => true, () => false));
    // The page was closed, or went elsewhere, or the site was disconnected
    if (!told) {
      delete pages[key];
      gone = true;
    }
  }
  if (!gone) return;
  await chrome.storage.session.set({ [WATCHING]: pages });
  if (Object.keys(pages).length === 0) watched(false);
}

/** Opens the window that asks the person, or shows the one already open for this page */
async function askPerson(key: string, asked: Asking): Promise<void> {
  const all = await asking();
  const open = Object.entries(all).find(([, other]) => other.tabId === asked.tabId && other.method === asked.method && other.windowId !== undefined);
  if (open) {
    // The page asked again while its first question is on the screen: the newer one takes its place
    const [openKey, first] = open;
    delete all[openKey];
    tellSite(first, false, "Cancelled");
    await chrome.storage.session.set({ [ASKING]: all });
    await chrome.windows.remove(first.windowId!).catch(() => undefined);
  }
  all[key] = asked;
  await chrome.storage.session.set({ [ASKING]: all });
  const made = await chrome.windows.create({ url: chrome.runtime.getURL(`approve.html#${encodeURIComponent(key)}`), type: "popup", focused: true, ...ASK_WINDOW });
  const now = await asking();
  if (now[key]) {
    now[key].windowId = made.id;
    await chrome.storage.session.set({ [ASKING]: now });
  }
}

/** What a website asks. It gets nothing the person did not allow. */
async function fromSite(message: { id: unknown; method: unknown; params?: unknown }, sender: Sender): Promise<{ pending: true } | { ok: boolean; value: unknown }> {
  const origin = sender.origin ?? (sender.url ? new URL(sender.url).origin : "");
  const tabId = sender.tab?.id;
  if (!origin || tabId === undefined || typeof message.id !== "number") return { ok: false, value: "The wallet cannot be used here." };
  const sites = await connectedSites();
  switch (message.method) {
    case "account":
      return { ok: true, value: sites[origin] ?? null };
    case "disconnect":
      await disconnectSite(origin);
      return { ok: true, value: null };
    case "connect": {
      if (sites[origin]) return { ok: true, value: sites[origin] };
      await askPerson(`${tabId}:${sender.frameId ?? 0}:${message.id}`, { origin, method: "connect", tabId, frameId: sender.frameId ?? 0, id: message.id });
      return { pending: true };
    }
    case "unlock": {
      // A connected site may ask the person to open the wallet: what it reads needs it open
      if (!sites[origin]) return { ok: false, value: "Connect the wallet first." };
      const open = await askEngine("status").then(
        (status) => (status as { unlocked?: boolean } | null)?.unlocked === true,
        () => false,
      );
      if (open) return { ok: true, value: null };
      await askPerson(`${tabId}:${sender.frameId ?? 0}:${message.id}`, { origin, method: "unlock", tabId, frameId: sender.frameId ?? 0, id: message.id });
      return { pending: true };
    }
    default: {
      const method = String(message.method);
      const params = parts(method, message.params);
      if (!params) return { ok: false, value: "The wallet does not know that request." };
      if (!sites[origin]) return { ok: false, value: "Connect the wallet first." };
      const frameId = sender.frameId ?? 0;
      await watch(tabId, frameId, origin);
      if (Object.hasOwn(READS, method)) return askEngine(method, params).then((value) => ({ ok: true, value }), (error) => ({ ok: false, value: said(error) }));
      await askPerson(`${tabId}:${frameId}:${message.id}`, { origin, method, params, tabId, frameId, id: message.id } as Asking);
      return { pending: true };
    }
  }
}

/** The person answered in the window. A yes to something that sends is sent now, and the site hears how it went. */
async function decided(asked: Asking, yes: boolean, value: unknown): Promise<void> {
  if (!yes) return tellSite(asked, false, typeof value === "string" ? value : "Cancelled");
  if (asked.method === "connect") {
    const address = (value as { address?: unknown } | null)?.address;
    if (typeof address !== "string") return tellSite(asked, false, "Cancelled");
    const sites = await connectedSites();
    sites[asked.origin] = { address };
    await chrome.storage.local.set({ [SITES]: sites });
    return tellSite(asked, true, sites[asked.origin]);
  }
  if (asked.method === "unlock") return tellSite(asked, true, null);
  // A trade goes out only if it still brings what the window showed as the least
  const least = (value as { least?: unknown } | null)?.least;
  const args = asked.method === "trade" && typeof least === "string" ? { ...asked.params, least } : asked.params;
  await askEngine(asked.method, args).then(
    (done) => tellSite(asked, true, done),
    (error) => tellSite(asked, false, said(error)),
  );
}

// A window that asks was closed without an answer: that is a no
chrome.windows.onRemoved.addListener((windowId) => {
  void asking().then(async (all) => {
    for (const [key, asked] of Object.entries(all)) {
      if (asked.windowId !== windowId) continue;
      const still = await answered(key);
      if (still) tellSite(still, false, "Cancelled");
    }
  });
});

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (sender.id !== chrome.runtime.id) return;
  if (message?.type === "site-ask") {
    // Only from the extension's file in a website's page; the wallet's own pages have no use for it
    if (ownPage(sender)) return;
    fromSite(message, sender).then(reply, () => reply({ ok: false, value: "The wallet did not answer." }));
    return true;
  }
  // Everything below is for the extension's own pages alone
  if (!ownPage(sender)) return;
  if (message?.type === "site-request") {
    asking().then(
      (all) => {
        const asked = all[String(message.key)];
        reply(asked ? { origin: asked.origin, method: asked.method, ...("params" in asked ? { params: asked.params } : {}) } : null);
      },
      () => reply(null),
    );
    return true;
  }
  if (message?.type === "site-decision") {
    // The window closes at the press: it is answered at once, and what was allowed goes on here
    answered(String(message.key)).then(
      (asked) => {
        reply({ ok: true });
        if (asked) void decided(asked, message.ok === true, message.value).catch(() => tellSite(asked, false, NO_ANSWER));
      },
      () => reply({ ok: false }),
    );
    return true;
  }
  if (message?.type === "wallet-changed") {
    void tellSites().catch(() => undefined);
    return;
  }
  if (message?.type === "site-watching") {
    watching().then(
      (pages) => reply({ on: Object.keys(pages).length > 0 }),
      () => reply({ on: false }),
    );
    return true;
  }
  if (message?.type === "wallet-made") {
    // Another wallet now: no site keeps the address of the one before
    void chrome.storage.local.set({ [SITES]: {} }).catch(() => undefined);
    return;
  }
  if (message?.type === "engine") {
    engine().then(
      () => reply({ ok: true }),
      (error) => reply({ ok: false, error: String(error?.message ?? error) }),
    );
    return true;
  }
  if (message?.type === "surface") {
    const pick = message.pick === "panel" ? "panel" : "popup";
    chrome.storage.local
      .set({ [SURFACE]: pick })
      .then(() => surface(pick))
      .then(
        () => {
          reply({ ok: true });
          // The side panel that asked closes itself on the answer; the popup opens in its place
          if (pick === "popup") setTimeout(() => void chrome.action.openPopup(typeof message.windowId === "number" ? { windowId: message.windowId } : undefined).catch(() => undefined), 250);
        },
        (error) => reply({ ok: false, error: String(error?.message ?? error) }),
      );
    return true;
  }
});
