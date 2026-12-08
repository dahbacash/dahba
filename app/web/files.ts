/**
 * Where the web wallet keeps its files in this browser's own database (IndexedDB). The worker
 * reads and writes them for the engine; the page only ever looks whether the wallet file is there.
 */
export const DATABASE = "dahba-wallet";
export const STORE = "files";
/** The wallet file's name, as the engine asks for it */
export const WALLET = "wallet";
