// What the Mining page says a mining earns stays within what the chain pays.
//
//   node e2e/estimate.mjs
//
// The page's estimate was wrong by a wide margin three times, each time worked out from something
// beside the chain (see `src-tauri/src/earning.rs`). The last time the screens took a wallet's
// newest reward for what one block pays, on a chain that had begun to pay rewards out some
// thousand blocks at a time: a thousand times too much.
//
// The figures are the program's now, measured from the chain, and its own tests hold them against
// what a wallet is paid. This checks the screens' part on the stand-in backend (`src/mock.ts`):
// - with a program that says its figures, the page shows those and nothing of its own;
// - with a program that does not (0.2.57 and older), the page never takes a wallet's reward for a
//   block's pay where rewards are added up, whatever the wallet holds and whatever an older
//   screen left in the browser's storage;
// - either way no line says more than all miners together are paid.
// No node, half a minute. The release and the screens pack wait for it.

import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const app = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const { createServer } = await import(path.join(app, "node_modules/vite/dist/node/index.js"));
const PORT = 5430 + (Number(process.env.E2E_PORTS ?? 0) || 0);
const server = await createServer({ root: app, server: { port: PORT, strictPort: true }, logLevel: "error" });
await server.listen();
const base = `http://localhost:${PORT}/`;

let failed = 0;
const check = (what, ok, seen = "") => {
  if (!ok) failed += 1;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${seen === "" ? "" : `: ${seen}`}`);
};

// What Mainnet pays: 1.79487291 coins a block, ten blocks a second
const PAYS = 1.79487291;
const WHOLE_A_DAY = PAYS * 10 * 86400;
/** "1,076.92 DAH", "64,615.42 DAH", "1.55M DAH" as coins */
const coins = (text) => {
  const found = /([\d,.]+)\s*([kMBT]?)\s+DAH/.exec(text);
  if (!found) return NaN;
  return Number(found[1].replace(/,/g, "")) * { "": 1, k: 1e3, M: 1e6, B: 1e9, T: 1e12 }[found[2]];
};
const near = (seen, wanted) => Math.abs(seen - wanted) <= Math.max(0.006, wanted * 0.006);

const browser = await playwright.chromium.launch();
async function page(query, storage) {
  const one = await browser.newPage({ viewport: { width: 1080, height: 900 } });
  if (storage) await one.addInitScript((kept) => localStorage.setItem("dahba.reward", kept), JSON.stringify(storage));
  await one.goto(`${base}?password=none&network=main&${query}`);
  await one.locator(".nav", { hasText: "Mining" }).first().click();
  return one;
}
const rows = async (one) =>
  Object.fromEntries(
    await one.locator(".facts .item").evaluateAll((all) =>
      all.map((item) => [item.firstElementChild.innerText.trim(), item.innerText.replace(item.firstElementChild.innerText, "").replace(/\s+/g, " ").trim()]),
    ),
  );

try {
  {
    // A program that says nothing, a wallet full of payouts, and what an older screen kept of one
    const one = await page("mined=300&payouts=2430.5", { network: "Mainnet", reward: 2430.5 });
    await one.getByRole("button", { name: "Start mining" }).click();
    await one.waitForTimeout(24000);
    const seen = await rows(one);
    check("an older program: a block pays what the chain's rules say, not what a payout was", seen["Block reward"] === `${PAYS} DAH`, seen["Block reward"]);
    const day = coins(seen["Estimated per day"]);
    check("an older program: a day's estimate is no more than all miners are paid", day > 0 && day <= WHOLE_A_DAY * 1.006, `${seen["Estimated per day"]} of ${Math.round(WHOLE_A_DAY).toLocaleString()}`);
    const [minute, hour] = [coins(seen["Estimated per minute"]), coins(seen["Estimated per hour"])];
    check("an older program: a minute, an hour and a day are one figure", near(hour, minute * 60) && near(day, hour * 24), `${seen["Estimated per minute"]} | ${seen["Estimated per hour"]} | ${seen["Estimated per day"]}`);
    const found = Number(seen["Blocks found"].replace(/,/g, ""));
    check("an older program: coins mined are the blocks found at that pay", near(coins(seen["Coins mined"]), found * PAYS), `${seen["Coins mined"]} for ${seen["Blocks found"]} blocks`);
    await one.close();
  }
  {
    // A program that measures: 3.5 blocks a second, nine in ten of them paid
    const earns = 3.5 * 0.9 * PAYS;
    const one = await page(`mined=300&payouts=2430.5&earns=${PAYS},3.5,0.9,${earns}`, { network: "Mainnet", reward: 2430.5 });
    const before = await rows(one);
    check("a program that says what a block pays is believed before the mining starts", before["Block reward"] === `${PAYS} DAH`, before["Block reward"]);
    await one.getByRole("button", { name: "Start mining" }).click();
    await one.waitForTimeout(5000);
    const seen = await rows(one);
    check("a program's figures: the estimate is what it said", near(coins(seen["Estimated per minute"]), earns * 60) && near(coins(seen["Estimated per day"]), earns * 86400), `${seen["Estimated per minute"]} | ${seen["Estimated per day"]}`);
    check("a program's figures: a block about every 0.3 seconds", seen["A block about every"] === "0.3 seconds", seen["A block about every"]);
    check("a program's figures: its part of the blocks", seen["Your share"] === "35.0%", seen["Your share"]);
    const found = Number(seen["Blocks found"].replace(/,/g, ""));
    check("a program's figures: coins mined count the blocks that are paid", near(coins(seen["Coins mined"]), found * 0.9 * PAYS), `${seen["Coins mined"]} for ${seen["Blocks found"]} blocks`);
    await one.close();
  }
  {
    // Whatever a program says, the page says no more than the whole network's pay
    const one = await page(`earns=${PAYS},400,1,99999`);
    await one.getByRole("button", { name: "Start mining" }).click();
    await one.waitForTimeout(4000);
    const seen = await rows(one);
    const day = coins(seen["Estimated per day"]);
    check("a figure beyond the whole network's pay is not shown", day <= WHOLE_A_DAY * 1.006, seen["Estimated per day"]);
    check("nor a part of the blocks beyond all of them", seen["Your share"] === "100%", seen["Your share"]);
    await one.close();
  }
  {
    // What a program said last time is what the page knows at its next opening
    const one = await page("mined=300&payouts=2430.5", { network: "Mainnet", reward: 1.5, said: true });
    const seen = await rows(one);
    check("what a program said when it last mined is kept for the next opening", seen["Block reward"] === "1.5 DAH", seen["Block reward"]);
    await one.close();
  }
} catch (error) {
  check("ran to its end", false, error.message.split("\n")[0].slice(0, 200));
}
await browser.close();
await server.close();
console.log(failed ? `${failed} FAILED` : "ALL OK");
process.exit(failed ? 1 : 0);
