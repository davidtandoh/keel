import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";

import { colour, contrast, over, wash } from "./contrast";

const styles = (file: string) =>
  readFileSync(__dirname + "/" + file + ".css", "utf8");
const css = styles("tokens");
const method = styles("views/method");

describe("sRGB conversion and WCAG contrast", () => {
  it.each([
    ["oklch(1 0 0)", "#fff"],
    ["oklch(0 0 0)", "#000"],
    ["oklch(62.8% 0.2577 29.23)", "#ff0000"],
    ["oklch(0.86644 0.29483 142.495 / 40%)", "#0f06"],
    ["rgb(100% 0 0 / 80%)", "#ff0000cc"],
    ["rgba(0, 0, 0, 0.5)", "#00000080"],
    ["transparent", "#0000"],
  ])("converts %s", (input, expected) => {
    colour(input).forEach((value, i) =>
      expect(Math.abs(value - colour(expected)[i])).toBeLessThan(1 / 255),
    );
  });
  it("matches the painted OKLCH wash on a dark card", () => {
    // Chromium canvas pixel, with the near-neutral card borrowing the mark’s hue.
    const pixel = wash("oklch(0.74 0.1 350)", colour("#181a17"), 0.05);
    pixel.forEach((channel, i) =>
      expect(Math.abs(channel - colour("#241d20")[i])).toBeLessThan(1 / 255),
    );
  });
  it("composites both the surface and its foreground", () => {
    const white = colour("#fff");
    expect(contrast(colour("#000"), white)).toBe(21);
    expect(contrast(colour("#767676"), white)).toBeCloseTo(4.54);
    const grey = over(colour("rgba(0,0,0,.5)"), white);
    expect(grey).toEqual([0.5, 0.5, 0.5, 1]);
    expect(contrast(colour("rgb(0 0 0 / 50%)"), grey)).toBeCloseTo(2.62);
  });
});

type Tokens = Record<string, string>;
function rules(source: string) {
  const element = document.createElement("style");
  element.textContent = source;
  document.head.append(element);
  const sheet = element.sheet!;
  element.remove();
  return Array.from(sheet.cssRules, (rule) => {
    const { selectorText, style } = rule as CSSStyleRule;
    return {
      selector: selectorText,
      values: Object.fromEntries(
        Array.from(style)
          .filter((key) => key.startsWith("--"))
          .map((key) => [key.slice(2), style.getPropertyValue(key).trim()]),
      ),
    };
  });
}

function resolve(tokens: Tokens, key: string, path: string[] = []): string {
  if (!tokens[key] || path.includes(key))
    throw Error("Missing or cyclic token: " + [...path, key].join(" -> "));
  return tokens[key].replace(/var\(--([\w-]+)\)/g, (_, name) =>
    resolve(tokens, name, [...path, key]),
  );
}

const exemptions: Tokens = {
  rule: "Decorative dividers and borders around labelled content",
  hair: "Decorative separators",
  hairline: "Decorative separators",
  scrim: "Modal backdrop behind opaque panels",
  "glide-pill-border": "Decorative outline around the selected label",
  "select-edge": "Decorative outline around selected controls and tabs",
  "terminal-paper": "Terminal emulator owns its separate foreground palette",
  "brass-hi": "Unused illustration highlight",
  copper: "Reserved illustration material",
  "face-left": "Shading on the side of an illustrated block",
  "face-right": "Shading on the side of an illustrated block",
};
for (const key of [
  "grid",
  "plinth",
  "steel",
  "fin",
  "dial",
  "brass",
  "copper",
  "glass",
  "loop",
  "off",
])
  exemptions["gl-" + key] = "3D scene material. Canvas labels carry the state.";

// Semantic names from the Phase 3 surface model. Each must stay a plain
// alias of the token that carries its pairings or its exemption.
const semantic: Tokens = {
  surface: "card",
  "surface-raised": "raised",
  border: "rule",
  "border-subtle": "hair",
};

