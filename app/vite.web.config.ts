import { defineConfig, loadEnv, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import { copyFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { version } from "./package.json";
import { DESKS, DIAGNOSTICS } from "./src/desks";

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));

/**
 * The headers the wallet's pages are served with. The same list is written to `dist-web/_headers`
 * for the host (the format Cloudflare Pages and Netlify read), so that what is tried here with
 * `vite preview` is what is served.
 */
export function headers(nodes: string[], desks: string[] = Object.values(DESKS)): Record<string, string> {
  const nodeOrigins = nodes.filter(Boolean).map((node) => new URL(node).origin.replace(/^http/, "ws"));
  return {
    // Only this site's own files run or load, and the page talks to nothing but its node (and
    // the test network's, where the page was built with one), the desk dollars come in and go
    // out at, and the place it reports to while "Share diagnostics" is on.
    // 'wasm-unsafe-eval' is what lets a page run WebAssembly at all; it allows no other code.
    "Content-Security-Policy": [
      "default-src 'none'",
      "script-src 'self' 'wasm-unsafe-eval'",
      "worker-src 'self'",
      "style-src 'self'",
      "img-src 'self' data:",
      "font-src 'self'",
      ["connect-src 'self'", ...nodeOrigins, ...desks, DIAGNOSTICS].join(" "),
      "manifest-src 'self'",
      "base-uri 'none'",
      "form-action 'none'",
      "frame-ancestors 'none'",
    ].join("; "),
    // These two isolate the page from other sites, which is what lets it use several cores for proofs
    "Cross-Origin-Opener-Policy": "same-origin",
    "Cross-Origin-Embedder-Policy": "require-corp",
    "Cross-Origin-Resource-Policy": "same-origin",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
    // The camera is the page's own to ask for, and no frame's: Send reads an address off a QR code
    // with it, on a phone. Everything else a page could ask a device for is refused outright.
    "Permissions-Policy": "camera=(self), microphone=(), geolocation=(), payment=(), usb=()",
    // "no-transform" tells the host to send the files as they are. Cloudflare otherwise writes the
    // tag of its own visitor counter into the page on the way out (seen on wallet.dahba.cash; the
    // policy above refused to load it, but nothing has to be added to this page at all). The rest
    // is what a host sends by default: ask again each time, so a new release is seen at once.
    "Cache-Control": "public, max-age=0, must-revalidate, no-transform",
  };
}

/** Writes the headers beside the built page, for the host to send */
function headersFile(nodes: string[], desks: string[]): Plugin {
  return {
    name: "dahba-headers",
    apply: "build",
    closeBundle() {
      const lines = Object.entries(headers(nodes, desks)).map(([name, value]) => `  ${name}: ${value}`);
      writeFileSync(here("./dist-web/_headers"), `/*\n${lines.join("\n")}\n`);
      // The page a host serves at the site's own address
      copyFileSync(here("./dist-web/web.html"), here("./dist-web/index.html"));
    },
  };
}

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, here("."), "VITE_");
  const nodes = [env.VITE_DAHBA_NODE ?? "", env.VITE_DAHBA_TEST_NODE ?? ""];
  // A test's build names a desk of its own (see `deskOf`)
  const desks = [...Object.values(DESKS), env.VITE_DAHBA_DESK ?? ""].filter(Boolean);
  const isolation = {
    "Cross-Origin-Opener-Policy": "same-origin",
    "Cross-Origin-Embedder-Policy": "require-corp",
  };
  return {
    plugins: [react(), headersFile(nodes, desks)],
    publicDir: "web/public",
    define: { __APP_VERSION__: JSON.stringify(version), __WEB__: "true" },
    resolve: {
      alias: {
        "@tauri-apps/api/core": here("./web/core.ts"),
        "@tauri-apps/api/event": here("./web/event.ts"),
      },
    },
    worker: { format: "es" as const },
    build: {
      outDir: "dist-web",
      emptyOutDir: true,
      target: "es2022",
      rollupOptions: { input: here("./web.html") },
    },
    clearScreen: false,
    // While developing, the page reloads itself with scripts a strict policy would refuse, so only the isolation is on
    server: { port: 1430, strictPort: true, headers: isolation },
    // The built page is tried with everything the host will send
    preview: { port: 1431, strictPort: true, headers: headers(nodes, desks) },
  };
});
