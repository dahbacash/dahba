/**
 * The desk of each network, by the name the wallet gives the network: the server that says where
 * dollars are paid in and what paying them out costs (see `dollars.ts`). A file of its own, because
 * the builds read it too: a page may talk to its node and to these, and to nothing else.
 */
export const DESKS: Record<string, string> = {
  Mainnet: "https://dex.dahba.cash",
};

/**
 * Where the app reports what it did and what failed, while "Share diagnostics" is on in Settings
 * (see `diagnostics.ts`). The builds read it as they read the desks: it is the one more place a page
 * may talk to.
 */
export const DIAGNOSTICS = "https://diagnostics.dahba.cash";
