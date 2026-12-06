import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import "./styles.css";

async function start() {
  // In a plain browser there is no backend: `pnpm dev` then runs the screens on a stand-in
  if (import.meta.env.DEV && !("__TAURI_INTERNALS__" in window)) {
    await import("./mock");
  }
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}

void start();
