import { defineConfig } from "@playwright/test";

// KEEL_BASE_URL points the suite at an already running Studio, such as the
// Rust binary serving its embedded bundle; no Vite preview starts then.
const external = process.env.KEEL_BASE_URL;
const port = Number(process.env.KEEL_PW_PORT ?? 4173);
if (!Number.isInteger(port) || port < 1 || port > 65535)
  throw new Error("KEEL_PW_PORT must be an integer from 1 to 65535.");
if (external && !/^http:\/\/(127\.0\.0\.1|localhost):\d+\/?$/.test(external))
  throw new Error("KEEL_BASE_URL must be a loopback http origin.");
const baseURL = external ?? `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "./tests",
  use: {
    baseURL,
    viewport: { width: 1440, height: 900 },
    // Theme mode follows the system (P3-3, D1). Pin the browser's scheme so
    // tests that set no theme keep the dark fallback; System-mode tests
    // override it per page.
    colorScheme: "dark",
  },
  webServer: external
    ? undefined
    : {
        command: `pnpm exec vite preview --host 127.0.0.1 --port ${port} --strictPort`,
        url: baseURL,
        reuseExistingServer: false,
      },
});
