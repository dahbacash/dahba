// A stand-in for the app's backend, for working on the screens in a browser with `pnpm dev`.
// Never part of the built app: main.tsx loads it only in development, outside the app window.

import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import type { ActivityRow, Overview, Payment } from "./api";

const SOMPI = 100_000_000n;

const query = new URLSearchParams(location.search);
// With `?network=main` the addresses begin as the real network's do
const PREFIX = query.get("network") === "main" ? "dahba" : "dahbasim";
const PUBLIC = `${PREFIX}1qrxf48dgrdkjxllxczek3uweuldtan9nanzjsavk0ak9ynwn0zsayjjh7upez`;
const PRIVATE = `${PREFIX}1zw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4qw508d6qejxtdg4y5r3zarvary0c5xw7kpz6h2m9`;
// `?fee=up` raises the fee between the first quote and the first send, to see what the screen does then
let surcharge = 0n;
// `?amounts=long` gives amounts with all their decimals, as mining rewards have, and a private balance
// of billions, to see how the screens hold them
const long = query.get("amounts") === "long";
// `?wallet=none` starts without a wallet, `?password=none` with one which has no password
const wallet = {
  exists: query.get("wallet") !== "none",
  password: query.get("password") === "none" ? "" : "password",
  unlocked: false,
  public: long ? 114766666665932n : 2150n * SOMPI,
  private: long ? 840000001595303816n : 480n * SOMPI,
};
const PHRASES: Record<number, string> = {
  12: "legal winner thank year wave sausage worth useful legal winner thank yellow",
  24: "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title",
};
let phrase = PHRASES[24];
let privateAddress = PRIVATE;
let publicAddress = PUBLIC;
// `?pieces=40` shows a wallet that has mined: its private balance is in that many pieces
let pieces = Number(query.get("pieces") ?? 3);
const PIECES_PER_PAYMENT = 11;
let autoCombine = true;
let mineWith = "fastest";
let blocks = 1204;
let stopMining = false;
// ?mining=on: the app mines already when the page loads, as after newer screens arrived
let miningOn = query.get("mining") === "on";
// ?mining=resumes: the app started again for a newer version while it mined with no end
let resumes = query.get("mining") === "resumes";
if (miningOn) {
  const goesOn = setInterval(() => {
    if (!miningOn) return clearInterval(goesOn);
    void emit("mining-stats", { hashrate: 3_420_000 * (0.94 + Math.random() * 0.12), network_hashrate: 18_700_000, difficulty: 1_870_000 });
  }, 1000);
}
// What was mined in the last seconds and cannot be spent yet
let fresh = 0n;
// `?network=main` shows the screens as they are on the real network
const MAIN = query.get("network") === "main";
let counter = 0;
// `?dollars=250` is a wallet on a network with dollars, which holds that many: with `?dex=` naming a
// desk (`node test/door.local.ts` in keeper/dollars), Home is a list of coins with their worth.
// `&steps=3`: a swap or a payment of dollars takes that many transactions.
const dollarsHeld = query.get("dollars");
const MICRO = 1_000_000n;
const market = { coins: 498_700_000n * SOMPI, dollars: 62_337_500_000n, held: BigInt(Math.round(Number(dollarsHeld ?? 0) * 1e6)) };
const steps = Number(query.get("steps") ?? 1);
const micro = (amount: string): bigint => {
  const [whole, fraction = ""] = amount.split(".");
  return BigInt(whole || "0") * MICRO + BigInt(fraction.padEnd(6, "0").slice(0, 6) || "0");
};
const dollarsOf = (amount: bigint): string => {
  const fraction = (amount % MICRO).toString().padStart(6, "0").replace(/0+$/, "");
  return fraction ? `${amount / MICRO}.${fraction}` : `${amount / MICRO}`;
};
// `&pool=40`: of the market's dollars only that many were paid in and can be taken out, as in a
// market that was launched with a price and no dollars. A buy past them takes only what they cost.
const paidIn = query.has("pool") ? BigInt(Math.round(Number(query.get("pool")) * 1e6)) : null;
let taken = 0n;
/** A trade on the stand-in market: the fee is a hundredth, in dollars */
function trade(side: string, amount: string) {
  const fee = (dollars: bigint) => dollars / 100n;
  if (side === "buy") {
    let paid = sompi(amount);
    let out = market.dollars - (market.coins * market.dollars) / (market.coins + paid);
    const most = paidIn === null ? out : paidIn - taken;
    if (out > most) {
      out = most;
      paid = (market.coins * out) / (market.dollars - out) + 1n;
    }
    return { coins: paid, dollars: out - fee(out), fee: fee(out), next: { coins: market.coins + paid, dollars: market.dollars - out } };
  }
  const given = micro(amount);
  const moved = given - fee(given);
  const out = market.coins - (market.coins * market.dollars) / (market.dollars + moved);
  return { coins: out, dollars: given, fee: fee(given), next: { coins: market.coins - out, dollars: market.dollars + moved } };
}
const priceOf = (of: { coins: bigint; dollars: bigint }) => Number(of.coins) / 1e8 / (Number(of.dollars) / 1e6);
const activity: ActivityRow[] = [
  { id: id(), kind: "Received privately", type: "received_privately", direction: "in", amount: "30", private: true, time: Date.now() - 95_000 },
  { id: id(), kind: "Moved to private", type: "moved_to_private", direction: "move", amount: "450", private: true, time: Date.now() - 800_000 },
  { id: id(), kind: "Sent", type: "sent", direction: "out", amount: "12.5", private: false, time: Date.now() - 4_000_000 },
  // `?rows=plain` shows a wallet that never mined (the pictures for the browser extension's store listing)
  query.get("rows") === "plain"
    ? { id: id(), kind: "Received", type: "received", direction: "in", amount: "50", private: false, time: Date.now() - 90_000_000 }
    : { id: id(), kind: "Mined", type: "mined", direction: "in", amount: long ? "1041.66666666" : "50", private: true, time: Date.now() - 90_000_000 },
];
if (long) activity[0].amount = "14583.33333333";
// `?mined=5000` is a wallet that mines: that many rewards a tenth of a second apart, the newest
// first, with a combining every 22 seconds among them and the payments above far below
const flood = Number(query.get("mined") ?? 0);
if (flood > 0) {
  const rows: ActivityRow[] = [];
  for (let block = 0; block < flood; block += 1) {
    const time = Date.now() - 2000 - block * 100;
    rows.push({ id: id(), kind: "Mined", type: "mined", direction: "in", amount: "5.38803331", private: true, time });
    if (block % 220 === 219) rows.push({ id: id(), kind: "Combined", type: "combined", direction: "out", amount: "0.477636", private: true, time });
  }
  // The payments were made before the mining began
  for (const row of activity) row.time -= flood * 100;
  activity.unshift(...rows);
}

