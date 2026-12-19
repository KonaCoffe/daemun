import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import bundledPackages from "./scripts/bundled-packages.mjs";

export default defineConfig({
  plugins: [svelte(), bundledPackages()],
  base: "/",
  build: {
    // CSP is `default-src 'self'`: no data: URIs, so never inline assets.
    assetsInlineLimit: 0,
    target: "es2022",
  },
  server: {
    // `ws` carries the terminal; Host stays the dev server's so the Origin check passes.
    proxy: {
      "/api": { target: "http://127.0.0.1:8022", changeOrigin: false, ws: true },
      "/i18n": { target: "http://127.0.0.1:8022", changeOrigin: false },
    },
  },
});
