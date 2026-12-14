// The reader of QR codes for a browser that has none of its own. The file sets `jsQR` on the page
// (it is written for a script tag); this gives it a name and a type. Loaded only when the camera
// is opened: see `scan.tsx`.
import "./vendor/jsQR.js";

type Read = (points: Uint8ClampedArray, width: number, height: number, options?: { inversionAttempts?: "dontInvert" | "onlyInvert" | "attemptBoth" | "invertFirst" }) => { data: string } | null;

export const readQr = (globalThis as unknown as { jsQR: Read }).jsQR;
