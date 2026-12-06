import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { version } from "./package.json";

export default defineConfig({
  plugins: [react()],
  // The app's version is written once, in package.json
  define: { __APP_VERSION__: JSON.stringify(version), __WEB__: "false" },
  clearScreen: false,
  server: { port: 1420, strictPort: true },
});
