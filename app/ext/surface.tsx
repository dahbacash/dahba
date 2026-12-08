/** What the extension adds to the wallet's screens: where it opens, and when it locks */
import { useEffect, useState } from "react";
import { api } from "../src/api";
import { SITES, connectedSites, disconnectSite, siteName, type Sites } from "./sites";
import { AUTO_LOCK_CHOICES, NEVER, autoLockMinutes, setAutoLockMinutes } from "./settings";

export type Surface = "popup" | "panel" | "tab";

/** The browser window this screen is in. Asked for at once: opening the side panel cannot wait for it. */
let windowId: number | undefined;
void chrome.windows
  .getCurrent()
  .then((current) => (windowId = current.id))
  .catch(() => undefined);

/** The wallet in a tab of its own: the one already open if there is one. `at`: the end of its address, as "#forgot". */
export async function openTab(at = "") {
  const open = (await chrome.runtime.getContexts({ contextTypes: ["TAB"] }).catch(() => [])).find((tab) => tab.documentUrl?.includes("/tab.html"));
  const url = chrome.runtime.getURL("tab.html") + at;
  if (open) {
    await chrome.tabs.update(open.tabId, at ? { active: true, url } : { active: true });
    await chrome.windows.update(open.windowId, { focused: true });
  } else {
    await chrome.tabs.create({ url });
  }
}

function Glyph({ name }: { name: "panel" | "popup" | "tab" }) {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {name === "panel" ? (
        <path d="M4 5h16v14H4zM14.5 5v14" />
      ) : name === "popup" ? (
        <path d="M4 5h16v14H4zM13 5v7h7" />
      ) : (
        <path d="M14 4h6v6M20 4l-7 7M10 20H4v-6M4 20l7-7" />
      )}
    </svg>
  );
}

/** The two small buttons at the top of the popup and of the side panel */
export function Tools({ surface }: { surface: Surface }) {
  const toPanel = () => {
    if (windowId === undefined || !chrome.sidePanel) return;
    // First thing in the press: the browser opens a side panel only straight from one
    void chrome.sidePanel
      .open({ windowId })
      .then(() => chrome.runtime.sendMessage({ type: "surface", pick: "panel" }))
      .then(() => window.close())
      .catch(() => undefined);
  };
  const toPopup = () => {
    void chrome.runtime
      .sendMessage({ type: "surface", pick: "popup", windowId })
      .then(() => window.close())
      .catch(() => undefined);
  };
  const toTab = () => {
    void openTab()
      .then(() => surface === "popup" && window.close())
      .catch(() => undefined);
  };
  return (
    <>
      {chrome.sidePanel &&
        (surface === "popup" ? (
          <button type="button" onClick={toPanel} title="Open as side panel" aria-label="Open as side panel">
            <Glyph name="panel" />
          </button>
        ) : (
          <button type="button" onClick={toPopup} title="Open as popup" aria-label="Open as popup">
            <Glyph name="popup" />
          </button>
        ))}
      <button type="button" onClick={toTab} title="Open in a tab" aria-label="Open in a tab">
        <Glyph name="tab" />
      </button>
    </>
  );
}

const count = (many: number, one: string) => `${many} ${one}${many === 1 ? "" : "s"}`;
const length = (minutes: number) => (minutes === NEVER ? "Never" : minutes < 60 ? count(minutes, "minute") : minutes < 2880 ? count(minutes / 60, "hour") : count(minutes / 1440, "day"));

/** The Settings rows on locking: after how long without a press the wallet locks, and locking it now */
export function Locking() {
  const [minutes, setMinutes] = useState(autoLockMinutes);
  return (
    <>
      <div className="item">
        <div className="name">Auto-lock</div>
        <select
          className="pick"
          value={minutes}
          aria-label="Auto-lock"
          onChange={(event) => {
            const picked = Number(event.target.value);
            setMinutes(picked);
            setAutoLockMinutes(picked);
          }}
        >
          {AUTO_LOCK_CHOICES.map((choice) => (
            <option key={choice} value={choice}>
              {length(choice)}
            </option>
          ))}
        </select>
      </div>
      <div className="item">
        <div className="name">Lock wallet</div>
        {/* Every open screen of the wallet is told, this one too, and shows the password box */}
        <button type="button" className="btn" onClick={() => void api.lock().catch(() => undefined)}>
          Lock
        </button>
      </div>
    </>
  );
}

/** The Settings rows on websites: each site the wallet is connected to, and a button that ends it */
export function ConnectedSites() {
  const [sites, setSites] = useState<Sites>({});
  useEffect(() => {
    const read = () => void connectedSites().then(setSites).catch(() => undefined);
    const changed = (changes: Record<string, unknown>, area: string) => area === "local" && SITES in changes && read();
    read();
    chrome.storage.onChanged.addListener(changed);
    return () => chrome.storage.onChanged.removeListener(changed);
  }, []);
  return (
    <>
      {Object.keys(sites).map((origin) => (
        <div className="item" key={origin}>
          <div>
            <div className="name">{siteName(origin)}</div>
            <p className="note">Connected site</p>
          </div>
          <button type="button" className="btn" onClick={() => void disconnectSite(origin).catch(() => undefined)}>
            Disconnect
          </button>
        </div>
      ))}
    </>
  );
}