const surfaces = [
  "paper",
  "card",
  "raised",
  "rail",
  "paper-2",
  "paper-3",
  "surface-top",
  "accent-tint",
];
const inks = ["ink", "ink-soft", "ink-muted"];
const states = ["good", "warn", "bad"];
const groups = Array.from({ length: 8 }, (_, i) => "group-" + i);
const layers = [
  "delivery",
  "knowledge",
  "visibility",
  "guardrails",
  "runtime",
].map((name) => "layer-" + name);
const glyphs = [
  "accent",
  "ink-muted",
  "status-warn-mark",
  ...states.map((s) => "status-" + s),
];

function audit(source: string, dark: boolean) {
  const tokens: Tokens = {},
    scopes: Tokens[] = [];
  for (const { selector, values } of rules(source)) {
    if (selector === ":root") Object.assign(tokens, values);
    else if (selector === ':root[data-theme="dark"]') {
      if (dark) Object.assign(tokens, values);
    } else scopes.push(values);
  }
  const failures: string[] = [];
  const probe = document.createElement("span").style;
  function isColour(value: string) {
    probe.color = "";
    probe.color = value;
    return (
      Boolean(probe.color) ||
      /^(?:#|rgba?\(|oklch\(|transparent$|color-mix\()/i.test(value)
    );
  }
  const used = new Set<string>();
  const read = (key: string) => {
    used.add(key);
    return colour(resolve(tokens, key));
  };
  function check(
    names: string[],
    surface: string,
    minimum: number,
    bg = read(surface),
  ) {
    for (const name of names) {
      const ratio = contrast(read(name), bg);
      if (ratio < minimum)
        failures.push(
          `${name} on ${surface}: ${ratio.toFixed(3)} < ${minimum}`,
        );
    }
  }
  // Focus outlines (including rail and topbar), resize handles and SVG
  // strokes use accent. Layer tiles use ink. StateGlyph uses currentColor
  // from info, muted, good, warn or bad. Its knockout uses card on bad.
  const labels = [...inks, "accent", ...states.map((s) => "status-" + s)];
  for (const surface of surfaces) {
    check(labels, surface, 4.5);
    check([...glyphs, "ink", "control-edge", ...groups], surface, 3);
  }
  for (const surface of ["paper", "card", "accent-tint"])
    check(["layer-knowledge", "layer-visibility"], surface, 4.5);
  check(["accent"], "face-top", 3);
  check(["card"], "status-bad", 3);
  check(["on-accent"], "accent", 4.5);
  check(["on-accent"], "status-good", 4.5);
  check(["paper"], "ink", 4.5);
  for (const state of states) {
    const tint = state + "-tint";
    for (const base of ["paper", "card", "raised", "rail"]) {
      const bg = over(read(tint), read(base));
      check(["status-" + state, "ink"], tint + "/" + base, 4.5, bg);
      check(["accent"], tint + "/" + base, 3, bg);
    }
  }
  for (const layer of layers) {
    check([layer, ...inks], layer + "-tint", 4.5);
    check(["ink", "accent"], layer + "-tint", 3);
    check([layer], "paper", 4.5);
  }
  for (const group of groups) {
    const bg = over(
      wash(
        resolve(tokens, group),
        read("card"),
        parseFloat(tokens["group-tint"]) / 100,
      ),
      read("card"),
    );
    check([group, ...glyphs], group + " wash", 3, bg);
    check(labels, group + " wash", 4.5, bg);
  }
  for (const base of ["paper", "card", "raised"]) {
    check(["flow-control", "flow-ssh", "flow-trace"], base, 4.5);
    check(["brass", "accent-warm", "flow-raw", "flow-egress"], base, 3);
  }
  for (const base of ["gl-paper", "gl-card"]) {
    check(["gl-ink", "gl-muted", "gl-good", "gl-warn", "gl-bad"], base, 4.5);
    check(
      ["gl-edge", "gl-trace", "gl-raw", "gl-ssh", "gl-control", "gl-egress"],
      base,
      3,
    );
  }

  // Selected chips are either a neutral surface alias or an accent sRGB mix.
  const mix = (name: string, percent: string, base: string) => {
    const fg = read(name);
    fg[3] *= Number(percent) / 100;
    return over(fg, read(base));
  };
  const glideValue = tokens["glide-pill-bg"];
  const glideMix = glideValue.match(
    /^color-mix\(in srgb, var\(--accent\) ([\d.]+)%, var\(--([\w-]+)\)\)$/,
  );
  const glideAlias = glideValue.match(/^var\(--([\w-]+)\)$/);
  if (!glideMix && !glideAlias) throw Error("Unexpected glide background");
  used.add("glide-pill-bg");
  check(
    ["accent", "ink"],
    "glide-pill-bg",
    4.5,
    glideMix ? mix("accent", glideMix[1], glideMix[2]) : read(glideAlias![1]),
  );

  for (const level of [1, 2, 3, 4]) {
    const rule = method.split(".skill.heat-" + level + " {")[1].split("}")[0];
    const percent = rule.match(/([\d.]+)%/)![1];
    for (const heat of ["ink-muted", "status-good", "status-warn"]) {
      check(
        [level === 4 ? "paper" : "ink"],
        heat + " heat-" + level,
        4.5,
        mix(heat, percent, "card"),
      );
    }
  }

  // Each scoped alias must select a checked target for its role.
  const aliases: Record<string, string[]> = {
    group: groups,
    layer: layers,
    "layer-tint": layers.map((l) => l + "-tint"),
    heat: ["status-good", "status-warn"],
  };
  for (const scope of scopes) {
    for (const [key, value] of Object.entries(scope)) {
      if (
        aliases[key]?.some(
          (target) => value === "var(--" + target + ")" && used.has(target),
        )
      )
        continue;
      if (isColour(resolve({ ...tokens, ...scope }, key)))
        failures.push("Unlisted --" + key);
    }
  }

  // Only whole colour values count. Geometry, fonts and compound shadow
  // lists containing a colour are not standalone colour tokens.
  for (const key of Object.keys(tokens)) {
    const value = resolve(tokens, key);
    if (!isColour(value)) continue;
    const target = semantic[key];
    if (
      target &&
      tokens[key] === "var(--" + target + ")" &&
      (used.has(target) || exemptions[target])
    )
      continue;
    if (!used.has(key) && !exemptions[key]?.trim())
      failures.push("Unlisted --" + key);
  }
  return failures;
}

describe.each(["light", "dark"])("%s theme contrast", (theme) => {
  const dark = theme === "dark";
  it("covers every colour and passes all contrast thresholds", () => {
    expect(audit(css, dark)).toEqual([]);
  });
  it("reports unlisted colours and aliases", () => {
    expect(
      audit(css + ":root { --new: var(--card); --other: #fff }", dark),
    ).toEqual(expect.arrayContaining(["Unlisted --new", "Unlisted --other"]));
  });
  it("checks scoped and dark-only declarations, including named colours", () => {
    const errors = audit(
      css +
        '.local { --test: rebeccapurple } :root[data-theme="dark"] { --extra: oklch(.5 .1 30) }',
      dark,
    );
    expect(errors).toContain("Unlisted --test");
    expect(errors.includes("Unlisted --extra")).toBe(dark);
  });
  it("rejects a semantic alias that leaves its checked target", () => {
    expect(audit(css + ":root { --surface: #fff }", dark)).toContain(
      "Unlisted --surface",
    );
  });
  it("rejects insufficient text and graphic contrast", () => {
    const errors = audit(
      css +
        ":root { --card: #fff; --ink-soft: #777; --control-edge: #959595; --accent: var(--rail) }",
      dark,
    );
    expect(errors).toContain("accent on rail: 1.000 < 3");
    expect(errors).toContain("ink-soft on card: 4.478 < 4.5");
    expect(errors).toContain("control-edge on card: 2.995 < 3");
  });
});
