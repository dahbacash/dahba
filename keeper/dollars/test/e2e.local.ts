// The whole way, on this machine alone: `node test/e2e.local.ts`
//
// A Dahba network of one node with a miner, the keeper's own program on it (the token is
// launched by its `launch`), a Solana validator and a copy of Base, and this program between
// them. A holder asks for deposit addresses, pays dollars in on both chains, gets the token on
// Dahba, swaps some for coins on the market, and sends some back with a note for each chain:
// the dollars arrive there, less the fee. Everything it starts it stops.
//
// Needs, built: target/release/{dahbad, stratum-bridge (feature rkstratum_cpu_miner), dahba-keeper}
// and target/release/examples/holder (`cargo build --release -p dahba-keeper --bins --examples`);
// and on the path: solana-test-validator, anvil.

import assert from "node:assert/strict";
import { spawn, execFile, type ChildProcess } from "node:child_process";
import { createServer } from "node:http";
import { mkdtempSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { createMint, getAccount, getAssociatedTokenAddressSync, getOrCreateAssociatedTokenAccount, mintTo } from "@solana/spl-token";
import { Connection, Keypair, LAMPORTS_PER_SOL, PublicKey } from "@solana/web3.js";
import { createPublicClient, createTestClient, createWalletClient, encodeAbiParameters, http, keccak256, parseAbi, parseEther, toHex, type Address } from "viem";
import { generatePrivateKey, privateKeyToAccount } from "viem/accounts";
import { base } from "viem/chains";
import { Keys, TREASURY } from "../src/keys.ts";

const root = path.resolve(import.meta.dirname, "../../..");
const bin = process.env.DAHBA_BIN ?? path.join(root, "target/release");
const dir = process.env.E2E_DIR ?? mkdtempSync(path.join(tmpdir(), "dahba-dollars-e2e-"));
// Two of these run on one computer at once where each has ports of its own: E2E_PORTS=<number>
// moves every port of this one up by that much
const MOVED = Number(process.env.E2E_PORTS ?? 0) || 0;
const PORTS = { p2p: 46931 + MOVED, grpc: 46930 + MOVED, borsh: 47930 + MOVED, stratum: 45875 + MOVED, prom: 42434 + MOVED, keeper: 18091 + MOVED, door: 18092 + MOVED, solana: 18899 + MOVED, faucet: 19900 + MOVED, anvil: 18545 + MOVED, hand: 18094 + MOVED };
const NODE = `ws://127.0.0.1:${PORTS.borsh}`;
const DOOR = `http://127.0.0.1:${PORTS.door}`;
const USDC: Address = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
const [USD, COIN] = [1_000_000n, 100_000_000n];
const run = promisify(execFile);
const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const log = (...words: unknown[]) => console.log(`[${new Date().toISOString().slice(11, 19)}]`, ...words);

const started: ChildProcess[] = [];
function start(name: string, command: string, args: string[], env: Record<string, string> = {}): ChildProcess {
  const out = openSync(path.join(dir, `${name}.log`), "a");
  const child = spawn(command, args, { cwd: dir, stdio: ["ignore", out, out], env: { ...process.env, ...env } });
  started.push(child);
  return child;
}
const stopAll = () => started.forEach((child) => child.exitCode === null && child.kill("SIGKILL"));
process.on("exit", stopAll);
process.on("SIGINT", () => process.exit(130));
process.on("SIGTERM", () => process.exit(143));

async function until<T>(what: string, look: () => Promise<T | undefined | false | null>, within = 120_000, every = 1_000): Promise<T> {
  const begun = Date.now();
  let why = "";
  for (;;) {
    const seen = await look().catch((error) => ((why = String(error?.message ?? error)), undefined));
    if (seen) return seen;
    if (Date.now() - begun > within) throw new Error(`waited ${within / 1000}s for ${what}${why ? `: ${why}` : ""}`);
    await sleep(every);
  }
}

/** A program of ours, run to its end: what it printed */
async function says(command: string, args: string[], env: Record<string, string>): Promise<string> {
  const { stdout } = await run(path.join(bin, command), args, { cwd: dir, env: { ...process.env, ...env }, maxBuffer: 1 << 20 });
  return stdout.trim();
}
const phraseIn = (file: string) => readFileSync(path.join(dir, file), "utf8").trim();
const ask = async (pathname: string, body?: unknown) => {
  const response = await fetch(DOOR + pathname, body === undefined ? {} : { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  const answer = await response.json();
  if (!response.ok) throw new Error(`${pathname}: ${response.status} ${JSON.stringify(answer)}`);
  return answer;
};

log("files in", dir);

// 1. Dahba: a node alone, the keeper's phrase, a miner that pays the keeper. The node checks no
// proof of work (params.json) and the miner sends a template every tenth of a second as it comes:
// ten blocks a second, as the network makes, with no work for the computer
writeFileSync(path.join(dir, "params.json"), JSON.stringify({ skip_proof_of_work: true }));
start("node", path.join(bin, "dahbad"), [
  "--devnet", "--utxoindex", "--enable-unsynced-mining", "--nodnsseed", "--disable-upnp", "--yes", "--nologfiles", "--ram-scale=0.3",
  `--override-params-file=${path.join(dir, "params.json")}`,
  "--appdir", path.join(dir, "node"), `--listen=127.0.0.1:${PORTS.p2p}`, `--rpclisten=127.0.0.1:${PORTS.grpc}`, `--rpclisten-borsh=127.0.0.1:${PORTS.borsh}`,
  // The one node signs its blocks as final, with the key every network made for a test has (LOCAL_FIXED_POINT_SECRET):
  // a payout to another chain waits for a block that is signed so, and no node that does not sign ever says one is
], { DAHBAD_FIXED_POINT_SECRET: "46".repeat(32) });
const keeperAddress = await says("dahba-keeper", ["new-phrase", "keeper.phrase"], { KEEPER_NETWORK: "devnet" });
const keeperEnv = { KEEPER_PHRASE: phraseIn("keeper.phrase"), KEEPER_NETWORK: "devnet", KEEPER_NODE: NODE };
const holderOf = (file: string) => ({ HOLDER_PHRASE: phraseIn(file), HOLDER_NODE: NODE });
const holder = (file: string, token: string, ...args: string[]) => says("examples/holder", args, { ...holderOf(file), HOLDER_TOKEN: token });
writeFileSync(
  path.join(dir, "bridge.yaml"),
  `kaspad_address: "127.0.0.1:${PORTS.grpc}"
block_wait_time: 1000
print_stats: false
log_to_file: false
health_check_port: ""
web_dashboard_port: ""
var_diff: true
shares_per_min: 30
var_diff_stats: false
pow2_clamp: true
extranonce_size: 2
instances:
  - stratum_port: ":${PORTS.stratum}"
    min_share_diff: 4
    prom_port: ":${PORTS.prom}"
    log_to_file: false
`,
);
await sleep(4000);
start("bridge", path.join(bin, "stratum-bridge"), [
  "--config", "bridge.yaml", "--node-mode", "external", "--mine-when-not-synced",
  "--internal-cpu-miner", "--internal-cpu-miner-address", await holder("keeper.phrase", "", "mining-key"), "--internal-cpu-miner-threads", "1",
  "--internal-cpu-miner-template-poll-ms", "100", "--internal-cpu-miner-skip-pow",
]);
log("the keeper is", keeperAddress, "and the miner pays it");

// 2. Solana and Base, meanwhile
// With ports of its own for what validators say to each other: another validator on this computer
// holds the usual ones, and this one then does not start
start("solana", "solana-test-validator", [
  "--ledger", path.join(dir, "solana"), "--rpc-port", String(PORTS.solana), "--faucet-port", String(PORTS.faucet),
  "--bind-address", "127.0.0.1", "--gossip-port", String(18910 + MOVED), "--dynamic-port-range", `${18911 + MOVED}-${18940 + MOVED}`, "--quiet", "--reset",
]);
// The copy of Base starts some blocks behind the newest. A public address answers from several
// machines, and the one asked for the newest block's accounts may not have that block yet: the
// copy then ended at its start ("block not found"), and this waited two minutes for nothing.
const baseFrom = process.env.BASE_RPC ?? "https://mainnet.base.org";
const baseHead = await fetch(baseFrom, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "eth_blockNumber", params: [] }) })
  .then(async (answer) => Number(BigInt(((await answer.json()) as { result: string }).result)))
  .catch(() => 0);
