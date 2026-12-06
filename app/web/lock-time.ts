/**
 * After how long without a press the web wallet locks. It stays open across a refresh and a
 * closed browser meanwhile (./keep). Kept in this browser.
 */

export const AUTO_LOCK = "dahba.autolock";
/** Kept for "Never": the wallet then stays open until Lock is pressed */
export const NEVER = 0;
/** The choices, in minutes */
export const AUTO_LOCK_CHOICES = [15, 60, 240, 1440, 10080, 43200, NEVER] as const;
/** A week: a wallet that is used now and then asks for its password about never, one that was left open somewhere closes by itself */
const AUTO_LOCK_AT_FIRST = 10080;

export function autoLockMinutes(): number {
  try {
    const kept = localStorage.getItem(AUTO_LOCK);
    // Nothing kept must not read as 0, which is Never
    if (kept === null || kept === "") return AUTO_LOCK_AT_FIRST;
    return (AUTO_LOCK_CHOICES as readonly number[]).includes(Number(kept)) ? Number(kept) : AUTO_LOCK_AT_FIRST;
  } catch {
    return AUTO_LOCK_AT_FIRST;
  }
}

export function setAutoLockMinutes(minutes: number) {
  try {
    localStorage.setItem(AUTO_LOCK, String(minutes));
  } catch {
    // The pick then lasts until the page closes
  }
}
