import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import brandSource from "./BrandMark.tsx?raw";
import { BrandMark, brandId, hasBrandMark } from "./BrandMark";
import iconSource from "./icons.tsx?raw";
import { actionIcon, DomainIcon, type DomainIconName } from "./icons";

const mark = (element: React.ReactElement) =>
  render(element).container.firstElementChild!;
const normalizeGradIds = (html: string) =>
  html.replace(/bm-grad-([a-z]+)-[A-Za-z0-9_-]+/g, "bm-grad-$1");

const ENTITIES: Record<string, string[]> = {
  claude: ["anthropic"],
  codex: ["openai"],
  agy: ["antigravity", "gemini"],
  kiro: ["kiro-cli"],
  cursor: ["cursor-cli"],
  mlflow: [],
  langfuse: [],
  phoenix: [],
  otlp: [],
  macos: ["darwin", "mac"],
  linux: ["ubuntu", "debian", "alpine"],
  tailscale: ["tailnet"],
  github: [],
  rex: [],
  coordinator: ["firstmate", "first-mate"],
  "control-plane": ["omnigent", "omni"],
};

describe("BrandMark registry", () => {
  it.each(Object.entries(ENTITIES))(
    "draws %s for its ID and every alias, in any case",
    (id, aliases) => {
      const drawn = normalizeGradIds(mark(<BrandMark id={id} />).innerHTML);
      for (const name of [id, ...aliases]) {
        for (const spelling of [
          name,
          name.toUpperCase(),
          ` ${name[0].toUpperCase()}${name.slice(1)} `,
        ]) {
          const svg = mark(<BrandMark id={spelling} />);
          expect(svg.getAttribute("data-brand")).toBe(id);
          expect(normalizeGradIds(svg.innerHTML)).toBe(drawn);
          expect(brandId(spelling)).toBe(id);
          expect(hasBrandMark(spelling)).toBe(true);
        }
      }
    },
  );

  it("gives every entity its own drawing", () => {
    const drawings = Object.keys(ENTITIES).map((id) =>
      normalizeGradIds(mark(<BrandMark id={id} />).innerHTML),
    );
    expect(new Set(drawings).size).toBe(16);
  });
});

describe("BrandMark fallback", () => {
  it.each([
    ["future-agent", "FU"],
    ["x", "X"],
    ["@7-zip", "7Z"],
    ["constructor", "CO"],
    ["__proto__", "PR"],
    ["--", "?"],
    ["", "?"],
  ])("draws a monogram for %j", (id, letters) => {
    const svg = mark(<BrandMark id={id} />);
    expect(svg.getAttribute("data-brand")).toBe("monogram");
    expect(svg.getAttribute("viewBox")).toBe("0 0 16 16");
    expect(svg.textContent).toBe(letters);
    const badge = svg.querySelector("rect")!;
    expect(badge.getAttribute("stroke")).toBe("currentColor");
    expect(badge.getAttribute("stroke-width")).toBe("1.2");
    expect(badge.getAttribute("fill")).toBe("none");
    expect(hasBrandMark(id)).toBe(false);
  });

  it("has no mark for a missing ID", () => {
    expect(hasBrandMark(undefined)).toBe(false);
    expect(hasBrandMark(null)).toBe(false);
  });
});