start("anvil", "anvil", ["--fork-url", baseFrom, ...(baseHead > 100 ? ["--fork-block-number", String(baseHead - 30)] : []), "--port", String(PORTS.anvil), "--block-time", "1", "--silent"]);
await says("dahba-keeper", ["new-phrase", "holder.phrase"], { KEEPER_NETWORK: "devnet" });
// This program's own phrase, by its own command
await run(process.execPath, [path.resolve(import.meta.dirname, "../src/main.ts"), "new-phrase", path.join(dir, "dollars.phrase")]);
const dollarsPhrase = phraseIn("dollars.phrase");
const keys = new Keys(dollarsPhrase);

const solanaRpc = `http://127.0.0.1:${PORTS.solana}`;
const connection = new Connection(solanaRpc, "confirmed");
await until("the validator", async () => (await connection.getVersion()) && true);
const [minter, payer] = [Keypair.generate(), Keypair.generate()];
for (const key of [keys.solana(TREASURY).publicKey, minter.publicKey, payer.publicKey]) {
  await connection.confirmTransaction(await connection.requestAirdrop(key, 10 * LAMPORTS_PER_SOL), "confirmed");
}
const mint = await createMint(connection, minter, minter.publicKey, null, 6);
log("Solana is up, and a token stands in for USDC:", mint.toBase58());

