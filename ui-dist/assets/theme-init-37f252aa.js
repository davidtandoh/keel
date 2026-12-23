// Pre-paint theme (P3-3, D1). Runs before the stylesheet paints so the first
// frame already has the right data-theme. Studio's CSP allows only same-origin
// scripts, so this is a tiny blocking file rather than an inline script.
// vite.config.ts ships it as assets/theme-init-<hash>.js. Keep in sync with
// src/lib/theme.ts: a saved "dark" or "light" wins;
// "system" or no choice follows prefers-color-scheme, falling back to dark.
(function () {
  var saved = null;
  try {
    saved = localStorage.getItem("keel.theme");
  } catch (e) {
    saved = null;
  }
  var theme = saved === "dark" || saved === "light" ? saved : "dark";
  if (theme !== saved) {
    try {
      if (
        window.matchMedia &&
        window.matchMedia("(prefers-color-scheme: light)").matches
      )
        theme = "light";
    } catch (e) {
      theme = "dark";
    }
  }
  document.documentElement.setAttribute("data-theme", theme);
})();
