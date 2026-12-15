# The Dahba wallet as a browser extension

The web wallet's screens and engine (`../web`, `../../wallet/web`), packed as a Chrome extension
(Manifest V3). It opens as a popup, as a side panel, or in a tab, and all three show one wallet.

- `offscreen.html` + `engine.ts`: the engine's page. A hidden page of the extension that runs the
  web wallet's worker (`../web/worker.ts`: the engine as WebAssembly, its files in IndexedDB,
  encrypted with the password). The seed phrase and the keys never leave that worker. One page
  for the whole browser, so there is one wallet and one connection to the node, and a payment
  being proven goes on when the popup closes. It locks the wallet after a time without a press or
  a key (Settings: 1 minute to 7 days, or never; 15 minutes at first), and closes itself 20 seconds after the wallet is locked
  and no screen is open.
- `popup.html`, `panel.html`, `tab.html` + `page.tsx`: the screens, which are `../src`'s. Each
  connects to the engine's page (`bridge.ts`; `core.ts` and `event.ts` stand in for the desktop
  shell, as in the web wallet). A lock or an unlock in one is told to the others.
- `background.ts`: the background worker. No wallet and no keys. It opens the wallet in a tab at
  install, makes the engine's page when a screen asks, and keeps the toolbar button opening what
  was picked.
- `surface.tsx`: what the extension adds to the screens. Two small buttons at the top of the
  popup and of the side panel (open as side panel or as popup, open in a tab), and in Settings
  the Auto-lock row and the Lock button (the bar of places has no Lock in the extension).

What follows from a popup closing at a click beside it: a wallet is made or restored in a tab
(a popup opened before there is a wallet goes there), and the unlock screen takes the password
from the keyboard at once.

## What it asks the browser for

`storage` (which of popup and side panel the toolbar button opens), `unlimitedStorage` (the
browser never throws the wallet's files away to make room), `sidePanel`, `offscreen` (the
engine's page). Its pages run only the extension's own files and connect to nothing but the node
named at build time, the test network's node where one was named too, the server dollars come
in and go out at, and Dahba's own server they report to while "Share diagnostics" is on in Settings
(both in `../src/desks.ts`; what is reported and what never is: `../src/diagnostics.ts`) (the manifest's content
security policy, written by `../vite.ext.config.ts`).
One file, `site.ts`, is put into the pages of the sites the manifest names (the launchpad,
purity.money) and into no other site: see "Websites" below.

## Websites

A site the manifest names can ask the wallet to connect, and once connected to trade through it:
to read what trades, and to ask the person to launch a token, buy, sell or pay a market's fees
out. Nothing else can.

- `site.ts` runs in that site's pages. It passes messages between the page and the background
  worker and reads nothing of the page. The page's side is `site-client.js` (`Dahba.available()`,
  `account()`, `connect()`, `disconnect()`, and for a connected site `tokens()`, `tradeQuote()`,
  `trade()`, `launchQuote()`, `launch()`, `payoutQuote()`, `payout()`, `unlock()`,
  `on("changed", ...)`), which a site copies.
- `background.ts` answers. `account` and `disconnect` at once; `connect` at once for a site
  already connected, and otherwise it opens the window that asks (`approve.html`, the size of the
  popup). Questions waiting for an answer are kept in `chrome.storage.session`, so the worker
  may be put to sleep under an open window. A closed window is a no.
- `approve.tsx` is that window: the site's name, the public address it would get, Cancel and
  Connect. A locked wallet asks for the password first. It reads the address from the engine's
  page (`known` in `bridge.ts`), which answers at once; the wallet's worker can take half a
  minute to answer while it reads the chain.
- A connected site gets the wallet's public address, and may read without the person being
  asked (`READS` in `sites.ts`): the tokens that trade with their markets, what the wallet holds
  of each, its public balance and its private coins (`tokens`: `coins`, `private_coins`), and
  what a trade, a launch or a payout would come to (`trade_quote`, `launch_quote`,
  `payout_quote`). The worker asks the engine's page for these on
  a line of its own (`dahba-wallet-site`), which is no screen: it does not keep the wallet open,
  and it never starts the engine's page, so a locked wallet answers "The wallet is locked."
  `unlock` opens the window for the password.
