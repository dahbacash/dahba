// Draws the icons a phone shows for the wallet on its home screen, from the square logo.   node web/icons.mjs
//
// The square logo as it is, edge to edge: an iPhone rounds the corners itself, and Android cuts
// its own shape out of the middle four fifths, which the D lies well inside.
import { createRequire } from "node:module";
import { mkdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const logo = readFileSync(path.join(here, "../../assets/dahba-square-logo.svg")).toString("base64");

/** [the file, its size]: what the manifest names, and the one an iPhone asks for by name */
const ICONS = [["icons/icon-192.png", 192], ["icons/icon-512.png", 512], ["apple-touch-icon.png", 180]];

mkdirSync(path.join(here, "public/icons"), { recursive: true });
const browser = await playwright.chromium.launch();
try {
  for (const [file, size] of ICONS) {
    const page = await browser.newPage({ viewport: { width: size, height: size }, deviceScaleFactor: 1 });
    await page.setContent(`<body style="margin:0"><img src="data:image/svg+xml;base64,${logo}" style="display:block;width:${size}px;height:${size}px"></body>`);
    await page.locator("img").evaluate((img) => img.decode());
    await page.screenshot({ path: path.join(here, "public", file) });
    await page.close();
  }
} finally {
  await browser.close();
}