const baseRpc = `http://127.0.0.1:${PORTS.anvil}`;
const baseClient = createPublicClient({ chain: base, transport: http(baseRpc) });
const baseTest = createTestClient({ mode: "anvil", chain: base, transport: http(baseRpc) });
await until("the copy of Base", async () => (await baseClient.getBlockNumber()) > 0n);
const sender = privateKeyToAccount(generatePrivateKey());
const senderWallet = createWalletClient({ account: sender, chain: base, transport: http(baseRpc) });
await baseTest.setBalance({ address: keys.evm(TREASURY).address, value: parseEther("1") });
await baseTest.setBalance({ address: sender.address, value: parseEther("1") });
await baseTest.setStorageAt({ address: USDC, index: keccak256(encodeAbiParameters([{ type: "address" }, { type: "uint256" }], [sender.address, 9n])), value: toHex(1_000n * USD, { size: 32 }) });
const erc20 = parseAbi(["function transfer(address to, uint256 value) returns (bool)", "function balanceOf(address) view returns (uint256)"]);
const onBase = (address: string) => baseClient.readContract({ address: USDC, abi: erc20, functionName: "balanceOf", args: [address as Address] });
log("the copy of Base is up");

// 3. The token and its market, by the keeper's own command
// What the miner pays is private coins. The keeper's are moved to its public address, where a
// launch and a hand-out spend from.
const coinsOf = async () => JSON.parse(await holder("keeper.phrase", "", "coins"));
await until("the keeper to have mined 1,500 coins", async () => {
  const has = await coinsOf();
  log("the keeper was paid", Number(BigInt(has.private) / COIN), "coins, and can spend", Number(BigInt(has.private_spendable) / COIN));
  return BigInt(has.private_spendable) >= 1_500n * COIN;
}, 900_000, 10_000);
log("moving 1,300 coins to the keeper's public address:", await holder("keeper.phrase", "", "move", String(1_300n * COIN)));
await until("the moved coins", async () => BigInt((await coinsOf()).spendable) >= 1_300n * COIN, 300_000, 3_000);
const launched = await says("dahba-keeper", ["launch", "USD Coin", "USDC", "10000000000", "1000", "0.01", "go"], keeperEnv);
const token = /KEEPER_TOKEN=([0-9a-f]{64})/.exec(launched)?.[1];
assert.ok(token, `the launch said no token:\n${launched}`);
log("launched:", token);
const key = keccak256(toHex(Math.random().toString())).slice(2);
start("keeper", path.join(bin, "dahba-keeper"), [], { ...keeperEnv, KEEPER_KEY: key, KEEPER_TOKEN: token, KEEPER_DIR: path.join(dir, "keeper"), KEEPER_LISTEN: `127.0.0.1:${PORTS.keeper}` });