- What sends anything (`SENDS`: `trade`, `launch`, `payout`) opens the window every time, with
  what it costs line by line, the lines adding up to the total. The window closes at the press;
  the worker then has the engine send it, and the site hears how it went. A trade goes out only
  while it brings at least the site's `least`, or without one 5% less than the window showed.
- A trade the public balance does not hold is paid out of the private one where that holds it,
  and what it brings goes into the private balance in the same transaction: a buy's tokens, a
  sale's coins. The chart and the market are public; who traded is not. `trade_quote` says so
  (`private`), and the window names the balance. Such a trade takes two proofs; the window has
  them made while it is read (`swap_ahead`), so the press only sends it. The first private buy
  of a token opens its private side on one coin that stays there (`under`, "Opening fee").
  Only the named parts of a request are taken, each a short text; the engine judges the rest.
  A launch may name what the whole supply is worth at the start (`market_cap`, in coins): the
  window shows it, and one coin is all that goes into the market.
- A connected page is told `changed` when the wallet read something new or was locked or
  unlocked, at most once a second, and reads again what it shows. The worker keeps the pages
  that asked something (`chrome.storage.session`) and the engine's page tells it of changes only
  while there is one.
- The connected sites are in `chrome.storage.local` and listed in Settings with a Disconnect
  button. Making or restoring a wallet forgets them all.
- The engine's page and every message but a site's own take only the extension's own pages as
  sender: the file in a website's page counts as the extension to the browser, and it gets no
  further than `site-ask`.
- `VITE_DAHBA_SITES` (match patterns, comma separated) adds sites to a build that is tried on a
  computer, as `site-e2e.mjs` does with `http://127.0.0.1/*`. A build for the store names none.

## Build, try, test

```
web/build-engine.sh --threads     # the engine, once                    -> web/pkg, web/pkg-threads
VITE_DAHBA_NETWORK=mainnet VITE_DAHBA_NODE=wss://<node> pnpm ext:build   # -> dist-ext
#   with VITE_DAHBA_TEST_NODE=wss://<test network's node>: the "Testnet" switch in Settings
ext/pack.sh [out]                 # main network build + the store's file -> Dahba-<version>-chrome.zip
node ext/store.mjs [out]          # the store listing's pictures (sample figures)
node ext/icons.mjs                # the icons, from assets/dahba-square-logo.svg
DAHBA_BIN=../target/release node ext/e2e.mjs
DAHBA_BIN=../target/release node ext/e2e-network.mjs   # the "Testnet" switch, with a tab and the popup open
node ext/site-e2e.mjs <built folder>   # a website and the wallet; the build names http://127.0.0.1/* (see the file)
DAHBA_BIN=../target/release node ext/market-e2e.mjs   # a website that launches and trades through the wallet
```

To try it by hand: `chrome://extensions`, Developer mode on, "Load unpacked", pick `dist-ext`.
A browser knows an unpacked extension by its folder, and the wallet in it goes with the folder.

`e2e.mjs` is the whole thing on a throwaway dev network, in real browsers with the built
extension loaded: install (the tab opens), make a wallet, mine to it, start a private payment in
the popup and close the popup under it, pay from the popup and from the side panel, the wallet
locking itself on every screen, the engine's page closing and coming back, restore from the seed
phrase, and the toolbar button switched to the side panel and back. It needs Playwright's full
Chromium (`playwright install chromium`): the headless shell runs no extensions.

The version is `package.json`'s; the store takes each version once.

## Not built

A way for a connected site to ask for a payment. Any site but the launchpad: what MetaMask and
Phantom put into every page would need access to every website.
Firefox and Safari: neither has `offscreen`; the engine would run in a background page there.
