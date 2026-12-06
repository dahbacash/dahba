/**
 * Keeps the web wallet open across a refresh and a closed browser, until it is locked or was not
 * used for the time picked in Settings.
 *
 * The engine opens a wallet with its password and nothing else, and a refresh ends the engine. So
 * the password is kept in this browser's database, encrypted with a key the browser made and will
 * not hand out: a script can ask the browser to use that key, and cannot read it or take it to
 * another computer. Whoever can use this browser as its owner can therefore open the wallet while
 * it is kept open, as with any site one stays signed in to; Lock ends it at once.
 *
 * This lives in the worker with the engine. The page never gets the password back.
 */

type Store = <T>(mode: IDBTransactionMode, work: (files: IDBObjectStore) => IDBRequest<T>) => Promise<T>;
type Kept = { iv: Uint8Array<ArrayBuffer>; sealed: ArrayBuffer; used: number };

const KEY = "keep-key";
const KEPT = "keep";
/** The time of the last use is written down at most this often */
const USED_WRITTEN_EVERY = 30_000;

/** `minutes` of 0 is never; what was last used longer ago than that is no longer open */
export function due(used: number, minutes: number, now = Date.now()): boolean {
  return minutes !== 0 && now - used >= minutes * 60_000;
}

export function keeper(store: Store) {
  let written = 0;

  async function key(make: boolean): Promise<CryptoKey | undefined> {
    const kept = await store<CryptoKey | undefined>("readonly", (files) => files.get(KEY));
    if (kept || !make) return kept;
    // Not extractable: the browser uses it and never gives it out
    const made = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
    await store("readwrite", (files) => files.put(made, KEY));
    return made;
  }

  return {
    /** After the wallet was opened with `password` */
    async remember(password: string) {
      const with_ = await key(true);
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const sealed = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, with_!, new TextEncoder().encode(password));
      written = Date.now();
      await store("readwrite", (files) => files.put({ iv, sealed, used: written } satisfies Kept, KEPT));
    },

    /** The password of a wallet that is still kept open, or nothing */
    async recall(minutes: number): Promise<string | undefined> {
      const kept = await store<Kept | undefined>("readonly", (files) => files.get(KEPT));
      if (!kept) return undefined;
      const with_ = await key(false);
      if (!with_ || due(kept.used, minutes)) {
        await this.forget();
        return undefined;
      }
      try {
        return new TextDecoder().decode(await crypto.subtle.decrypt({ name: "AES-GCM", iv: kept.iv }, with_, kept.sealed));
      } catch {
        await this.forget();
        return undefined;
      }
    },

    /** The wallet was used now: the time it stays open for counts from here */
    async used(now = Date.now()) {
      if (now - written < USED_WRITTEN_EVERY) return;
      written = now;
      const kept = await store<Kept | undefined>("readonly", (files) => files.get(KEPT));
      if (kept) await store("readwrite", (files) => files.put({ ...kept, used: now } satisfies Kept, KEPT));
    },

    /** Locked: the password and the key it was kept with are gone */
    async forget() {
      await store("readwrite", (files) => files.delete(KEPT));
      await store("readwrite", (files) => files.delete(KEY));
    },
  };
}
