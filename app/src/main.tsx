import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import "./styles.css";

async function start() {
  // In a plain browser there is no backend: `pnpm dev` then runs the screens on a stand-in
  if (import.meta.env.DEV && !("__TAURI_INTERNALS__" in window)) {
    await import("./mock");
    // `?shell=web` lays the screens out as the browser wallet and the extension do, for a narrow window
    if (new URLSearchParams(location.search).get("shell") === "web") await import("../web/web.css");
  }
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      {/* `?engine=slow` is the stand-in for a browser wallet, which draws where it was while its engine starts */}
      <App startsWhereItWas={import.meta.env.DEV && new URLSearchParams(location.search).get("engine") === "slow"} />
    </StrictMode>,
  );
}

void start();
