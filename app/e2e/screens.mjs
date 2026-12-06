// Tries "newer screens without a new program" from end to end in the real app, on a Mac and on
// Windows, without the real download site:
//
//   node e2e/screens.mjs <test app> <test key file> <work folder> [version of the test app]
//
// <test app>: Dahba.app (Mac) or dahba.exe (Windows), built with the test hook and with a test
// address for updates, whose updates must be signed with <test key file> (password "test"):
//   pnpm tauri signer generate --ci -p test -w <test key file>
//   pnpm tauri build --features e2e --config '{"plugins":{"updater":{"pubkey":"<the .pub file>",
//     "endpoints":["http://127.0.0.1:8765/latest.json"],"dangerousInsecureTransportProtocol":true}}}'
// The screens that build left in app/dist are offered back to it as newer screens, with a mark on
// the page. The "screens" phase of wallet.js presses "Update now" and reads the mark. Four runs:
//   1. the small update is offered, one press shows the newer screens, the app runs on
//   2. opened again, the app shows the newer screens from the start
//   3. screens that never come up are taken, then dropped by the app itself after a minute
//   4. opened again, the app shows the built-in screens and is not offered the dropped ones
import { spawn, spawnSync } from "node:child_process";
import { createServer } from "node:http";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const app = join(here, "..");
const [testApp, key, workArg, versionArg] = process.argv.slice(2);
if (!testApp || !key || !workArg) {
  console.error("screens.mjs <test app> <test key file> <work folder> [version of the test app]");
  process.exit(1);
}
const work = resolve(workArg);
const version = versionArg ?? JSON.parse(readFileSync(join(app, "package.json"), "utf8")).version;
const windows = process.platform === "win32";
const PORT = 8765;
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

rmSync(work, { recursive: true, force: true });
const offer = join(work, "offer");
mkdirSync(offer, { recursive: true });
mkdirSync(join(work, "data"), { recursive: true });

/** Puts screens on offer under `number`: the folder is packed, signed with the test key and named in screens.json */
function put(folder, number) {
  const name = `screens-${version}-${number}.json`;
  const made = spawnSync(process.execPath, [join(app, "screens-pack.mjs"), folder, version, String(number), join(offer, name)], { encoding: "utf8" });
  if (made.status !== 0) throw new Error(`packing failed: ${made.stderr}`);
  const signed = spawnSync("pnpm", ["tauri", "signer", "sign", "-f", resolve(key), "--app-version", `${version}+${number}`, join(offer, name)], {
    cwd: app,
    encoding: "utf8",
    shell: windows,
    env: { ...process.env, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "test" },
  });
  if (signed.status !== 0 || !existsSync(join(offer, `${name}.sig`))) throw new Error(`signing failed: ${signed.stdout}${signed.stderr}`);
  const signature = readFileSync(join(offer, `${name}.sig`), "utf8").trim();
  const said = { version: `${version}+${number}`, platforms: { screens: { signature, url: `http://127.0.0.1:${PORT}/${name}` } } };
  writeFileSync(join(offer, "screens.json"), JSON.stringify(said, null, 2));
}

// No newer program is on offer: the address answers, with this version
writeFileSync(join(offer, "latest.json"), JSON.stringify({ version, platforms: {} }));

const asked = [];
const server = createServer((request, answer) => {
  const name = decodeURIComponent(new URL(request.url, "http://x").pathname).replace(/^\/+/, "");
  asked.push(name);
  const file = join(offer, name);
  if (!/^[\w.+-]+$/.test(name) || !existsSync(file)) {
    answer.writeHead(404).end();
    return;
  }
  answer.writeHead(200, { "content-type": "application/json" }).end(readFileSync(file));
});
await new Promise((done) => server.listen(PORT, "127.0.0.1", done));

