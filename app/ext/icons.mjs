// Draws the extension's icons from the square logo.   node ext/icons.mjs
//
// The store's 128 px icon is the logo at 96 px with a clear margin around it, as the Chrome Web
// Store asks; the small ones, for the toolbar, fill their square. All have rounded corners.
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const playwright = createRequire(process.env.PLAYWRIGHT_FROM ?? import.meta.url)("playwright-core");
const logo = readFileSync(path.join(here, "../../assets/dahba-square-logo.svg")).toString("base64");

/** [size of the file, size of the logo in it] */
const ICONS = [[16, 16], [32, 32], [48, 48], [128, 96]];

const browser = await playwright.chromium.launch();
try {
  for (const [size, art] of ICONS) {
    const page = await browser.newPage({ viewport: { width: size, height: size }, deviceScaleFactor: 1 });
    await page.setContent(
      `<body style="margin:0;width:${size}px;height:${size}px;display:grid;place-items:center;background:transparent">
         <img src="data:image/svg+xml;base64,${logo}" style="width:${art}px;height:${art}px;border-radius:${(art * 0.22).toFixed(1)}px">
       </body>`,
    );
    await page.locator("img").evaluate((img) => img.decode());
    await page.screenshot({ path: path.join(here, `public/icons/icon-${size}.png`), omitBackground: true });
    await page.close();
  }
} finally {
  await browser.close();
}