function id(): string {
  counter += 1;
  return counter.toString(16).padStart(4, "0").repeat(16);
}

function coins(sompi: bigint): string {
  const fraction = (sompi % SOMPI).toString().padStart(8, "0").replace(/0+$/, "");
  return fraction ? `${sompi / SOMPI}.${fraction}` : `${sompi / SOMPI}`;
}

function sompi(amount: string): bigint {
  const [whole, fraction = ""] = amount.split(".");
  return BigInt(whole || "0") * SOMPI + BigInt(fraction.padEnd(8, "0"));
}

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

// `?reading=8000` is a wallet that has the chain to read for that long after the page opens (a
// restored one), `?reading=never` one that never gets there. `&found=none` holds nothing as far as
// it has read; without it the figures are a part of what the wallet holds.
const reads = query.get("reading");
const readUntil = reads === null ? 0 : reads === "never" ? Infinity : Date.now() + Number(reads);
const isReading = () => Date.now() < readUntil;
// How far the reading is: from nothing to all of it over the time given; a wallet that never gets there stands at 43%
const readFrom = Date.now();
const readPart = () => (reads === null ? 1 : reads === "never" ? 0.43 : Math.min(1, (Date.now() - readFrom) / Number(reads)));
if (reads !== null && reads !== "never") {
  const tick = setInterval(() => (isReading() ? void emit("wallet-changed") : clearInterval(tick)), 1000);
}
if (reads !== null && reads !== "never") setTimeout(() => void emit("wallet-changed"), Number(reads) + 50);

function overview(): Overview {
  if (isReading() && query.get("found") === "none") {
    return { ...overviewNow(), total: "0", public: "0", public_spendable: "0", private: "0", private_spendable: "0", activity: [], up_to_date: false, read_part: readPart() };
  }
  return { ...overviewNow(), up_to_date: !isReading(), read_part: readPart() };
}