// 4. This program
start("dollars", process.execPath, [path.resolve(import.meta.dirname, "../src/main.ts")], {
  DOLLARS_PHRASE: dollarsPhrase, DOLLARS_DB: path.join(dir, "dollars.sqlite"), DOLLARS_LISTEN: `127.0.0.1:${PORTS.door}`,
  KEEPER_URL: `http://127.0.0.1:${PORTS.keeper}`, KEEPER_KEY: key,
  SOLANA_RPC: solanaRpc, SOLANA_USDC: mint.toBase58(), SOLANA_WS: "",
  BASE_RPC: baseRpc, BASE_WS: `ws://127.0.0.1:${PORTS.anvil}`, BASE_DEPTH: "3",
  REQUEST_DEPTH: "30",
  // Every wallet of every test asks from this one computer, and a network that stays up is asked
  // by run after run: the door's ten new addresses an hour for each asker are used up in two
  NEW_ADDRESSES_AN_HOUR_EACH: "1000",
});
const info = await until("the door to know the keeper", async () => {
  const info = await ask("/info");
  return info.send_to && info.ticker === "USDC" && info;
});
assert.deepEqual([info.send_to, info.token, info.price, info.chains.map((chain: { chain: string }) => chain.chain)], [keeperAddress, token, 0.01, ["solana", "base"]]);
log("the door is open:", JSON.stringify(info));

// 5. A holder asks where to pay dollars in, and listens
const holderAddress = await holder("holder.phrase", token, "address");
const account = await ask("/deposit-address", { address: holderAddress });
assert.deepEqual([account.address, account.solana, account.base, account.deposits], [holderAddress, keys.solana(1n).publicKey.toBase58(), keys.evm(1n).address, []]);
assert.deepEqual(await ask("/deposit-address", { address: holderAddress }), account);
let heard = "";
const line = await fetch(`${DOOR}/live?address=${holderAddress}`);
void (async () => {
  for await (const piece of line.body!.pipeThrough(new TextDecoderStream())) heard += piece;
})().catch(() => undefined);

// 25 dollars on Solana, 40 on Base
const deposited = await getOrCreateAssociatedTokenAccount(connection, payer, mint, new PublicKey(account.solana));
await mintTo(connection, minter, mint, deposited.address, minter, 25n * USD);
await senderWallet.writeContract({ address: USDC, abi: erc20, functionName: "transfer", args: [account.base as Address, 40n * USD] });
log("25 dollars sent on Solana, 40 on Base");
const done = await until("both deposits to be on Dahba", async () => {
  const { deposits } = await ask(`/account?address=${holderAddress}`);
  return deposits.length === 2 && deposits.every((deposit: { status: string }) => deposit.status === "done") && deposits;
}, 300_000);
log("both are there:", JSON.stringify(done));
// Each paid for the coins it took from the keeper, ten times their worth at the market's 0.01
// dollars a coin: the first 3.22 coins (those for the first network fees, the coin under its
// holding, two payments' network fees), the other 1.11 (the coin under its holding, one fee)
assert.deepEqual(done.map((deposit: { fee: string }) => deposit.fee).sort(), ["111000", "322000"]);
const credited = 65n * USD - 433_000n;
const held = async () => JSON.parse(await holder("holder.phrase", token, "held"));
// The token for all of it less those fees, and the coins for the first network fees once
assert.deepEqual(await until("the holder's wallet to show it", async () => {
  const has = await held();
  return has.tokens === String(credited) && has.coins === String(2n * COIN) && has;
}), { coins: String(2n * COIN), tokens: String(credited), pieces: 2 });
await until("the line to have said so", async () => heard.split('"status":"done"').length - 1 >= 2);
assert.equal(BigInt((await getAccount(connection, getAssociatedTokenAddressSync(mint, keys.solana(TREASURY).publicKey))).amount), 25n * USD);
log(`the holder has ${Number(credited) / 1e6} USDC and 2 coins; the treasuries hold all 65 dollars`);

// 6. A swap on the market reaches the chart
const swap = await holder("holder.phrase", token, "swap", String(5n * USD));
const trade = await until("the trade to be on the chart", async () => (await ask("/trades")).trades[0]);
assert.deepEqual([trade.id, trade.side, trade.dollars], [swap, "buy", String(5n * USD)]);
const bars = await ask(`/chart/history?symbol=DAH&resolution=1&from=0&to=${Math.floor(Date.now() / 1000) + 60}`);
// The first candle there is opens at the market's start
assert.deepEqual([bars.s, bars.t.length, bars.o[0], bars.c[0], bars.v[0]], ["ok", 1, 0.01, trade.price, 5]);
assert.ok(trade.price > 0.01);
await until("the line to have said the trade", async () => heard.includes("event: trade"));
log("swapped 5 USDC for coins:", JSON.stringify(trade), "bar:", JSON.stringify(bars));

