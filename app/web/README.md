# The Dahba wallet for browsers

The desktop app's screens, in a web page, for a phone or a computer. No mining and no node of its
own: it talks to a Dahba node over a WebSocket (wRPC, Borsh encoding).

- `../src` has the screens, shared with the desktop app. `__WEB__` marks the few differences:
  no Network place, and the password is required.
- `bridge.ts`, `core.ts`, `event.ts` stand in for the desktop shell, so the screens ask the same
  commands and hear the same events.
- `worker.ts` runs the wallet engine in a worker of the page. The seed phrase and the keys never
  leave that worker; what it saves goes into the browser's own database (IndexedDB), already
  encrypted with the password.
- `../../wallet/web` is the engine: the wallet of the desktop app (`wallet/dahba`) and the node's
  wRPC client, built as WebAssembly.
- `tabs.ts` keeps the engine to one tab at a time. Two tabs would be two engines over the same
  saved wallet, each writing over the other's files. The tab that is looked at runs the wallet:
  it asks the tab that has it to let go, which finishes the work its screens asked for (a payment
  being proven, a swap; `READS` in `bridge.ts` names what is no work), saves, stops its engine and says "Dahba is open in another tab" with a "Use here"
  button. A tab that does not answer has the lock taken from it after two seconds. The worker
  guards every write a second time (`OWNER` in `files.ts`). The extension has one engine page by
  design and uses none of this.
- `web.css` is the phone layout.

## Build

```
web/build-engine.sh            # the engine every browser runs            -> web/pkg
web/build-engine.sh --threads  # also the one that proves on many cores   -> web/pkg-threads
VITE_DAHBA_NETWORK=mainnet VITE_DAHBA_NODE=wss://<node> VITE_DAHBA_TEST_NODE=wss://<test network's node> pnpm web:build   # -> dist-web
```

The first needs `wasm-pack`, Rust's `wasm32-unknown-unknown` target and LLVM's clang (Homebrew's
`llvm`; Apple's has no WebAssembly target). The second needs Rust nightly with `rust-src`.
Without `web/pkg-threads` the page still works, on one core.

`dist-web` is a folder of plain files for any host. `_headers` in it lists the headers the pages
must be served with (the format Cloudflare Pages and Netlify read):

- A content security policy under which only the site's own files run and the page connects to
  nothing but its node, the server dollars come in and go out at, and Dahba's own server it reports to while "Share diagnostics" is on in Settings (both in `../src/desks.ts`; what is reported and what never is: `../src/diagnostics.ts`). No third-party script, font or counter is loaded, and none can be.
- Cross-origin isolation (the two `Cross-Origin-…-Policy` headers). With it the browser lets the
  page share memory between workers, and proofs use several cores. Without it, or in a browser
  that refuses (an app's built-in browser on Android, for one), the page runs the one-core engine.

The network and the node are fixed when the page is built. A released page takes no node from
its address, so a link cannot point somebody's wallet at another node.

A page built for the main network with `VITE_DAHBA_TEST_NODE` has a switch in Settings,
"Testnet" (`network.ts`). The pick is kept in the browser and the page starts again on it: the
same wallet, read from the test network's chain into a file of its own. The page may talk to the
two nodes it was built with and to nothing else. Without the variable there is no switch.

## Try it

```
pnpm web:dev       # http://localhost:1430/web.html?network=devnet&node=ws://127.0.0.1:27610
pnpm web:preview   # the built page with the real headers, http://localhost:1431/web.html
DAHBA_BIN=../target/release node web/e2e.mjs [chromium|webkit] [--single]
DAHBA_BIN=../target/release node web/e2e-network.mjs   # the "Testnet" switch, in a real browser
node web/habits.mjs                                    # what a browser's user expects of a page
node e2e/pressable.mjs                                 # nothing lies over a button, on every place and window
node e2e/estimate.mjs                                  # what the Mining page says a mining earns stays within what the chain pays
```

`e2e.mjs` also opens the wallet in a second tab: one engine runs, "Use here" brings it back, a
payment sent from one tab is finished before the other takes over, and a tab opened behind
another leaves it alone.

`habits.mjs` is run before the web wallet or the extension goes out, also when only the screens
changed. The screens were made for the desktop window first, and a desktop window has no Back
button, no password keeper, no phone keyboard and no offer to translate the page. The test checks
in real browsers, on the stand-in backend and in under a minute, that text is marked with the
mouse, that Back and Forward go between the wallet's places and close a window, that a refresh
keeps the place, that the boxes tell a browser what they hold, that a short or zoomed window cuts
nothing off. A new box to type into, link, place, window or thing to press gets its check there.

`e2e.mjs` is the whole thing on a throwaway dev network: it starts a node and a miner, builds and
serves the page, and drives real browsers through making a wallet, mining to it, the four kinds
of payment, and restoring from the seed phrase. Last it opens the page from a host that sends
none of the headers, where the one-core engine has to start by itself. It prints how long the
proofs and the restore took. `?single` on the page's address forces the one-core engine.

## What the node must offer

One wRPC Borsh port (main network: 27110), reachable as `wss://` (a page served over https may
only open encrypted sockets, so the node sits behind something that ends TLS), started with
`--utxoindex`, keeping every block (`--archival`) until wallets can start from a pruned chain
(DESIGN.md, "Not done yet"). The wallet uses these calls: `getBlockDagInfo`, `getSink`,
`getSinkBlueScore`, `getBlock`, `getVirtualChainFromBlockV2`, `getShieldedFrontier`,
`getServerInfo`, `getWalletChain` and `getWalletSkip` (a node that lacks the last two is read
the older way),
`getUtxosByAddresses`, `getFeeEstimate`, `submitTransaction`, and the notification of a changed
virtual DAA score.
