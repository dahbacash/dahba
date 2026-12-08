/**
 * The desk of each network, by the name the wallet gives the network: the server that says where
 * dollars are paid in and what paying them out costs (see `dollars.ts`). A file of its own, because
 * the builds read it too: a page may talk to its node and to these, and to nothing else.
 */
export const DESKS: Record<string, string> = {
  Mainnet: "https://dex.dahba.cash",
};
