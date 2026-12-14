// The camera in Send: it reads the QR code of an address, so that nobody types one on a phone.
import { useEffect, useRef, useState } from "react";

/**
 * Whether Send has the camera button: the wallet as a page in a browser, on a phone or a tablet
 * (anything with a touch screen). Known from the first frame, with nothing asked: a computer's
 * browser cannot say whether it has a camera without asking for it. The desktop app and the
 * extension have none: their windows may not open a camera.
 */
export const SCANS: boolean = (() => {
  try {
    return __WEB__ && location.protocol !== "chrome-extension:" && typeof navigator.mediaDevices?.getUserMedia === "function" && matchMedia("(any-pointer: coarse)").matches;
  } catch {
    return false;
  }
})();

/**
 * The address in what a code said. Most codes are the address alone. A payment link names it
 * after its first word ("solana:<address>?amount=1", "ethereum:<address>@8453"), and one for a
 * token names the receiver as `address=` ("ethereum:<token>@8453/transfer?address=<receiver>").
 * Empty for what cannot be an address at all: the camera then goes on looking.
 */
export function addressIn(read: string): string {
  let text = read.trim();
  const link = /^[a-z][a-z0-9+.-]*:(?!\/\/)(.+)$/i.exec(text);
  if (link) {
    const rest = link[1];
    const receiver = /\/transfer\?(?:.*&)?address=([^&]+)/.exec(rest);
    text = receiver ? receiver[1] : rest.split(/[?@/]/)[0].replace(/^pay-/, "");
  }
  return /^[A-Za-z0-9]{20,200}$/.test(text) ? text : "";
}

/** Reads the code in the camera's picture as it is now, or finds none */
type Reader = (picture: HTMLVideoElement) => Promise<string | null>;

/** The longer side of the picture a code is looked for in, in points: enough for a code that fills a third of it */
const LOOKED_AT = 800;
/** The wait between two looks, in milliseconds */
const LOOKS_EVERY = 120;

/** The reader that comes with the page, for a browser that has none */
async function ownReader(): Promise<Reader> {
  const { readQr } = await import("./qr-read");
  const canvas = document.createElement("canvas");
  const context = canvas.getContext("2d", { willReadFrequently: true });
  return async (picture) => {
    if (!context) return null;
    const scale = Math.min(1, LOOKED_AT / Math.max(picture.videoWidth, picture.videoHeight));
    const width = Math.round(picture.videoWidth * scale);
    const height = Math.round(picture.videoHeight * scale);
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
    context.drawImage(picture, 0, 0, width, height);
    // Dark on light, and light on dark as a wallet with a dark screen may draw it
    return readQr(context.getImageData(0, 0, width, height).data, width, height, { inversionAttempts: "attemptBoth" })?.data || null;
  };
}

type Detector = { detect: (picture: HTMLVideoElement) => Promise<{ rawValue: string }[]> };
type DetectorMaker = { new (options: { formats: string[] }): Detector; getSupportedFormats: () => Promise<string[]> };

/** The browser's own reader where it has one that reads QR codes (Chrome on Android), or the page's */
async function reader(): Promise<Reader> {
  const Native = (globalThis as { BarcodeDetector?: DetectorMaker }).BarcodeDetector;
  try {
    if (Native && (await Native.getSupportedFormats()).includes("qr_code")) {
      const detector = new Native({ formats: ["qr_code"] });
      let own: Reader | null = null;
      return async (picture) => {
        if (own) return own(picture);
        try {
          return (await detector.detect(picture))[0]?.rawValue || null;
        } catch {
          // A reader that is there and does not work (a phone without its maker's services)
          own = await ownReader();
          return own(picture);
        }
      };
    }
  } catch {
    // The same
  }
  return ownReader();
}

/** Why there is no picture, in words for whoever holds the phone */
function why(error: unknown): string {
  const name = error instanceof Error ? error.name : "";
  if (name === "NotAllowedError" || name === "SecurityError") return "The camera is turned off for this page. Allow it in the browser's settings, then try again.";
  if (name === "NotFoundError" || name === "OverconstrainedError") return "No camera found.";
  if (name === "NotReadableError" || name === "AbortError") return "The camera is in use by another app.";
  return "The camera could not be started.";
}

/**
 * The camera's picture in the place of a window's form, until a code is read (`onRead`, with the
 * address in it) or it is given up (`onClose`: its Cancel, Escape, the browser's Back, or the page
 * going out of sight). It lies over the form and is as large, so the window keeps its size. The
 * camera is on only while this is on screen.
 */
export function Scan({ onRead, onClose }: { onRead: (address: string) => void; onClose: () => void }) {
  const view = useRef<HTMLDivElement>(null);
  const picture = useRef<HTMLVideoElement>(null);
  const [error, setError] = useState("");
  // What is called is what the form says now, whenever the code is read
  const heard = useRef({ onRead, onClose });
  heard.current = { onRead, onClose };

  useEffect(() => {
    let over = false;
    let camera: MediaStream | null = null;
    let next = 0;
    const off = () => camera?.getTracks().forEach((track) => track.stop());
    void (async () => {
      try {
        camera = await navigator.mediaDevices.getUserMedia({ audio: false, video: { facingMode: { ideal: "environment" }, width: { ideal: 1280 }, height: { ideal: 720 } } });
      } catch (refused) {
        if (!over) setError(why(refused));
        return;
      }
      const shown = picture.current;
      // Given up while the browser was asking
      if (over || !shown) return off();
      shown.srcObject = camera;
      // The picture starts by itself (`autoPlay`); this asks once more for a browser that waits to
      // be asked. Nothing waits for its answer: the looking starts when there is a picture.
      void shown.play().catch(() => undefined);
      const read = await reader().catch(() => null);
      if (over) return;
      if (!read) return setError("The camera could not be started.");
      const look = async () => {
        const said = shown.readyState >= 2 && shown.videoWidth > 0 ? await read(shown).catch(() => null) : null;
        if (over) return;
        const address = said ? addressIn(said) : "";
        if (address) return heard.current.onRead(address);
        next = window.setTimeout(look, LOOKS_EVERY);
      };
      void look();
    })();
    return () => {
      over = true;
      clearTimeout(next);
      off();
    };
  }, []);

  useEffect(() => {
    // The phone's keyboard goes: the box that was typed into is under the picture now
    (document.activeElement as HTMLElement | null)?.blur?.();
    view.current?.focus();
    // Escape and the browser's Back give up the camera, and the window stays. The window hears of
    // neither: this is asked before it.
    const back = (event: Event) => {
      event.preventDefault();
      event.stopPropagation();
      heard.current.onClose();
    };
    // A camera is never left on behind another tab or app
    const hidden = () => document.hidden && heard.current.onClose();
    document.addEventListener("cancel", back, true);
    document.addEventListener("visibilitychange", hidden);
    return () => {
      document.removeEventListener("cancel", back, true);
      document.removeEventListener("visibilitychange", hidden);
    };
  }, []);

  return (
    <div ref={view} className="scan-view" tabIndex={-1}>
      <div className="scan-picture">
        <video ref={picture} muted playsInline autoPlay aria-label="The camera's picture" />
        {error && <p className="note error">{error}</p>}
      </div>
      <div className="foot">
        <button type="button" className="btn wide big" onClick={onClose}>
          Cancel
        </button>
      </div>
    </div>
  );
}
