/**
 * Which network the wallet runs: the main one, or the public test network. Picked in Settings and
 * kept in this browser. Both nodes are fixed when the page is built and a pick only chooses
 * between the two, so nothing from outside can point a wallet at another node.
 */

/** The node this wallet talks to and its network */
export type Target = { network: string; node: string };

/** Where the pick is kept. The pages of one site, or of one extension, read the same storage. */
const NETWORK_PICK = "dahba.network";
const TEST_NETWORK = "testnet";

const built: Target = { network: import.meta.env.VITE_DAHBA_NETWORK ?? "mainnet", node: import.meta.env.VITE_DAHBA_NODE ?? "" };
const testNode: string = import.meta.env.VITE_DAHBA_TEST_NODE ?? "";

/** A wallet built for the main network, with the test network's node beside it, goes from one to the other */
export const canSwitch = built.network === "mainnet" && testNode !== "";

function picked(): boolean {
  try {
    return localStorage.getItem(NETWORK_PICK) === TEST_NETWORK;
  } catch {
    return false;
  }
}

/** What a start of the wallet runs */
export function target(): Target {
  return canSwitch && picked() ? { network: TEST_NETWORK, node: testNode } : built;
}

export const isTestNetwork = (running: Target) => running.network === TEST_NETWORK;

/** Keeps the pick. Whoever asked starts the wallet again, and it runs the picked network then. */
export function pickTestNetwork(on: boolean) {
  if (!canSwitch) throw new Error("This wallet has no testnet.");
  if (on) localStorage.setItem(NETWORK_PICK, TEST_NETWORK);
  else localStorage.removeItem(NETWORK_PICK);
}

/** The command of the screens that goes to the other network, and the one whose answer says which is run */
export const SET_TEST_NETWORK = "set_test_network";
export const OVERVIEW = "overview";

/** The overview, with what a wallet that can switch says about its network */
export function withNetwork(overview: unknown, running: Target): unknown {
  return canSwitch && overview && typeof overview === "object" ? { ...overview, test_network: isTestNetwork(running) } : overview;
}
