import { useSyncExternalStore, type ReactNode } from "react";
import logo from "../src/logo.svg";
import { comeHere, watch, where } from "./tabs";

/**
 * The wallet's screens in the tab that runs the wallet, and in every other tab of it one line and
 * one button (see ./tabs). While the tab that has the wallet finishes what it was asked, a bar
 * runs in place of the button and the wallet comes by itself.
 */
export function OneTab({ children }: { children: ReactNode }) {
  const place = useSyncExternalStore(watch, where);
  if (place === "starting" || place === "here") return children;
  const busy = place === "busy";
  return (
    <div className="center">
      <div className="box">
        <div className="hero">
          <img src={logo} alt="" />
          <h1>Dahba is open in another tab</h1>
        </div>
        <div className="foot">
          {busy ? (
            <>
              <p className="note">Waiting for the other tab to finish.</p>
              <div className="bar running">
                <i />
              </div>
            </>
          ) : (
            <button className="btn primary wide big" onClick={comeHere}>
              Use here
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