/** Opens the test app on the local test network with the "screens" phase and waits for its report to end */
async function run(name, expect, seconds) {
  const script = join(work, `e2e-${name}.js`);
  const out = join(work, `${name}.txt`);
  const log = join(work, `${name}.app.log`);
  writeFileSync(script, `const PHASE = "screens"; const EXPECT = ${JSON.stringify(expect)};\n${readFileSync(join(here, "wallet.js"), "utf8")}`);
  const env = { DAHBA_APP_DIR: join(work, "data"), DAHBA_NETWORK: "test", DAHBA_E2E_SCRIPT: script, DAHBA_E2E_OUT: out };
  let stop;
  if (windows) {
    const child = spawn(testApp, [], { env: { ...process.env, ...env }, stdio: "ignore" });
    stop = () => child.kill();
  } else {
    const binary = join(testApp, "Contents", "MacOS", "dahba");
    // A window in the background is put to sleep by the Mac after a while, and the script in it
    // with its timers. Not this copy: it has a name of its own, apart from the app a person uses.
    const named = spawnSync("/usr/libexec/PlistBuddy", ["-c", "Print :CFBundleIdentifier", join(testApp, "Contents", "Info.plist")], { encoding: "utf8" }).stdout.trim();
    if (named && named !== "org.dahba.wallet") spawnSync("defaults", ["write", named, "NSAppSleepDisabled", "-bool", "YES"]);
    const running = () => spawnSync("pgrep", ["-f", binary], { encoding: "utf8" }).stdout.split("\n").filter(Boolean);
    const before = running();
    const settings = Object.entries(env).flatMap(([name, value]) => ["--env", `${name}=${value}`]);
    // In the background, as the other window tests open it: nothing is clicked for real
    spawnSync("open", ["-n", "-g", ...settings, "--stdout", log, "--stderr", log, testApp]);
    let pid;
    for (let i = 0; i < 40 && !pid; i++) {
      pid = running().find((each) => !before.includes(each));
      if (!pid) await sleep(250);
    }
    if (!pid) throw new Error("the test app did not start");
    // Out of the way, with a corner left on screen so that the window keeps drawing. Not waited
    // for: while this script stands still, the test address it serves does not answer the app.
    const script = `const all = Application('System Events').processes; let w; for (let i = 0; i < 80 && !w; i++) { try { w = all.whose({unixId: ${pid}})[0].windows[0]; w.position(); } catch (e) { w = undefined; delay(0.25); } } w.position = [5000, 5000];`;
    spawn("osascript", ["-l", "JavaScript", "-e", script], { stdio: "ignore" });
    stop = (passed) => {
      // What a copy that did not finish was doing, thread by thread
      if (!passed) spawnSync("sample", [pid, "2", "-file", join(work, `${name}.sample.txt`)]);
      spawnSync("kill", [pid]);
    };
  }
  let report = "";
  for (let i = 0; i < seconds; i++) {
    report = existsSync(out) ? readFileSync(out, "utf8") : "";
    if (/^DONE/m.test(report)) break;
    await sleep(1000);
  }
  stop(/^DONE/m.test(report));
  await sleep(2500);
  console.log(`--- ${name}\n${report.trim()}`);
  const passed = /^DONE all passed/m.test(report);
  console.log(passed ? `PASS ${name}` : `FAIL ${name}`);
  return { passed, report };
}

let failed = false;
const must = (result, also = () => true) => {
  if (!result.passed || !also(result.report)) failed = true;
  return !failed;
};
try {
  // The app's own screens with a mark on the page
  const marked = join(work, "screens-1");
  cpSync(join(app, "dist"), marked, { recursive: true });
  const page = readFileSync(join(marked, "index.html"), "utf8");
  if (!page.includes("<html")) throw new Error("app/dist/index.html has no <html: build the app first");
  writeFileSync(join(marked, "index.html"), page.replace("<html", '<html data-pack="1"'));
  put(marked, 1);
  must(await run("1-taken", { from: "", to: "1" }, 240), (report) => /^PRESSING/m.test(report)) &&
    must(await run("2-reopened", { from: "1", to: "1" }, 120));

  if (!failed) {
    const broken = join(work, "screens-2");
    mkdirSync(broken);
    writeFileSync(join(broken, "index.html"), '<!doctype html><html data-pack="broken"><body></body></html>\n');
    put(broken, 2);
    must(await run("3-dropped", { from: "1", to: "" }, 300), (report) => /^PRESSING/m.test(report) && /^SHOWN/m.test(report)) &&
      must(await run("4-reopened", { from: "", to: "" }, 120));
  }
} catch (error) {
  failed = true;
  console.log(`FAIL ${error.message}`);
}
server.close();
console.log(`the test address was asked for: ${[...new Set(asked)].join(" ")}`);
process.exit(failed ? 1 : 0);
