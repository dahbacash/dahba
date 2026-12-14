import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../src/App";
import "../src/styles.css";
import "./web.css";
import { AutoLock } from "./lock";
import { OneTab } from "./elsewhere";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <OneTab>
      <App settings={<AutoLock />} startsWhereItWas />
    </OneTab>
  </StrictMode>,
);
