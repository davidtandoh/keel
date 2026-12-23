// Vite plugin for the pre-paint theme script (P3-3). Kept apart from
// vite.config.ts so tests can exercise it without loading Vite itself.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { Plugin } from "vite";

/**
 * The pre-paint theme script (P3-3). Studio's CSP forbids inline scripts, so
 * it ships as a tiny blocking file at the top of <head>. Its name carries a
 * content hash because the server caches /assets/ as immutable. The file is
 * read on every use, so in dev an edit never serves stale bytes or an old
 * hash; a change also reloads the page.
 */
export function themeInit(
  path: string = fileURLToPath(new URL("./src/theme-init.js", import.meta.url)),
): Plugin {
  const current = () => {
    const source = readFileSync(path, "utf8");
    const hash = createHash("sha256").update(source).digest("hex").slice(0, 8);
    return { source, fileName: `assets/theme-init-${hash}.js` };
  };
  return {
    name: "keel-theme-init",
    configureServer(server) {
      server.watcher.add(path);
      server.watcher.on("change", (changed) => {
        if (resolve(changed) === resolve(path))
          server.ws.send({ type: "full-reload" });
      });
      server.middlewares.use((req, res, next) => {
        const url = (req.url ?? "").split("?")[0];
        if (!url.startsWith("/assets/theme-init-")) return next();
        const { source, fileName } = current();
        if (url !== `/${fileName}`) return next();
        res.setHeader("Content-Type", "text/javascript; charset=utf-8");
        res.setHeader("Cache-Control", "no-store");
        res.end(source);
      });
    },
    generateBundle() {
      const { source, fileName } = current();
      this.emitFile({ type: "asset", fileName, source });
    },
    transformIndexHtml: () => [
      {
        tag: "script",
        attrs: { src: `/${current().fileName}` },
        injectTo: "head-prepend",
      },
    ],
  };
}
