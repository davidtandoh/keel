// WCAG contrast measured in the browser, shared by the contrast gates.
import type { Locator, Page } from "@playwright/test";

/**
 * WCAG contrast of an element's text against its painted background. Tinted
 * surfaces compute to `oklch(...)`, which is converted to sRGB by hand.
 */
export const contrast = (page: Page, selector: string, outline = false) =>
  page
    .locator(selector)
    .first()
    .evaluate((node, outline) => {
      const probe = document.createElement("canvas").getContext("2d")!;
      const oklch = (value: string): number[] | null => {
        const m = value.match(
          /oklch\(([\d.]+)%?\s+([\d.]+)\s+([\d.]+)(?:\s*\/\s*([\d.]+%?))?\)/,
        );
        if (!m) return null;
        const L = Number(m[1]) > 1 ? Number(m[1]) / 100 : Number(m[1]);
        const [C, h] = [Number(m[2]), (Number(m[3]) * Math.PI) / 180];
        const [a, b] = [C * Math.cos(h), C * Math.sin(h)];
        const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
        const mm = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
        const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
        const lin = [
          4.0767416621 * l - 3.3077115913 * mm + 0.2309699292 * s,
          -1.2684380046 * l + 2.6097574011 * mm - 0.3413193965 * s,
          -0.0041960863 * l - 0.7034186147 * mm + 1.707614701 * s,
        ];
        const alpha = m[4]
          ? m[4].endsWith("%")
            ? Number(m[4].slice(0, -1)) / 100
            : Number(m[4])
          : 1;
        return [
          ...lin.map((c) => {
            const v = Math.min(1, Math.max(0, c));
            return (
              255 *
              (v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055)
            );
          }),
          255 * alpha,
        ];
      };
      const rgb = (value: string) => {
        const parsed = oklch(value);
        if (parsed) return parsed;
        probe.clearRect(0, 0, 1, 1);
        probe.fillStyle = "rgba(0, 0, 0, 0)";
        probe.fillStyle = value;
        probe.fillRect(0, 0, 1, 1);
        return [...probe.getImageData(0, 0, 1, 1).data];
      };
      // Translucent tints are blended over what lies beneath them, down to
      // the first opaque surface (white when none is painted).
      const background = (el: Element | null): number[] => {
        const layers: number[][] = [];
        for (let at = el; at; at = at.parentElement) {
          const layer = rgb(getComputedStyle(at).backgroundColor);
          if (layer[3] <= 0) continue;
          layers.push(layer);
          if (layer[3] >= 255) break;
        }
        return layers.reduceRight(
          (under, [r, g, b, a]) => {
            const k = a / 255;
            return [r, g, b].map((v, i) => v * k + under[i] * (1 - k));
          },
          [255, 255, 255],
        );
      };
      const lum = ([r, g, b]: number[]) =>
        [r, g, b]
          .map((v) => {
            const c = v / 255;
            return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
          })
          .reduce((sum, v, i) => sum + v * [0.2126, 0.7152, 0.0722][i], 0);
      const swatch = node.matches(".group-swatch");
      const [fg, bg] = outline
        ? [
            rgb(getComputedStyle(node).outlineColor),
            background(node.parentElement),
          ]
        : swatch
          ? [
              rgb(getComputedStyle(node).backgroundColor),
              background(node.parentElement),
            ]
          : [rgb(getComputedStyle(node).color), background(node)];
      const [hi, lo] = [lum(fg), lum(bg)].sort((x, y) => y - x);
      return (hi + 0.05) / (lo + 0.05);
    }, outline);

/** The WCAG contrast of an element's colour against its first solid backdrop. */
export const locatorContrast = (
  locator: Locator,
  property: "color" | "stroke" = "color",
) =>
  locator.evaluate((node, property) => {
    const context = document.createElement("canvas").getContext("2d")!;
    const rgba = (color: string) => {
      context.clearRect(0, 0, 1, 1);
      context.fillStyle = color;
      context.fillRect(0, 0, 1, 1);
      return context.getImageData(0, 0, 1, 1).data;
    };
    const light = (color: string) => {
      const [r, g, b] = [...rgba(color)].map((channel) => {
        const value = channel / 255;
        return value <= 0.04045
          ? value / 12.92
          : ((value + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    let back: Element | null = node;
    while (back && rgba(getComputedStyle(back).backgroundColor)[3] < 255)
      back = back.parentElement;
    const pair = [
      light(getComputedStyle(node)[property]),
      light(getComputedStyle(back ?? document.body).backgroundColor),
    ].sort((a, b) => b - a);
    return (pair[0] + 0.05) / (pair[1] + 0.05);
  }, property);
