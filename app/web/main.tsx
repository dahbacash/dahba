import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../src/App";
import "../src/styles.css";
import "./web.css";
import { AutoLock } from "./lock";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App settings={<AutoLock />} startsWhereItWas />
  </StrictMode>,
);
