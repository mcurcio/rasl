/// <reference types="vitest" />
// The web UI, built into dist/, which the rasl server serves at GET / (RASL_UI_DIR in the image).
// `pnpm dev` serves it with hot reload and forwards /graphql to a running rasl (RASL_API).
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

const api = process.env.RASL_API ?? "http://127.0.0.1:8080";

export default defineConfig({
  plugins: [react()],
  base: "./",
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
    chunkSizeWarningLimit: 1600,
  },
  server: {
    proxy: { "/graphql": { target: api, ws: true } },
  },
  test: {
    environment: "node",
    // e2e/ holds the Playwright browser tests (pnpm e2e)
    include: ["src/**/*.test.ts"],
    // patchbay's modules import their own stylesheets, which Node cannot load: Vite transforms them (and blanks the CSS)
    server: { deps: { inline: ["@mcurcio/patchbay"] } },
  },
});
