// Pull down to refresh, on a touch screen: the wallet added to a phone's home screen has no
// browser around it and so no way to load the page again, and in a browser the page itself does
// not scroll, so the browser's own pull never starts. A finger that drags down from the top of
// what it is on brings the coin down with it; let go past the mark and the page is loaded again.
//
// It is the page's own and not a part of the screens: it works on every screen, the locked one
// and the one that says the wallet is open elsewhere too, whatever state the screens are in.
import logo from "./logo.svg";
import { makingAny } from "./onway";

/**
 * Whether the page has it: the wallet as a page in a browser, on anything with a touch screen.
 * Not the extension (its popup is no page to load again) and not the desktop app.
 */
export const PULLS: boolean = (() => {
  try {
    return __WEB__ && location.protocol !== "chrome-extension:" && matchMedia("(any-pointer: coarse)").matches;
  } catch {
    return false;
  }
})();

/** How far the coin has come down when letting go loads the page again, in points */
const READY = 70;
/** The farthest it comes */
const MOST = 120;
/** The coin follows the finger at this part of its way: a pull feels held back */
const HELD_BACK = 0.5;
/** A finger has to go this far before its way is read as a pull, a scroll or a swipe */
const DECIDES_AFTER = 8;

export function pullToRefresh() {
  const mark = document.createElement("div");
  mark.className = "pull";
  mark.setAttribute("aria-hidden", "true");
  const coin = document.createElement("div");
  coin.className = "pull-coin";
  const face = document.createElement("img");
  face.src = logo;
  face.alt = "";
  face.draggable = false;
  coin.append(face, document.createElement("span"));
  mark.append(coin);
  const show = () => {
    if (!mark.isConnected) document.body.append(mark);
  };

  /** Where the finger went down, while its way may still be a pull */
  let from: { x: number; y: number } | null = null;
  /** Whether its way is a pull: from then on the page under it does not scroll */
  let pulling = false;
  let pulled = 0;
  /** Let go past the mark: the page is on its way */
  let going = false;

  const draw = () => {
    mark.style.setProperty("--pulled", `${pulled}px`);
    mark.style.setProperty("--part", String(Math.min(1, pulled / READY)));
    mark.classList.toggle("ready", pulled >= READY);
  };
  const back = () => {
    from = null;
    pulling = false;
    pulled = 0;
    mark.classList.remove("held");
    draw();
  };
  /** Whether everything the finger is on stands at its top: a list that was scrolled down scrolls back first */
  const atTop = (target: Element) => {
    for (let node: Element | null = target; node && node !== document.documentElement; node = node.parentElement) {
      if (node.scrollTop > 0) return false;
    }
    return true;
  };

  document.addEventListener(
    "touchstart",
    (event: TouchEvent) => {
      if (going || event.touches.length !== 1) return back();
      const target = event.target instanceof Element ? event.target : null;
      // Not in a window over the page (a pull there would look like pushing it away), not in a box
      // that is typed into, and not while a payment is being made, which a new page would cut off
      if (!target || document.querySelector("dialog[open]") || target.closest("input, textarea, select") || makingAny() || !atTop(target)) return;
      from = { x: event.touches[0].clientX, y: event.touches[0].clientY };
      pulling = false;
    },
    { passive: true },
  );
  document.addEventListener(
    "touchmove",
    (event: TouchEvent) => {
      if (!from) return;
      if (event.touches.length !== 1) return back();
      const down = event.touches[0].clientY - from.y;
      const across = Math.abs(event.touches[0].clientX - from.x);
      if (!pulling) {
        if (down < DECIDES_AFTER && across < DECIDES_AFTER) return;
        // Up, or more across than down: a scroll or a swipe, and none of this
        if (down <= 0 || across > down) return back();
        pulling = true;
        show();
        mark.classList.add("held");
      }
      // The page under the finger stays where it is
      if (event.cancelable) event.preventDefault();
      pulled = Math.min(MOST, Math.max(0, down) * HELD_BACK);
      draw();
    },
    { passive: false },
  );
  const letGo = (event: Event) => {
    if (!from) return;
    if (!pulling || pulled < READY || event.type === "touchcancel") return back();
    from = null;
    going = true;
    mark.classList.remove("held");
    mark.classList.add("going");
    // Once the coin is seen to turn: a page that came back at once would look as if nothing happened
    requestAnimationFrame(() => setTimeout(() => location.reload(), 350));
  };
  document.addEventListener("touchend", letGo);
  document.addEventListener("touchcancel", letGo);
}