// 7. Dollars out on both chains: the token goes back to the keeper with a note
const [toSolana, toBase] = [Keypair.generate().publicKey.toBase58(), privateKeyToAccount(generatePrivateKey()).address];
const feeSolana = await ask(`/payout-fee?chain=solana&to=${toSolana}`);
const feeBase = await ask(`/payout-fee?chain=base&to=${toBase}`);
assert.deepEqual([feeSolana.chain, feeSolana.fee, feeSolana.note, feeBase.chain, feeBase.fee, feeBase.note], ["solana", "600000", `solana:${toSolana}`, "base", "100000", `base:${toBase}`]);
const outSolana = await holder("holder.phrase", token, "send", keeperAddress, String(10n * USD), feeSolana.note);
const outBase = await holder("holder.phrase", token, "send", keeperAddress, String(12n * USD), feeBase.note);
log("asked out:", outSolana, outBase);
const seen = new Set<string>();
for (const id of [outSolana, outBase]) {
  const paid = await until(`${id} to be paid`, async () => {
    const standing = await ask(`/withdrawal?id=${id}`);
    if (!seen.has(`${id} ${standing.status}`)) log(id.slice(0, 8), "is", standing.status, standing.blocks ?? "");
    seen.add(`${id} ${standing.status}`);
    return standing.status === "paid" && standing;
  }, 300_000);
  assert.ok(paid.out_tx);
}
assert.equal(BigInt((await getAccount(connection, getAssociatedTokenAddressSync(mint, new PublicKey(toSolana)))).amount), 10n * USD - 600_000n);
assert.equal(await onBase(toBase), 12n * USD - 100_000n);
log("paid: 9.40 dollars on Solana (0.10, and 0.50 for the account opened), 11.90 on Base");

// 8. What is held covers what is out
const after = await until("the count", async () => {
  const info = await ask("/info");
  return info.held === String(65n * USD - 9_400_000n - 11_900_000n) && info;
}, 150_000);
assert.equal(after.out, String(credited - 22n * USD));
assert.ok(after.chains.every((chain: { paused: boolean }) => !chain.paused));
assert.equal((await held()).tokens, String(credited - 5n * USD - 22n * USD));
log(`held ${Number(after.held) / 1e6} dollars for ${Number(after.out) / 1e6} USDC out`);
log("PASS");
if (process.env.E2E_STAY) {
  // For trying a screen against it, by hand or from a browser test (app/web/dollars-e2e.mjs).
  // Test dollars are paid by asking here: POST /pay {chain, to, amount} sends that many millionths
  // of a dollar to an address on that chain, and GET /balance?chain=&address= says what one holds.
  const hand = createServer((request, response) => {
    const url = new URL(request.url ?? "/", "http://hand");
    const answer = (status: number, body: unknown) => response.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(body));
    const work = async () => {
      if (request.method === "POST" && url.pathname === "/pay") {
        let text = "";
        for await (const piece of request) text += piece;
        const { chain, to, amount } = JSON.parse(text) as { chain: string; to: string; amount: string };
        if (chain === "solana") {
          const account = await getOrCreateAssociatedTokenAccount(connection, payer, mint, new PublicKey(to));
          return { id: await mintTo(connection, minter, mint, account.address, minter, BigInt(amount)) };
        }
        return { id: await senderWallet.writeContract({ address: USDC, abi: erc20, functionName: "transfer", args: [to as Address, BigInt(amount)] }) };
      }
      if (url.pathname === "/balance") {
        const address = url.searchParams.get("address") ?? "";
        if (url.searchParams.get("chain") === "base") return { amount: String(await onBase(address)) };
        const held = await getAccount(connection, getAssociatedTokenAddressSync(mint, new PublicKey(address))).catch(() => null);
        return { amount: String(held?.amount ?? 0n) };
      }
      return { door: DOOR, node: NODE, token, keeper: keeperAddress };
    };
    work().then((body) => answer(200, body), (error) => answer(500, { error: String(error?.message ?? error) }));
  });
  hand.listen(PORTS.hand, "127.0.0.1");
  log(`staying up: the door is ${DOOR}, the node ${NODE}, test dollars at http://127.0.0.1:${PORTS.hand}; stop with Ctrl-C`);
  await new Promise(() => {});
}
process.exit(0);