function overviewNow(): Overview {
  return {
    total: coins(wallet.public + wallet.private),
    public: coins(wallet.public),
    public_spendable: coins(wallet.public - 100n * SOMPI),
    private: coins(wallet.private),
    // With long amounts a part of the private balance is on its way, so both of its lines show at their longest
    private_spendable: coins(long ? wallet.private - 15155386252n : wallet.private - fresh),
    private_pieces: pieces,
    pieces_per_payment: PIECES_PER_PAYMENT,
    auto_combine: autoCombine,
    combining: false,
    public_address: publicAddress,
    private_address: privateAddress,
    activity: activity.filter((row) => row.type !== "mined" && row.type !== "combined").slice(0, 200),
    network: !MAIN ? "Local testnet" : testNetwork ? "Testnet" : "Mainnet",
    test: !MAIN,
    ...(MAIN ? { test_network: testNetwork } : {}),
    blocks,
    peers: 0,
    up_to_date: true,
  };
}

function price(payment: Payment) {
  if (payment.to !== undefined && !/^dahba[a-z]*1[qz]/.test(payment.to)) throw "That address is not valid on this network.";
  const toPrivate = payment.to === undefined ? payment.from === "public" : /^dahba[a-z]*1z/.test(payment.to);
  const fee = (payment.from === "private" || toPrivate ? sompi("0.089") : sompi("0.0002")) + surcharge;
  const amount = sompi(payment.amount);
  const available = payment.from === "public" ? wallet.public : wallet.private;
  if (amount + fee > available) throw `Not enough funds. This needs ${coins(amount + fee)} and ${coins(available)} is available.`;
  return { amount, fee, toPrivate };
}

let checkUpdates = true;
let opensWithComputer: boolean | null = query.has("starts") ? query.get("starts") === "on" : null;
let testNetwork = false;

