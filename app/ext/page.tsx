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

async function start() {
  if (surface === "popup") {
    // A popup closes at a click beside it, and a seed phrase being written down would go with
    // it: a wallet is made or restored in a tab
    const status = await api.status().catch(() => undefined);
    if (status && !status.has_wallet) {
      await openTab();
      return window.close();
    }
  }
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <App tools={surface === "tab" ? undefined : <Tools surface={surface} />} settings={
          <>
            <Locking />
            <ConnectedSites />
          </>
        } miningKey={false} lock={false} typeAtOnce />
    </StrictMode>,
  );
}

void start();