describe("BrandMark accessibility and style", () => {
  it.each(["claude", "future-agent"])("hides %s beside its name", (id) => {
    const svg = mark(<BrandMark id={id} />);
    expect(svg.getAttribute("aria-hidden")).toBe("true");
    expect(svg.hasAttribute("role")).toBe(false);
    expect(svg.hasAttribute("aria-label")).toBe(false);
  });

  it("names a mark that stands alone", () => {
    const { getByRole } = render(<BrandMark id="codex" label="Codex" />);
    expect(
      getByRole("img", { name: "Codex" }).hasAttribute("aria-hidden"),
    ).toBe(false);
  });

  it("defaults to a muted 16px mark and accepts a size, tone and class", () => {
    const plain = mark(<BrandMark id="claude" />);
    expect(plain.getAttribute("width")).toBe("16");
    expect(plain.getAttribute("class")).toBe("brand-mark tone-muted");
    const styled = mark(
      <BrandMark id="claude" size={14} tone="accent" className="extra" />,
    );
    expect(styled.getAttribute("height")).toBe("14");
    expect(styled.getAttribute("class")).toBe("brand-mark tone-accent extra");
  });

  it("stays inline, using only static brand colours or currentColor, with nothing to fetch", () => {
    const { container } = render(
      <>
        {[...Object.keys(ENTITIES), "future-agent"].map((id) => (
          <BrandMark key={id} id={id} />
        ))}
      </>,
    );
    expect(
      container.querySelector(
        "img, image, style, use, animate, filter, [style], [href], [src]",
      ),
    ).toBeNull();
    const safePaint =
      /^(none|currentColor|#[0-9A-Fa-f]{6}|url\(#bm-grad-[a-z]+-[A-Za-z0-9_-]+\))$/;
    for (const part of container.querySelectorAll("[fill], [stroke]"))
      for (const paint of ["fill", "stroke"]) {
        const value = part.getAttribute(paint);
        if (value !== null) expect(value).toMatch(safePaint);
      }
    expect(brandSource + iconSource).not.toMatch(
      /https?:|url\((?!#)|data:image|<img|<style|style=/,
    );
    // Coloured vendor marks render with their official brand paints.
    expect(
      mark(<BrandMark id="claude" />)
        .querySelector("path")
        ?.getAttribute("fill"),
    ).toBe("#D97757");
    expect(
      mark(<BrandMark id="kiro" />)
        .querySelector("path")
        ?.getAttribute("fill"),
    ).toBe("#9046FF");
    const agy1 = mark(<BrandMark id="agy" />)
      .querySelector("linearGradient")
      ?.getAttribute("id");
    const agy2 = mark(<BrandMark id="agy" />)
      .querySelector("linearGradient")
      ?.getAttribute("id");
    expect(agy1).toMatch(/^bm-grad-agy-/);
    expect(agy1).not.toBe(agy2);
    expect(
      mark(<BrandMark id="codex" />)
        .querySelector("linearGradient")
        ?.getAttribute("id"),
    ).toMatch(/^bm-grad-codex-/);
    // Natively monochrome marks inherit theme currentColor.
    expect(
      mark(<BrandMark id="macos" />)
        .querySelector("path")
        ?.getAttribute("fill"),
    ).toBe("currentColor");
    expect(
      mark(<BrandMark id="github" />)
        .querySelector("path")
        ?.getAttribute("fill"),
    ).toBe("currentColor");
  });

  it("switches cleanly to pure currentColor monochrome via colorMode", () => {
    const { container } = render(
      <>
        {[...Object.keys(ENTITIES), "future-agent"].map((id) => (
          <BrandMark key={id} id={id} colorMode="monochrome" />
        ))}
      </>,
    );
    expect(container.querySelector("linearGradient")).toBeNull();
    for (const part of container.querySelectorAll("[fill], [stroke]"))
      for (const paint of ["fill", "stroke"])
        expect([null, "none", "currentColor"]).toContain(
          part.getAttribute(paint),
        );
  });
});

describe("DomainIcon", () => {
  const required: DomainIconName[] = [
    ...(["cpu", "ram", "swap", "disk", "network", "host"] as const),
    ...(["repo", "branch", "worktree", "catalog", "hub", "eval"] as const),
    ...(["worker", "watch", "start", "stop", "takeover", "handback"] as const),
    ...(["trace", "loop", "pin", "l0", "l1", "l2"] as const),
    ...(["experiment", "rule", "hook", "shield", "watchdog"] as const),
    ...(["sensor", "lock", "check", "preview", "cleanup", "sync"] as const),
  ];

  it.each(required)("draws %s as a decorative 14px line icon", (name) => {
    const svg = mark(<DomainIcon name={name} />);
    expect(svg.getAttribute("data-icon")).toBe(name);
    expect(svg.getAttribute("aria-hidden")).toBe("true");
    expect(svg.getAttribute("stroke-width")).toBe("1.6");
    expect(svg.getAttribute("stroke")).toBe("currentColor");
    expect(svg.getAttribute("width")).toBe("14");
    expect(svg.childElementCount).toBeGreaterThan(0);
  });

  it("gives every concept its own drawing", () => {
    const drawings = required.map(
      (name) => mark(<DomainIcon name={name} size={16} />).innerHTML,
    );
    expect(new Set(drawings).size).toBe(required.length);
  });

  it("maps known actions to a verb and leaves others plain", () => {
    expect(actionIcon("fleet.sync")).toBe("sync");
    expect(actionIcon("future.action")).toBeUndefined();
    expect(actionIcon("constructor")).toBeUndefined();
    expect(actionIcon(undefined)).toBeUndefined();
  });
});
