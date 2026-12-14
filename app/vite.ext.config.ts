import { defineConfig, loadEnv, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { version } from "./package.json";
import { DESKS, DIAGNOSTICS } from "./src/desks";

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));
/** Where the built extension goes: `dist-ext`, or the folder a test names for a build of its own */
const OUT = process.env.DAHBA_EXT_OUT || here("./dist-ext");

/**
 * The version the browser is told. Where newer screens go out without a new version,
 * their number stands behind it, so the extension's card shows that they are
 * loaded and the store takes the file as a newer one.
 */
const TOLD = Number(process.env.DAHBA_SCREENS) > 0 ? `${version}.${Number(process.env.DAHBA_SCREENS)}` : version;

/** The sites that may ask the wallet to connect, as the browser's match patterns: the launchpad */
const SITES = ["https://purity.money/*"];

/**
 * The extension's manifest. What it asks the browser for is all here, and it is little: the
 * pages talk to nothing but the wallet's node (and the test network's, where it was built with
 * one), and the one file put into a website's page (`ext/site.ts`) goes only into the sites named
 * here. It passes messages and reads nothing. `sites` adds to them for a build that is tried on a
 * computer (a page on localhost).
 */
export function manifest(nodes: string[], sites: string[] = []) {
  const nodeOrigins = nodes.filter(Boolean).map((node) => new URL(node).origin.replace(/^http/, "ws"));
  const icons = { 16: "icons/icon-16.png", 32: "icons/icon-32.png", 48: "icons/icon-48.png", 128: "icons/icon-128.png" };
  return {
    manifest_version: 3,
    name: "Dahba Wallet",
    short_name: "Dahba",
    version: TOLD,
    description: "The Dahba (DAH) wallet. Send and receive DAH with public or private transactions.",
    homepage_url: "https://dahba.cash",
    // The side panel can be opened from a press, and the engine's page can be asked about, from this version on
    minimum_chrome_version: "116",
    icons,
    action: { default_title: "Dahba Wallet", default_popup: "popup.html", default_icon: icons },
    side_panel: { default_path: "panel.html" },
    background: { service_worker: "background.js", type: "module" },
    content_scripts: [{ matches: [...SITES, ...sites], js: ["site.js"], run_at: "document_start" }],
    // storage: which of popup and side panel the toolbar button opens. unlimitedStorage: the
    // browser never throws the wallet away to make room. sidePanel: the side panel. offscreen:
    // the hidden page the wallet engine runs in.
    permissions: ["storage", "unlimitedStorage", "sidePanel", "offscreen"],
    content_security_policy: {
      // Only the extension's own files run or load, and its pages talk to nothing but the node,
      // the desk dollars come in and go out at, and the place they report to while "Share
      // diagnostics" is on.
      // 'wasm-unsafe-eval' is what lets a page run WebAssembly at all; it allows no other code.
      extension_pages: [
        "default-src 'none'",
        "script-src 'self' 'wasm-unsafe-eval'",
        "worker-src 'self'",
        "style-src 'self'",
        "img-src 'self' data:",
        "font-src 'self'",
        ["connect-src 'self'", ...nodeOrigins, ...Object.values(DESKS), DIAGNOSTICS].join(" "),
        "base-uri 'none'",
        "form-action 'none'",
        "frame-ancestors 'none'",
      ].join("; "),
    },
    // These two isolate the extension's pages from other sites, which is what lets the engine use several cores for proofs
    cross_origin_embedder_policy: { value: "require-corp" },
    cross_origin_opener_policy: { value: "same-origin" },
  };
}

/** Writes the manifest beside the built pages */
function manifestFile(nodes: string[], sites: string[]): Plugin {
  return {
    name: "dahba-manifest",
    apply: "build",
    closeBundle() {
      writeFileSync(`${OUT}/manifest.json`, `${JSON.stringify(manifest(nodes, sites), null, 2)}\n`);
    },
  };
}

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, here("."), "VITE_");
  return {
    root: here("./ext"),
    envDir: here("."),
    publicDir: here("./ext/public"),
    plugins: [
      react(),
      manifestFile(
        [env.VITE_DAHBA_NODE ?? "", env.VITE_DAHBA_TEST_NODE ?? ""],
        (env.VITE_DAHBA_SITES ?? "").split(",").map((site) => site.trim()).filter(Boolean),
      ),
    ],
    // The screens are the web wallet's: a password is required, and there is no node or mining
    define: { __APP_VERSION__: JSON.stringify(version), __WEB__: "true" },
    resolve: {
      alias: {
        "@tauri-apps/api/core": here("./ext/core.ts"),
        "@tauri-apps/api/event": here("./ext/event.ts"),
      },
    },
    worker: { format: "es" as const },
    build: {
      outDir: OUT,
      emptyOutDir: true,
      target: "es2022",
      // Nothing is put into a page that the extension's policy would have to allow
      modulePreload: { polyfill: false },
      rollupOptions: {
        input: {
          popup: here("./ext/popup.html"),
          panel: here("./ext/panel.html"),
          tab: here("./ext/tab.html"),
          offscreen: here("./ext/offscreen.html"),
          approve: here("./ext/approve.html"),
          background: here("./ext/background.ts"),
          site: here("./ext/site.ts"),
        },
        output: {
          // The manifest names the background worker's file
          entryFileNames: (chunk) => (chunk.name === "background" || chunk.name === "site" ? `${chunk.name}.js` : "assets/[name]-[hash].js"),
        },
      },
    },
    clearScreen: false,
  };
});
