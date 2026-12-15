// A stand-in for the app's backend, for working on the screens in a browser with `pnpm dev`.
// Never part of the built app: main.tsx loads it only in development, outside the app window.

import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import type { ActivityRow, Overview, Payment } from "./api";

const SOMPI = 100_000_000n;

const query = new URLSearchParams(location.search);
// With `?network=main` the addresses begin as the real network's do
const PREFIX = query.get("network") === "main" ? "dahba" : "dahbasim";
// `?first=<letters>` gives the wallet's first public address another ending: checks that run side
// by side against one stand-in desk and pay in to it have an address each
const ENDING = (query.get("first") ?? "").replace(/[^a-z0-9]/g, "").slice(0, 6);
const PUBLIC = `${PREFIX}1qrxf48dgrdkjxllxczek3uweuldtan9nanzjsavk0ak9ynwn0zsayjjh7upez`.slice(0, ENDING ? -ENDING.length : undefined) + ENDING;
const PRIVATE = `${PREFIX}1zw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4qw508d6qejxtdg4y5r3zarvary0c5xw7kpz6h2m9`;
// `?fee=up` raises the fee between the first quote and the first send, to see what the screen does then
let surcharge = 0n;
// `?amounts=long` gives amounts with all their decimals, as mining rewards have, and a private balance
// of billions, to see how the screens hold them
const long = query.get("amounts") === "long";
// `?wallet=none` starts without a wallet, `?password=none` with one which has no password.
// `?public=5` is a wallet with that many coins in its public balance, and most of them private.
const wallet = {
  exists: query.get("wallet") !== "none",
  password: query.get("password") === "none" ? "" : "password",
  unlocked: false,
  public: long ? 114766666665932n : query.has("public") ? BigInt(Math.round(Number(query.get("public")) * 1e8)) : 2150n * SOMPI,
  private: long ? 840000001595303816n : 480n * SOMPI,
};
// Each ask for a new wallet's words gets other words, as from the real wallet
const PHRASES = [
  "legal winner thank year wave sausage worth useful legal winner thank yellow",
  "letter advice cage absurd amount doctor acoustic avoid letter advice cage above",
];
let phrasesAsked = 0;
let phrase = PHRASES[0];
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
// `?earns=1.79487291,3.5,0.9,5.65` is a program that measures the mining itself and says: what a
// block pays, the blocks a second it finds, the part of them that is paid, coins a second. Without
// it the stand-in is a program that says none of that (0.2.57 and older).
// `?payouts=2430.5` gives the wallet rewards of that size, as where rewards are added up on the chain.
const says = (query.get("earns") ?? "").split(",").filter(Boolean).map(Number);
const measured = says.length === 4 ? { reward: says[0], finds: says[1], kept: says[2], earns: says[3] } : {};
if (miningOn) {
  const goesOn = setInterval(() => {
    if (!miningOn) return clearInterval(goesOn);
    void emit("mining-stats", { hashrate: 3_420_000 * (0.94 + Math.random() * 0.12), network_hashrate: 18_700_000, difficulty: 1_870_000, ...measured });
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
// `&private=40`: that many of them are in the private part
const dollarsPrivate = BigInt(Math.round(Number(query.get("private") ?? 0) * 1e6));
const market = { coins: 498_700_000n * SOMPI, dollars: 62_337_500_000n, held: BigInt(Math.round(Number(dollarsHeld ?? 0) * 1e6)), private: dollarsPrivate };
// `&parts=none`: an engine from before tokens had a private side in the apps, which names no parts
const namesParts = query.get("parts") !== "none";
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
/**
 * Whether a trade goes straight out of the private balance, as the wallet makes it: the public
 * balance does not hold it and the private one holds all of it. A buy is then paid by the private
 * coins, and the dollars it buys go into the private part; a sale's dollars leave the private
 * part alone, and the coins they sell for go into the private balance.
 */
const straightOf = (side: string, made: { coins: bigint; dollars: bigint }) =>
  side === "buy" ? made.coins + SOMPI > wallet.public && made.coins + SOMPI <= wallet.private : made.dollars > market.held - market.private && made.dollars <= market.private;
const activity: ActivityRow[] = [
  { id: id(), kind: "Received privately", type: "received_privately", direction: "in", amount: "30", private: true, time: Date.now() - 95_000 },
  { id: id(), kind: "Moved to private", type: "moved_to_private", direction: "move", amount: "450", private: true, time: Date.now() - 800_000 },
  { id: id(), kind: "Sent", type: "sent", direction: "out", amount: "12.5", private: false, time: Date.now() - 4_000_000 },
  // `?rows=plain` shows a wallet that never mined (the pictures for the browser extension's store listing)
  query.get("rows") === "plain"
    ? { id: id(), kind: "Received", type: "received", direction: "in", amount: "50", private: false, time: Date.now() - 90_000_000 }
    : { id: id(), kind: "Mined", type: "mined", direction: "in", amount: long ? "1041.66666666" : "50", private: true, time: Date.now() - 90_000_000 },
];
// A wallet with dollars has their lines too: a deposit, a swap for them and one out of them
if (dollarsHeld !== null) {
  activity.splice(
    1,
    0,
    { id: id(), kind: "Swapped", type: "swapped", direction: "swap", amount: "1250.5", private: false, time: Date.now() - 400_000, paid: { amount: "0.16", asset: "USDC" } },
    { id: id(), kind: "Swapped", type: "swapped", direction: "swap", amount: "12.5", private: false, time: Date.now() - 600_000, asset: "USDC", paid: { amount: "100020.00031" } },
    { id: id(), kind: "Received", type: "received", direction: "in", amount: "250", private: false, time: Date.now() - 700_000, asset: "USDC" },
  );
}
if (long) activity[0].amount = "14583.33333333";
// `?memos=shown`: the payment received privately came with a note, in another script and with a link in it
if (query.get("memos") === "shown") activity[0].memo = "For the pizza on Friday, thanks! \u0645\u0631\u062d\u0628\u0627 https://example.com/claim";
// `?mined=5000` is a wallet that mines: that many rewards a tenth of a second apart, the newest
// first, with a combining every 22 seconds among them and the payments above far below
const flood = Number(query.get("mined") ?? 0);
if (flood > 0) {
  const rows: ActivityRow[] = [];
  for (let block = 0; block < flood; block += 1) {
    const time = Date.now() - 2000 - block * 100;
    rows.push({ id: id(), kind: "Mined", type: "mined", direction: "in", amount: query.get("payouts") ?? "5.38803331", private: true, time });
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
const holdsAfter = Number(query.get("holds") ?? 0) || 0;
let holdsAsked: number | null = null;

// `?reading=8000` is a wallet that has the chain to read for that long after the page opens (a
// restored one), `?reading=never` one that never gets there. `&found=none` holds nothing as far as
// it has read; without it the figures are a part of what the wallet holds.
// `&counting=0.01` is a wallet that still counts the coins it mined long ago behind the screens,
// that far along: it follows the chain, so its status line says the network's name
const counting = query.get("counting");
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
  return { ...overviewNow(), up_to_date: !isReading(), read_part: readPart(), ...(counting === null ? {} : { checking_part: Number(counting) }) };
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

/** As the wallet says it of a note to an address that is not a private one */
const MEMO_IN_PUBLIC = "A note goes only with a payment to a private address. Anybody could read it on a public one.";

function price(payment: Payment) {
  if (payment.to !== undefined && !/^dahba[a-z]*1[qz]/.test(payment.to)) throw "That address is not valid on this network.";
  const toPrivate = payment.to === undefined ? payment.from === "public" : /^dahba[a-z]*1z/.test(payment.to);
  if (payment.memo?.trim() && !toPrivate) throw MEMO_IN_PUBLIC;
  const fee = (payment.from === "private" || toPrivate ? sompi("0.089") : sompi("0.0002")) + surcharge;
  const amount = sompi(payment.amount);
  const held = payment.from === "public" ? wallet.public : wallet.private;
  // A payment to an address comes out of both balances: what the one it leaves from lacks, the
  // other sends over first, in a transaction of its own
  const brings = payment.to !== undefined && amount + fee > held;
  const all = fee + (brings ? sompi("0.089") : 0n);
  const available = payment.to === undefined ? held : wallet.public + wallet.private;
  if (amount + all > available) throw `Not enough funds. This needs ${coins(amount + all)} and ${coins(available)} is available.`;
  return { amount, fee: all, toPrivate, brings: brings ? amount + fee - held : 0n };
}

let checkUpdates = true;
/** ?update=small: how many newer screens were offered (`window.offerScreens()` offers one more), and how many were taken */
let smallOffered = query.get("update") === "small" ? 1 : 0;
let smallTaken = 0;
if (query.get("update") === "small") {
  (window as unknown as { offerScreens?: () => void }).offerScreens = () => {
    smallOffered += 1;
    void emit("update-changed");
  };
}
let opensWithComputer: boolean | null = query.has("starts") ? query.get("starts") === "on" : null;
let testNetwork = false;

// `?engine=slow`: the wallet's first answer takes three seconds, as an engine that starts anew at
// every load of a page in a browser does. main.tsx then draws the screen the wallet was last on meanwhile.
const engineUp = new Promise<void>((up) => setTimeout(up, query.get("engine") === "slow" ? 3000 : 0));

mockWindows("main");
mockIPC(
  async (command, payload) => {
    const args = (payload ?? {}) as Record<string, unknown>;
    switch (command) {
      case "status":
        await engineUp;
        if (wallet.exists && wallet.password === "") wallet.unlocked = true;
        // `?replaces=no` is a program before 0.2.25, which has no "Forgot password?"; `?memos=no` one before 0.2.70, which sends no notes
        return {
          has_wallet: wallet.exists,
          unlocked: wallet.unlocked,
          has_password: wallet.exists && wallet.password !== "",
          replaces: query.get("replaces") !== "no",
          memos: query.get("memos") !== "no",
        };
      case "new_seed_phrase":
        return PHRASES[phrasesAsked++ % PHRASES.length];
      case "create_wallet":
        await pause(400);
        if (wallet.exists && args.replace !== true) throw "This computer already has a wallet.";
        phrase = args.phrase as string;
        wallet.password = args.password as string;
        wallet.exists = wallet.unlocked = true;
        return;
      case "unlock":
        // `?unlock=3000`: the password takes that long to open the wallet
        await pause(Number(query.get("unlock") ?? 400));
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
      case "swap_ahead":
        // How often a swap's proof was asked for ahead of its press, for a check to read
        (window as unknown as { swapsAhead?: number }).swapsAhead = ((window as unknown as { swapsAhead?: number }).swapsAhead ?? 0) + 1;
        return null;
      case "token_prove_ahead":
      case "token_coins_ahead":
      case "warm_up":
      case "prove_ahead":
        return null;
      // How long a private payment's parts took, as a browser's engine counts them: the stand-in
      // makes no proofs, and says what one would
      case "took":
        return { proofs: 1200, blocks: 0, key: 2500, proof: 1900, cores: [25, 26, 60, 61] };
      // `?lost` is a node that holds none of what was sent
      case "waits":
        return query.has("lost") ? [] : (args as { ids: string[] }).ids;
      case "quote": {
        const { amount, fee, toPrivate, brings } = price(args as Payment);
        // A payment out of many pieces goes as several transactions: `?pieces=40` and a private amount over 300
        const pieced = (args as Payment).from === "private" && pieces > PIECES_PER_PAYMENT && amount > 300n * SOMPI ? 3 : 1;
        // What the other balance sends over first is one more, and its fee is in `fee` already
        const [transactions, fees] = brings > 0n ? [2, fee] : [pieced, fee * BigInt(pieced)];
        return { transactions, fee: coins(fees), total: coins(amount + fees), to_private: toPrivate, ...(brings > 0n ? { brings: coins(brings) } : {}) };
      }
      case "send": {
        const payment = args as Payment;
        if (query.get("fee") === "up" && surcharge === 0n) surcharge = sompi("0.001");
        const { amount, fee, toPrivate, brings } = price(payment);
        if (sompi(args.fee as string) < fee) throw "The network fee went up. Check the new fee and send again.";
        // `?making=3000` is a payment that takes that long to make; `?send=refused` one the node turns down
        await pause(query.has("making") ? Number(query.get("making")) : payment.from === "private" || toPrivate ? 2500 : 300);
        if (query.get("send") === "refused") throw "The node did not take the payment. Nothing left your wallet.";
        const own = payment.to === undefined;
        // `?send=partly` is a payment in three transactions of which the node takes the first alone
        if (query.get("send") === "partly") {
          const part = amount / 3n;
          const first: ActivityRow = { id: id(), kind: "Sent privately", type: "sent_privately", direction: "out", amount: coins(part), private: true, time: Date.now() };
          void emit("send-progress", { done: 1, total: 3, paid: coins(part), id: first.id });
          await pause(100);
          wallet.private -= part + fee;
          activity.unshift(first);
          void emit("wallet-changed");
          throw `${coins(part)} DAH of ${coins(amount)} DAH was sent. ${coins(amount - part)} DAH was not sent: The node did not take the payment.`;
        }
        const kind = own ? (payment.from === "public" ? "Moved to private" : "Moved to public") : payment.from === "private" ? "Sent privately" : "Sent";
        const type = kind.toLowerCase().replaceAll(" ", "_");
        const memo = payment.memo?.trim() ? { memo: payment.memo.trim().replace(/\s+/g, " ") } : {};
        const row: ActivityRow = { id: id(), kind, type, direction: own ? "move" : "out", amount: payment.amount, private: payment.from === "private" || own, time: Date.now(), ...memo };
        // A block takes it: `?land=4000` that long after the node did, `?land=never` not at all
        const land = () => {
          // What the other balance sent over first is gone from it
          if (payment.from === "public") [wallet.public, wallet.private] = [wallet.public + brings - amount - fee, wallet.private - brings];
          else [wallet.private, wallet.public] = [wallet.private + brings - amount - fee, wallet.public - brings];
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
        // `?holds=2500` is a wallet that says what it holds of dollars that long after it was first asked
        if (holdsAfter > 0) {
          holdsAsked ??= Date.now();
          await pause(Math.max(0, holdsAsked + holdsAfter - Date.now()));
        }
        return {
          // A wallet that still reads the chain shows no tokens yet, as the real one
          on: dollarsHeld !== null && !isReading(),
          network: MAIN ? "Mainnet" : "Testnet",
          first_address: PUBLIC,
          tokens: [
            {
              id: "0".repeat(64),
              name: "USD Coin",
              ticker: "USDC",
              decimals: 6,
              price: priceOf(market),
              coins: coins(market.coins),
              in_market: dollarsOf(market.dollars),
              held: dollarsOf(market.held),
              ...(namesParts ? { public: dollarsOf(market.held - market.private), private: dollarsOf(market.private) } : {}),
            },
          ],
        };
      case "swap_quote": {
        const made = trade(args.side as string, args.amount as string);
        if (args.side === "sell" && made.dollars > market.held) throw `Not enough USDC: this takes ${dollarsOf(made.dollars)} and ${dollarsOf(market.held)} can be spent right now.`;
        if (args.side === "buy" && made.coins + SOMPI > wallet.public + wallet.private) throw `Insufficient funds: this takes ${coins(made.coins + SOMPI)} DAH.`;
        // Straight out of the private balance, the trade is its one transaction, and the price
        // names the balance that pays
        const straight = straightOf(args.side as string, made);
        const brings = straight ? { brings: args.side === "buy" ? { amount: coins(made.coins), ticker: "DAH", from: "private" } : { amount: dollarsOf(made.dollars), ticker: "USDC", from: "private" } } : {};
        const count = straight ? 1 : steps;
        return {
          side: args.side, ticker: "USDC", tokens: dollarsOf(made.dollars), coins: coins(made.coins), market_fee: dollarsOf(made.fee), fee_in_tokens: true,
          network_fee: coins(sompi("0.00031") * BigInt(count)), transactions: count, under: straight ? "0" : args.side === "buy" && market.held === 0n ? "1" : args.side === "sell" && made.dollars === market.held ? "-1" : "0",
          price_now: priceOf(market), price: Number(made.coins) / 1e8 / (Number(made.dollars) / 1e6), price_after: priceOf(made.next),
          ...brings,
        };
      }
      case "swap": {
        const made = trade(args.side as string, args.amount as string);
        // As its price said: one transaction where it goes straight out of the private balance
        const straight = straightOf(args.side as string, made);
        const count = straight ? 1 : steps;
        for (let done = 1; done < count; done += 1) {
          await pause(1800);
          void emit("send-progress", { done, total: count });
        }
        // `?making=3000` is a swap that takes that long to make, as a payment does; `?swap=refused` one the node turns down
        await pause(query.has("making") ? Number(query.get("making")) : 900);
        if (query.get("swap") === "refused") throw "The price moved past your limit. Nothing was traded.";
        // What the trade costs beside what it trades: the fee, and the coin that goes under the
        // first dollars held or comes back from under the last. Straight out of the private
        // balance nothing goes under anything: the dollars' reserve holds what is bought.
        const under = straight ? 0n : args.side === "buy" && market.held === 0n ? SOMPI : args.side === "sell" && made.dollars === market.held ? -SOMPI : 0n;
        const beside = sompi("0.00031") * BigInt(count) + under;
        // A block takes it: `?land=4000` that long after the node did, as on a real network
        const land = () => {
          Object.assign(market, made.next);
          if (args.side === "buy") {
            if (!straight && wallet.public >= made.coins + beside) wallet.public -= made.coins + beside;
            else wallet.private -= made.coins + beside;
            market.held += made.dollars;
            // Paid out of the private coins, what it buys goes into the private part
            if (straight) market.private += made.dollars;
            taken += made.dollars + made.fee;
          } else {
            // What is public stays where it is: the private part gave all of it, and what it
            // sells for goes into the private balance
            if (straight) wallet.private += made.coins - beside;
            else wallet.public += made.coins - beside;
            market.held -= made.dollars;
            if (straight) market.private -= made.dollars;
            taken -= made.dollars - made.fee;
          }
          void emit("wallet-changed");
        };
        const traded = id();
        const buys = args.side === "buy";
        const row: ActivityRow = { id: traded, kind: "Swapped", type: "swapped", direction: "swap", amount: "", private: false, time: Date.now() };
        if (buys) Object.assign(row, { amount: dollarsOf(made.dollars), asset: "USDC", paid: { amount: coins(made.coins + beside) } });
        else Object.assign(row, { amount: coins(made.coins - beside), paid: { amount: dollarsOf(made.dollars), asset: "USDC" } });
        const landed = () => {
          land();
          activity.unshift(row);
          void emit("wallet-changed");
        };
        const after = query.get("land");
        if (after === null) landed();
        else if (after !== "never") setTimeout(landed, Number(after));
        return { id: traded, tokens: dollarsOf(made.dollars), coins: coins(made.coins) };
      }
      case "token_quote": {
        const to = ((args.to as string | undefined) ?? "").trim();
        const from = args.from as "public" | "private" | undefined;
        if (to === "" && !from) throw "Enter an address.";
        if (to !== "" && !to.startsWith(PREFIX)) throw "That is not a Dahba address.";
        const amount = micro(args.amount as string);
        // A move is out of the part it names; a payment to someone out of both parts as one
        const named = from === "private" ? market.private : market.held - market.private;
        const part = to === "" ? named : market.held;
        if (amount > part) throw `Not enough USDC. This needs ${args.amount} and ${dollarsOf(part)} is available.`;
        // What the part named first lacks comes over from the other first: one more transaction
        const brought = to !== "" && from !== undefined && amount > named ? 1 : 0;
        // Out of the private part, or into it: a proof, and its fee. A note is a public payment:
        // out of the private part it is made public first.
        const toPrivate = to === "" ? from === "public" : /^dahba[a-z]*1z/.test(to);
        if ((args.memo as string | undefined)?.trim() && (to === "" || !toPrivate)) throw MEMO_IN_PUBLIC;
        const proven = from === "private" || toPrivate;
        const count = steps + (from === "private" && args.note ? 1 : 0) + brought;
        const fee = (proven || brought ? sompi("0.18") : sompi("0.00031")) * BigInt(count);
        const brings = brought ? { brings: { amount: dollarsOf(amount - named), ticker: "USDC", from: from === "private" ? "public" : "private" } } : {};
        return { ticker: "USDC", network_fee: coins(fee), transactions: count, under: toPrivate || amount === part ? "0" : "1", ...brings };
      }
      case "token_send": {
        const to = ((args.to as string | undefined) ?? "").trim();
        const from = args.from as "public" | "private" | undefined;
        const sent = micro(args.amount as string);
        const named = from === "private" ? market.private : market.held - market.private;
        const count = steps + (from === "private" && args.note ? 1 : 0) + (to !== "" && from !== undefined && sent > named ? 1 : 0);
        for (let done = 1; done < count; done += 1) {
          await pause(1800);
          void emit("send-progress", { done, total: count });
        }
        const toPrivate = to === "" ? from === "public" : /^dahba[a-z]*1z/.test(to);
        await pause(from === "private" || toPrivate ? 2500 : 900);
        const amount = micro(args.amount as string);
        if (to === "") {
          // A move between the wallet's own two parts
          market.private += from === "public" ? amount : -amount;
        } else {
          // Out of the part named first, and what that lacks out of the other; with none named,
          // out of the public part first
          const wasPublic = market.held - market.private;
          market.private -= from === "private" ? (amount < market.private ? amount : market.private) : amount <= wasPublic ? 0n : amount - wasPublic;
          market.held -= amount;
        }
        // Its line in the list is one of the token
        const moved = id();
        const privately = from === "private" && !args.note;
        const kind = to === "" ? (from === "public" ? "Moved to private" : "Moved to public") : privately ? "Sent privately" : "Sent";
        const memo = (args.memo as string | undefined)?.trim() ? { memo: (args.memo as string).trim().replace(/\s+/g, " ") } : {};
        activity.unshift({ id: moved, kind, type: kind.toLowerCase().replaceAll(" ", "_"), direction: to === "" ? "move" : "out", amount: dollarsOf(amount), private: to === "" ? from === "public" : privately, time: Date.now(), asset: "USDC", ...memo });
        void emit("wallet-changed");
        return moved;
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
            if (turn % 4 === 0) void emit("mining-stats", { hashrate: 3_420_000 * (0.94 + Math.random() * 0.12), network_hashrate: 18_700_000, difficulty: 1_870_000, ...measured });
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
        return { with: mineWith, cards: ["Apple M2 Max"], card: mineWith === "processor" ? null : "Apple M2 Max", processor: "Apple M2 Max", threads: 6, of_threads: 12, algorithm: "DahbaHeavyHash", network_hashrate: 18_700_000, difficulty: 1_870_000, ...(says.length === 4 ? { reward: says[0] } : {}), mining: miningOn && query.get("says") !== "nothing", resumes: resumes && !miningOn };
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
        // ?update=ready: a newer version is there. ?update=needed: and this one is behind the network's rules.
        // ?update=small: newer screens for this version are there, until they were taken
        // (`window.offerScreens()` offers the next ones)
        return {
          available: ["ready", "needed"].includes(query.get("update") ?? "") ? "9.9.9" : null,
          small: smallOffered > smallTaken,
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
        if (query.get("update") === "small") {
          // The real app loads its page anew with the newer screens; here it is counted
          smallTaken = smallOffered;
          (window as unknown as { smallTaken?: number }).smallTaken = smallTaken;
          void emit("update-changed");
          return;
        }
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
