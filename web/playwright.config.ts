// Browser tests of the graph editor against a running rasl, the Rust server (pnpm e2e; CI job "Web editor"): the editor
// targets it only (owner, 2026-12-18: "once we switch to rust, I dont see us going backwards to python"). rasl serves
// the built page (pnpm build first) and a copy of e2e/fixture.conf, which each test restores before it starts, beside a
// copy of the file it includes (e2e/fixture-room.conf). It runs the binary `cargo build --release --bin rasl` builds at
// the repository root, or the one RASL_BIN names.
import { defineConfig } from "@playwright/test";

export const PORT = 18420;
export const CONFIG = "e2e/.run/rasl.conf";
const RASL = process.env["RASL_BIN"] ?? "../target/release/rasl";

export default defineConfig({
  testDir: "e2e",
  fullyParallel: false,
  workers: 1,
  timeout: 30_000,
  retries: 0,
  reporter: [["list"]],
  use: { baseURL: `http://127.0.0.1:${PORT}`, trace: "off", viewport: { width: 1400, height: 860 } },
  webServer: {
    command: `mkdir -p e2e/.run && cp e2e/fixture.conf ${CONFIG} && cp e2e/fixture-room.conf e2e/.run/ && ${RASL} ${CONFIG} --api-port ${PORT}`,
    url: `http://127.0.0.1:${PORT}/health`,
    reuseExistingServer: false,
    timeout: 120_000,
  },
});
