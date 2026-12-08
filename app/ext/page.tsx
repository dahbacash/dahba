/** A screen of the extension: the popup, the side panel or a tab. Which one is written on the page. */
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../src/App";
import { api } from "../src/api";
import "../src/styles.css";
import "../web/web.css";
import "./ext.css";
import { ConnectedSites, Locking, Tools, openTab, type Surface } from "./surface";

const surface = (document.documentElement.dataset.surface ?? "tab") as Surface;

function start() {
  // Drawn at once, before the wallet has said anything: the screen it was last on, or the wallet's
  // mark. The engine's page may be starting or busy, and a popup that waits for it is a black box
  // (the first build in the store did, for as long as a new wallet read the chain).
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <App tools={surface === "tab" ? undefined : <Tools surface={surface} />} settings={
          <>
            <Locking />
            <ConnectedSites />
          </>
        } miningKey={false} lock={false} typeAtOnce startsWhereItWas
        // A popup closes at a click beside it, and a seed phrase being typed would go with it: the steps are in a tab
        forgot={surface === "popup" ? () => void openTab("#forgot").then(() => window.close()) : undefined} />
    </StrictMode>,
  );
  if (surface === "popup") {
    // A popup closes at a click beside it, and a seed phrase being written down would go with
    // it: a wallet is made or restored in a tab
    void api
      .status()
      .then((status) => {
        if (!status.has_wallet) return openTab().then(() => window.close());
      })
      .catch(() => undefined);
  }
}

void start();
