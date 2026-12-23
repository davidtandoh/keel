// Normalised, gamma-encoded sRGB with straight alpha. Keep full precision
// through compositing and compare unrounded WCAG 2.x ratios.
export type Colour = [number, number, number, number];
const clip = (v: number) => Math.min(1, Math.max(0, v));
const linear = (v: number) =>
  v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
const encode = (v: number) =>
  clip(v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055);

// CSS Color 4 OKLab matrices. Clip out-of-gamut channels at the sRGB
// boundary (not perceptual chroma mapping). Hue is in degrees.
function srgb([L, C, H, alpha]: Colour): Colour {
  const angle = (H * Math.PI) / 180;
  const a = C * Math.cos(angle),
    b = C * Math.sin(angle);
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    encode(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
    encode(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
    encode(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s),
    alpha,
  ];
}

function fraction(value: string, scale = 1) {
  return value.endsWith("%")
    ? Number(value.slice(0, -1)) / 100
    : Number(value) / scale;
}

function channels(value: string): Colour {
  const [x, y, z, alpha = "1"] = value
    .slice(value.indexOf("(") + 1, -1)
    .trim()
    .split(/[,\s/]+/);
  const rgb = value.startsWith("rgb");
  const result: Colour = [
    fraction(x, rgb ? 255 : 1),
    fraction(y, rgb ? 255 : 1),
    rgb ? fraction(z, 255) : Number(z.replace(/deg$/, "")),
    clip(fraction(alpha)),
  ];
  if (!result.every(Number.isFinite)) throw Error("Invalid colour " + value);
  return result;
}

export function colour(value: string): Colour {
  if (value === "transparent") return [0, 0, 0, 0];
  if (/^#(?:[\da-f]{3,4}|[\da-f]{6}|[\da-f]{8})$/i.test(value)) {
    const hex =
      value.length < 6 ? value.slice(1).replace(/./g, "$&$&") : value.slice(1);
    const byte = (i: number) =>
      parseInt((hex + "ff").slice(i, i + 2), 16) / 255;
    return [byte(0), byte(2), byte(4), byte(6)];
  }
  if (/^rgba?\(/.test(value)) return channels(value).map(clip) as Colour;
  if (value.startsWith("oklch(")) return srgb(channels(value));
  throw Error("Unsupported colour " + value);
}

// The group wash mixes the original OKLCH mark with an opaque sRGB card.
// Use the shorter hue arc. Achromatic cards borrow the mark's hue.
export function wash(mark: string, card: Colour, weight: number): Colour {
  const [r, g, b] = card.map(linear);
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  const L = 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s;
  const a = 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s;
  const B = 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s;
  const C = Math.hypot(a, B);
  const [lightness, chroma, hue, alpha] = channels(mark);
  if (
    !mark.startsWith("oklch(") ||
    card[3] !== 1 ||
    !(weight >= 0 && weight <= 1)
  )
    throw Error(
      "Expected OKLCH group, opaque card and a valid tint percentage",
    );
  const opacity = alpha * weight + 1 - weight;
  const amount = (alpha * weight) / opacity;
  // Chromium reports no hue below 0.02 chroma for converted sRGB cards.
  const delta =
    C < 0.02
      ? 0
      : (((Math.atan2(B, a) * 180) / Math.PI - hue + 540) % 360) - 180;
  return srgb([
    L + (lightness - L) * amount,
    C + (chroma - C) * amount,
    hue + delta * (1 - weight),
    opacity,
  ]);
}

export function over([r, g, b, a]: Colour, background: Colour): Colour {
  if (background[3] !== 1) throw Error("Missing opaque backdrop");
  const blend = (v: number, i: number) => v * a + background[i] * (1 - a);
  return [blend(r, 0), blend(g, 1), blend(b, 2), 1];
}

function luminance([r, g, b]: Colour) {
  return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
}
export function contrast(foreground: Colour, background: Colour) {
  const a = luminance(over(foreground, background)),
    b = luminance(background);
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}