mockWindows("main");
mockIPC(
  async (command, payload) => {
    const args = (payload ?? {}) as Record<string, unknown>;
    switch (command) {
      case "status":
        if (wallet.exists && wallet.password === "") wallet.unlocked = true;
        // `?replaces=no` is a program before 0.2.25, which has no "Forgot password?"
        return { has_wallet: wallet.exists, unlocked: wallet.unlocked, has_password: wallet.exists && wallet.password !== "", replaces: query.get("replaces") !== "no" };
      case "new_seed_phrase":
        return PHRASES[args.words as number];
      case "create_wallet":
        await pause(400);
        if (wallet.exists && args.replace !== true) throw "This computer already has a wallet.";
        phrase = args.phrase as string;
        wallet.password = args.password as string;
        wallet.exists = wallet.unlocked = true;
        return;
      case "unlock":
        await pause(400);
        if (args.password !== wallet.password) throw "Wrong password.";
        wallet.unlocked = true;
        return;
      case "lock":
        if (wallet.password !== "") wallet.unlocked = false;
        return;
      case "seed_phrase":
        if (args.password !== wallet.password) throw "Wrong password.";
        return phrase;
      case "overview":
        return overview();
      case "transactions": {
        // `?list=slow` answers after a moment, to see that the list on screen waits for it;
        // `?list=4000` after that long, as a wallet that reads the chain does
        if (query.get("list") === "slow") await pause(600);
        else if (Number(query.get("list")) > 0) await pause(Number(query.get("list")));
        if (isReading() && query.get("found") === "none") return { rows: [], more: false };
        const kinds = args.kinds as string[];
        const wanted = activity.filter((row) => kinds.length === 0 || kinds.includes(row.type));
        const limit = args.limit as number;
        return { rows: wanted.slice(0, limit), more: wanted.length > limit };
      }
      case "new_public_address":
        // Another address each time, as the real wallet gives
        publicAddress = `${PUBLIC.slice(0, -6)}${(counter += 1).toString(32).padStart(6, "q")}`;
        void emit("wallet-changed");
        return publicAddress;
      case "new_private_address":
        // Another address each time, as the real wallet gives
        privateAddress = `${PRIVATE.slice(0, -6)}${(counter += 1).toString(32).padStart(6, "q")}`;
        void emit("wallet-changed");
        return privateAddress;
      case "prove_ahead":
        return null;
      // `?lost` is a node that holds none of what was sent
      case "waits":
        return query.has("lost") ? [] : (args as { ids: string[] }).ids;
      case "quote": {
        const { amount, fee, toPrivate } = price(args as Payment);
        // A payment out of many pieces goes as several transactions: `?pieces=40` and a private amount over 300
        const transactions = (args as Payment).from === "private" && pieces > PIECES_PER_PAYMENT && amount > 300n * SOMPI ? 3 : 1;
        return { transactions, fee: coins(fee * BigInt(transactions)), total: coins(amount + fee * BigInt(transactions)), to_private: toPrivate };
      }
      case "send": {
        const payment = args as Payment;
        if (query.get("fee") === "up" && surcharge === 0n) surcharge = sompi("0.001");
        const { amount, fee, toPrivate } = price(payment);
        if (sompi(args.fee as string) < fee) throw "The network fee went up. Check the new fee and send again.";
        await pause(payment.from === "private" || toPrivate ? 2500 : 300);
        const own = payment.to === undefined;
        const kind = own ? (payment.from === "public" ? "Moved to private" : "Moved to public") : payment.from === "private" ? "Sent privately" : "Sent";
        const type = kind.toLowerCase().replaceAll(" ", "_");
        const row: ActivityRow = { id: id(), kind, type, direction: own ? "move" : "out", amount: payment.amount, private: payment.from === "private" || own, time: Date.now() };
        // A block takes it: `?land=4000` that long after the node did, `?land=never` not at all
        const land = () => {
          if (payment.from === "public") wallet.public -= amount + fee;
          else wallet.private -= amount + fee;
          if (own && payment.from === "public") wallet.private += amount;
          if (own && payment.from === "private") wallet.public += amount;
          activity.unshift(row);
          void emit("wallet-changed");
        };
        const after = query.get("land");
        if (after === null) land();
        else if (after !== "never") setTimeout(land, Number(after));
        return row.id;
      }
      case "tokens":
        return {
          // A wallet that still reads the chain shows no tokens yet, as the real one
          on: dollarsHeld !== null && !isReading(),
          network: MAIN ? "Mainnet" : "Testnet",
          first_address: PUBLIC,
          tokens: [{ id: "0".repeat(64), name: "USD Coin", ticker: "USDC", decimals: 6, price: priceOf(market), coins: coins(market.coins), in_market: dollarsOf(market.dollars), held: dollarsOf(market.held) }],
        };
      case "swap_quote": {
        const made = trade(args.side as string, args.amount as string);
        if (args.side === "sell" && made.dollars > market.held) throw `Not enough USDC: this takes ${dollarsOf(made.dollars)} and ${dollarsOf(market.held)} can be spent right now.`;
        if (args.side === "buy" && made.coins + SOMPI > wallet.public && made.coins + SOMPI > wallet.private) throw `Insufficient funds: this takes ${coins(made.coins + SOMPI)} DAH.`;
        return {
          side: args.side, ticker: "USDC", tokens: dollarsOf(made.dollars), coins: coins(made.coins), market_fee: dollarsOf(made.fee), fee_in_tokens: true,
          network_fee: coins(sompi("0.00031") * BigInt(steps)), transactions: steps, under: args.side === "buy" && market.held === 0n ? "1" : args.side === "sell" && made.dollars === market.held ? "-1" : "0",
          price_now: priceOf(market), price: Number(made.coins) / 1e8 / (Number(made.dollars) / 1e6), price_after: priceOf(made.next),
        };
      }
      case "swap": {
        const made = trade(args.side as string, args.amount as string);
        for (let done = 1; done < steps; done += 1) {
          await pause(1800);
          void emit("send-progress", { done, total: steps });
        }
        await pause(900);
        if (query.get("swap") === "refused") throw "The price moved past your limit. Nothing was traded.";
        // What the trade costs beside what it trades: the fee, and the coin that goes under the
        // first dollars held or comes back from under the last
        const beside = sompi("0.00031") * BigInt(steps) + (args.side === "buy" && market.held === 0n ? SOMPI : args.side === "sell" && made.dollars === market.held ? -SOMPI : 0n);
        // A block takes it: `?land=4000` that long after the node did, as on a real network
        const land = () => {
          Object.assign(market, made.next);
          if (args.side === "buy") {
            if (wallet.public >= made.coins + beside) wallet.public -= made.coins + beside;
            else wallet.private -= made.coins + beside;
            market.held += made.dollars;
            taken += made.dollars + made.fee;
          } else {
            wallet.public += made.coins - beside;
            market.held -= made.dollars;
            taken -= made.dollars - made.fee;
          }
          void emit("wallet-changed");
        };
        const after = query.get("land");
        if (after === null) land();
        else if (after !== "never") setTimeout(land, Number(after));
        return { id: id(), tokens: dollarsOf(made.dollars), coins: coins(made.coins) };
      }
      case "token_quote": {
        const to = (args.to as string).trim();
        if (!to.startsWith(PREFIX)) throw "That is not a Dahba address.";
        if (micro(args.amount as string) > market.held) throw `Not enough USDC: this takes ${args.amount} and ${dollarsOf(market.held)} can be spent right now.`;
        return { ticker: "USDC", network_fee: coins(sompi("0.00031") * BigInt(steps)), transactions: steps, under: micro(args.amount as string) === market.held ? "0" : "1" };
      }
      case "token_send": {
        for (let done = 1; done < steps; done += 1) {
          await pause(1800);
          void emit("send-progress", { done, total: steps });
        }
        await pause(900);
        market.held -= micro(args.amount as string);
        void emit("wallet-changed");
        return id();
      }
      case "combine": {
        if (pieces < 2) throw "There is nothing to combine: fewer than two pieces of private funds can be spent right now.";
        await pause(2500);
        const used = Math.min(pieces, PIECES_PER_PAYMENT);
        pieces -= used - 1;
        const fee = sompi("0.48");
        wallet.private -= fee;
        const combined = id();
        activity.unshift({ id: combined, kind: "Combined", type: "combined", direction: "out", amount: coins(fee), private: true, time: Date.now() });
        void emit("wallet-changed");
        return { id: combined, amount: coins((wallet.private / BigInt(pieces + used - 1)) * BigInt(used)), fee: coins(fee) };
      }
      case "set_mine_with":
        mineWith = args.with as string;
        return;
      case "set_auto_combine":
        autoCombine = args.on as boolean;
        void emit("wallet-changed");
        return;
      case "mining_key":
        return "dahbaminesim1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4qw508d6qejxtdg4y5r3zarvary0c5xw7kpz6h2m9";
      case "mine": {
        if (miningOn) throw "Already mining.";
        resumes = false;
        let total = args.blocks as number;
        if (total === 0) {
          // Until stopped: a few blocks a second
          stopMining = false;
          for (let turn = 1; !stopMining; turn += 1) {
            await pause(250);
            total += 4;
            void emit("mining-progress", { done: total, total: 0 });
            // The balance goes up with every block, and every ten seconds the newest rewards become spendable
            const reward = 4n * 104166666666n;
            wallet.private += reward;
            fresh = turn % 40 === 0 ? 0n : fresh + reward;
            void emit("wallet-changed");
            // Once a second, as the app tells it
            if (turn % 4 === 0) void emit("mining-stats", { hashrate: 3_420_000 * (0.94 + Math.random() * 0.12), network_hashrate: 18_700_000, difficulty: 1_870_000 });
          }
        } else {
          for (let done = 20; done < total; done += 20) {
            await pause(40);
            void emit("mining-progress", { done, total });
          }
        }
        blocks += total;
        fresh = 0n;
        wallet.private += 50n * SOMPI * BigInt(Math.min(total, 20));
        pieces += Math.min(total, 20);
        activity.unshift({ id: id(), kind: "Mined", type: "mined", direction: "in", amount: "50", private: true, time: Date.now() });
        void emit("wallet-changed");
        return total;
      }
      case "miner":
        return { with: mineWith, cards: ["Apple M2 Max"], card: mineWith === "processor" ? null : "Apple M2 Max", processor: "Apple M2 Max", threads: 6, of_threads: 12, algorithm: "DahbaHeavyHash", network_hashrate: 18_700_000, difficulty: 1_870_000, mining: miningOn && query.get("says") !== "nothing", resumes: resumes && !miningOn };
      case "stop_mining":
        stopMining = true;
        if (miningOn) {
          miningOn = false;
          // ?says=nothing: an app from before it said when mining is on and when it ends
          if (query.get("says") !== "nothing") void emit("mining-ended", 12);
        }
        return;
      case "update_status":
      case "check_for_update":
        // ?update=ready: a newer version is there. ?update=needed: and this one is behind the network's rules
        return {
          available: ["ready", "needed"].includes(query.get("update") ?? "") ? "9.9.9" : null,
          small: false,
          automatic: checkUpdates,
          needed: query.get("update") === "needed",
        };
      case "set_check_updates":
        checkUpdates = args.on as boolean;
        return;
      // ?starts=off or on: a computer whose app can be opened at sign-in
      case "opens_with_computer":
        return opensWithComputer;
      case "set_opens_with_computer":
        opensWithComputer = args.on as boolean;
        return;
      case "touched":
        return;
      case "set_test_network":
        testNetwork = args.on as boolean;
        void emit("wallet-changed");
        return;
      case "install_update":
        if (query.get("update") === "ready") {
          // It comes down in steps and then stays: the real app closes here and the new one opens
          for (let done = 1; done <= 10; done++) {
            await pause(400);
            void emit("update-progress", { done, total: 10 });
          }
          await pause(600_000);
        }
        throw "This is the newest version.";
      case "screens_ready":
        return;
      case "chart":
      case "explorer":
        // The app would open the page in the computer's browser; here it is only noted
        (window as unknown as { explored?: string }).explored = args.id as string;
        return;
      default:
        throw `The stand-in backend does not know "${command}".`;
    }
  },
  { shouldMockEvents: true },
);
