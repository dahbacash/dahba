/**
 * Where the web wallet keeps its files in this browser's own database (IndexedDB). The worker
 * reads and writes them for the engine; the page only ever looks whether the wallet file is there.
 */
export const DATABASE = "dahba-wallet";
export const STORE = "files";
/** The wallet file's name, as the engine asks for it */
export const WALLET = "wallet";
/**
 * Which tab's engine may write: the name of the one that started last (see `one tab runs the
 * wallet` in bridge.ts). An engine that finds another name here saves nothing more.
 */
export const OWNER = "engine-owner";
