import { defineConfig } from "vitest/config";
import { themeInit } from "./theme-init-plugin";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  plugins: [themeInit(), react(), tailwindcss()],
  build: { outDir: "../ui-dist", emptyOutDir: true, sourcemap: false },
  preview: {
    headers: {
      "Content-Security-Policy":
        "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data:; font-src 'self'; frame-ancestors 'none'",
    },
  },
  server: { proxy: { "/api": "http://127.0.0.1:7420" } },
  test: {
    environment: "jsdom",
    include: ["src/**/*.test.{ts,tsx}"],
    restoreMocks: true,
  },
});
