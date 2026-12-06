/**
 * What the extension keeps besides the wallet: after how long without a press it locks. The
 * screens and the engine's page are pages of one extension, so they read the same storage.
 */

export const AUTO_LOCK = "dahba.autolock";
/** Kept for "Never": the wallet then stays open until Lock is pressed or the browser closes */
export const NEVER = 0;
/** The choices, in minutes */
export const AUTO_LOCK_CHOICES = [1, 5, 15, 60, 240, 480, 1440, 10080, NEVER] as const;
const AUTO_LOCK_AT_FIRST = 15;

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

/** Whether a wallet last used at `active` is due to be locked now */
export function lockDue(active: number, now = Date.now()): boolean {
  const minutes = autoLockMinutes();
  return minutes !== NEVER && now - active >= minutes * 60_000;
}

export function setAutoLockMinutes(minutes: number) {
  try {
    localStorage.setItem(AUTO_LOCK, String(minutes));
  } catch {
    // The pick then lasts until the engine's page closes
  }
}
