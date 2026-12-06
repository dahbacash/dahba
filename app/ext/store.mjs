// Draws the pictures the Chrome Web Store listing asks for.   node ext/store.mjs <out folder>
//
// Six screenshots of the narrow wallet (1280x800, one screen each; the store takes five), the same screens by themselves
// (narrow/), three wide pictures (wide/) and the small tile (440x280). The screens are the extension's own
// pages, run on the stand-in backend the desktop app's screens are worked on with (`src/mock.ts`),
// so the figures in them are sample figures and no wallet or node is needed.
import { createRequire } from "node:module";
import { mkdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const app = path.resolve(here, "..");
const out = path.resolve(process.argv[2] ?? path.join(app, "../target/downloads/chrome-store"));
const require = createRequire(path.join(app, "package.json"));
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const { createServer } = await import(require.resolve("vite"));
const react = (await import(require.resolve("@vitejs/plugin-react"))).default;
const { version } = JSON.parse(readFileSync(path.join(app, "package.json"), "utf8"));
const PORT = 1433;

/** One of the extension's screens on the stand-in backend: /screen?surface=popup&network=main */
function screens() {
  return {
    name: "dahba-store-screens",
    configureServer(server) {
      server.middlewares.use(async (request, response, next) => {
        const url = new URL(request.url, "http://host");
        if (url.pathname !== "/screen") return next();
        const surface = url.searchParams.get("surface") ?? "tab";
        const html = `<!doctype html><html lang="en" data-surface="${surface}"><head><meta charset="UTF-8" /></head><body><div id="root"></div>
<script type="module">await import("/@fs${path.join(app, "src/mock.ts")}"); await import("/page.tsx");</script></body></html>`;
        response.setHeader("Content-Type", "text/html");
        response.end(await server.transformIndexHtml(request.url, html));
      });
    },
  };
}

const server = await createServer({
  configFile: false,
  root: here,
  plugins: [react(), screens()],
  define: { __APP_VERSION__: JSON.stringify(version), __WEB__: "true" },
  server: { port: PORT, strictPort: true, host: "127.0.0.1" },
  clearScreen: false,
  logLevel: "warn",
});
await server.listen();
const browser = await playwright.chromium.launch();
try {
  mkdirSync(path.join(out, "wide"), { recursive: true });
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1 });
  // A plain page has none of the browser's extension interface; the screens ask it for little
  await context.addInitScript(() => {
    const later = () => Promise.resolve({});
    Object.assign((window.chrome ??= {}), {
      runtime: { getURL: (file) => file, sendMessage: later, getContexts: () => Promise.resolve([]) },
      windows: { getCurrent: later, update: later },
      tabs: { create: later, update: later },
      sidePanel: { open: later },
    });
  });
  const screen = (surface) => `http://127.0.0.1:${PORT}/screen?surface=${surface}&network=main&rows=plain`;
  const unlock = async (frame) => {
    await frame.locator(".secret input").fill("password");
    await frame.getByRole("button", { name: "Unlock" }).click();
    await frame.getByRole("button", { name: "Send", exact: true }).waitFor();
  };
  const shot = async (page, name) => {
    await page.waitForTimeout(600);
    await page.screenshot({ path: path.join(out, name), type: "png" });
    console.log(path.join(out, name));
  };

  // 1. The wallet in a tab
  const tab = await context.newPage();
  await tab.goto(screen("tab"));
  await unlock(tab);
  await shot(tab, "wide/tab.png");

  // 2. The popup: Home, Send and Transactions side by side
  const popups = await context.newPage();
  await popups.setContent(
    `<body style="margin:0;height:800px;display:flex;align-items:center;justify-content:center;gap:40px;background:radial-gradient(900px 500px at 50% 0,#2a2412,#0c0c0d 70%)">
      ${[0, 1, 2].map(() => `<iframe src="${screen("popup")}" style="width:380px;height:600px;border:1px solid #29292d;border-radius:14px;box-shadow:0 24px 80px rgba(0,0,0,.6)"></iframe>`).join("")}
    </body>`,
  );
  const frames = [0, 1, 2].map((index) => popups.frameLocator("iframe").nth(index));
  for (const frame of frames) await unlock(frame);
  await frames[1].getByRole("button", { name: "Send", exact: true }).click();
  await frames[1].getByPlaceholder("Address").fill("dahba1zw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4qw508d6qejxtdg4y5r3zarvary0c5xw7kpz6h2m9");
  await frames[1].getByPlaceholder("0").fill("125");
  await frames[1].locator(".dialog .segments button").nth(1).click();
  await frames[2].locator(".sidebar .nav", { hasText: "Transactions" }).click();
  await popups.waitForTimeout(800);
  await shot(popups, "wide/three-popups.png");

  // 3. The side panel beside a page
  const beside = await context.newPage();
  await beside.setContent(
    `<body style="margin:0;height:800px;display:flex;background:#0c0c0d">
      <div style="flex:1;display:grid;place-items:center;background:radial-gradient(700px 500px at 50% 30%,#2a2412,#0c0c0d 70%)">
        <img src="data:image/svg+xml;base64,${readFileSync(path.join(app, "src/logo.svg")).toString("base64")}" style="width:240px;height:240px">
      </div>
      <iframe src="${screen("panel")}" style="width:400px;height:800px;border:0;border-left:1px solid #29292d"></iframe>
    </body>`,
  );
  await unlock(beside.frameLocator("iframe"));
  await shot(beside, "wide/side-panel.png");

  // The narrow wallet, one screen a picture: the popup as it opens from the toolbar, drawn a
  // quarter larger on the store's 1280x800, and by itself at twice the popup's size
  const NARROW = [
    ["home", async () => {}],
    ["send", async (frame) => {
      await frame.getByRole("button", { name: "Send", exact: true }).click();
      await frame.getByPlaceholder("Address").fill("dahba1zw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4qw508d6qejxtdg4y5r3zarvary0c5xw7kpz6h2m9");
      await frame.getByPlaceholder("0").fill("125");
      await frame.locator(".dialog .segments button").nth(1).click();
    }],
    ["receive", async (frame) => void (await frame.getByRole("button", { name: "Receive", exact: true }).click())],
    ["transactions", async (frame) => void (await frame.locator(".sidebar .nav", { hasText: "Transactions" }).click())],
    ["settings", async (frame) => void (await frame.locator(".sidebar .nav", { hasText: "Settings" }).click())],
    // Locked, as the popup opens: this one is not unlocked first
    ["locked", async (frame) => void (await frame.getByRole("button", { name: "Unlock" }).waitFor())],
  ];
  mkdirSync(path.join(out, "narrow"), { recursive: true });
  const stubbed = async (options) => {
    const made = await browser.newContext(options);
    await made.addInitScript(() => {
      const later = () => Promise.resolve({});
      Object.assign((window.chrome ??= {}), {
        runtime: { getURL: (file) => file, sendMessage: later, getContexts: () => Promise.resolve([]) },
        windows: { getCurrent: later, update: later },
        tabs: { create: later, update: later },
        sidePanel: { open: later },
      });
    });
    return made;
  };
  // 1024x640 drawn at one and a quarter is the store's 1280x800
  const larger = await stubbed({ viewport: { width: 1024, height: 640 }, deviceScaleFactor: 1.25 });
  const twice = await stubbed({ viewport: { width: 380, height: 600 }, deviceScaleFactor: 2 });
  for (const [index, [name, go]] of NARROW.entries()) {
    const one = await larger.newPage();
    await one.setContent(
      `<body style="margin:0;height:640px;display:flex;align-items:center;justify-content:center;background:radial-gradient(720px 450px at 50% 0,#2a2412,#0c0c0d 70%)">
        <iframe src="${screen("popup")}" style="width:380px;height:600px;border:1px solid #29292d;border-radius:14px;box-shadow:0 20px 64px rgba(0,0,0,.6)"></iframe>
      </body>`,
    );
    const frame = one.frameLocator("iframe");
    if (name !== "locked") await unlock(frame);
    await go(frame);
    await one.mouse.move(2, 2);
    await shot(one, `screenshot-${index + 1}-${name}.png`);
    await one.close();
    const alone = await twice.newPage();
    await alone.goto(screen("popup"));
    if (name !== "locked") await unlock(alone);
    await go(alone);
    await alone.mouse.move(2, 2);
    await shot(alone, `narrow/${name}.png`);
    await alone.close();
  }
  await twice.close();
  await larger.close();

  // The small tile
  const tile = await context.newPage();
  await tile.setViewportSize({ width: 440, height: 280 });
  await tile.setContent(
    `<body style="margin:0;height:280px;display:flex;align-items:center;justify-content:center;gap:22px;background:radial-gradient(420px 260px at 50% 0,#2a2412,#0c0c0d 75%);font:700 44px -apple-system,'Helvetica Neue',sans-serif;color:#f3f0e7;letter-spacing:.01em">
      <img src="data:image/svg+xml;base64,${readFileSync(path.join(app, "src/logo.svg")).toString("base64")}" style="width:104px;height:104px">
      <div><img src="data:image/svg+xml;base64,${readFileSync(path.join(app, "src/wordmark.svg")).toString("base64")}" style="display:block;height:38px"><div style="font-size:19px;font-weight:600;color:#dcb94a;letter-spacing:.14em;margin-top:10px">WALLET</div></div>
    </body>`,
  );
  await shot(tile, "promo-tile-440x280.png");
} finally {
  await browser.close();
  await server.close();
}
process.exit(0);
