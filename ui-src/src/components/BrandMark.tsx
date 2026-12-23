// Offline brand marks for agents, trace backends, operating systems and fleet
// tools (Spec 42, ADR-0043). Every mark is a static inline SVG using official
// brand colours for coloured brands and currentColor for natively monochrome
// marks: no requests, no image elements, no inline styles.
//
// Sources, with coordinates rounded to a 96-unit grid:
//   Simple Icons 16.33.0 (CC0 1.0): claude, cursor, mlflow, otlp, macos,
//     tailscale, github.
//   LobeHub Icons 1.107.0 (MIT, (c) LobeHub): codex, agy, kiro, langfuse.
//   Keel geometric marks, not vendor logos: phoenix, linux, rex, coordinator,
//     control-plane.
// Names and logos are trademarks of their owners and only identify the product.

import { useId } from "react";

export type BrandMarkSize = 14 | 16 | 20;
export type BrandMarkTone = "muted" | "ink" | "accent";
export type BrandMarkColorMode = "color" | "monochrome";

/**
 * Single switch for brand mark colour treatment across Keel Studio:
 * - "color": official brand colours for coloured brands; currentColor for natively monochrome brands.
 * - "monochrome": theme-adaptive currentColor across every brand mark.
 */
export const BRAND_MARK_COLOR_MODE: BrandMarkColorMode = "color";

export interface BrandMarkProps {
  id: string;
  size?: BrandMarkSize;
  tone?: BrandMarkTone;
  colorMode?: BrandMarkColorMode;
  /** Names a mark that stands alone. Leave it out beside visible text. */
  label?: string;
  className?: string;
}

interface FilledPart {
  d: string;
  fill: string;
  /** Rendered only in "color" mode (e.g. fills an evenodd cutout in the base path). */
  colorOnly?: boolean;
}

interface GradientDef {
  id: string;
  x1: string;
  y1: string;
  x2: string;
  y2: string;
  stops: readonly { offset: string; color: string }[];
}

interface FilledMark {
  parts: readonly FilledPart[];
  gradient?: GradientDef;
}

interface StrokedMark {
  d: string;
  stroke: string;
}

/** Filled marks on a 96-unit grid, so every coordinate is a whole number. */
const FILLED: Record<string, FilledMark> = {
  // Claude · Simple Icons, CC0 (#D97757 Anthropic terracotta)
  claude: {
    parts: [
      {
        d: "M19 64l19-11l0-1l0 0h-1l-3 0l-11-1l-9 0l-10-1l-2 0l-2-3l0-1l2-2l3 1l6 0l9 1l7 0l9 1h2l0 0l0-1l-1 0l-9-7l-10-6l-6-4l-3-2l-1-2l-1-4l3-3l4 0l0 0l4 3l8 6l10 7l1 2l1-1l0 0l-1-1l-5-10l-6-10l-3-4l0-2c-1-2-1-2-1-3l3-4l2-1l4 1l1 1l3 6l4 9l6 12l2 3l1 4l0 1h1v-1l0-7l1-8l1-11l1-3l1-4l3-2l2 2l2 2l0 2l-1 7l-2 12l-2 8h1l1-1l4-5l7-9l3-3l3-4l2-1h4l3 4l-1 5l-4 5l-4 5l-5 7l-3 5l0 1l1-1l11-2l7-1l7-1l3 1l1 2l-2 3l-8 2l-9 2l-14 3l0 0l1 0l6 1l2 0h7l12 1l3 2l2 3l0 2l-5 2l-7-1l-15-4l-5-1h-1v0l4 4l8 8l10 9l1 2l-1 2l-2 0l-9-7l-3-3l-8-6h0v0l2 3l9 14l0 4l0 2l-3 1l-2-1l-6-7l-5-9l-5-8l-1 0l-2 29l-2 2l-2 1l-3-2l-1-3l1-6l2-7l1-7l1-7l1-3l0 0l-1 0l-6 8l-8 12l-7 7l-2 1l-3-2l1-2l1-3l10-12l5-7l4-5l0 0h0l-25 16l-5 1l-2-2l0-3l1-1l8-5z",
        fill: "#D97757",
      },
    ],
  },
  // Codex · LobeHub Icons, MIT (official blue-violet gradient)
  codex: {
    gradient: {
      id: "bm-grad-codex",
      x1: "0%",
      y1: "0%",
      x2: "100%",
      y2: "100%",
      stops: [
        { offset: "0%", color: "#4F8EF7" },
        { offset: "52%", color: "#6366F1" },
        { offset: "100%", color: "#8B5CF6" },
      ],
    },
    parts: [
      {
        d: "M32 2a24 24 0 0 1 13-2c5 1 10 3 14 7a0 0 0 0 0 0 0c6-1 11-1 16 2l1 0l0 0c6 3 10 7 12 13c1 2 2 5 2 8a23 23 0 0 1-1 7a1 1 0 0 0 0 0a24 24 0 0 1 6 12c2 8 0 14-4 21l-1 0a24 24 0 0 1-12 8a1 1 0 0 0 0 0c-1 3-2 6-4 8c-5 7-12 10-20 10c-6 0-12-2-17-7a1 1 0 0 0 0 0c-2 1-4 1-7 1a24 24 0 0 1-10-3a24 24 0 0 1-9-7c-1-1-1-2-2-3a31 31 0 0 1-2-5a24 24 0 0 1 0-13a1 1 0 0 0 0 0a0 0 0 0 0 0 0a24 24 0 0 1-6-9a21 21 0 0 1-1-6a28 28 0 0 1 1-9c2-6 5-10 10-14c1-1 2-1 3-2c1 0 3 0 4-1a1 1 0 0 0 0 0a24 24 0 0 1 5-9c2-3 6-6 9-7zm-3 31a3 3 0 0 0-6 4l7 11l-7 12a3 3 0 0 0 6 3l8-13a3 3 0 0 0 0-3l-8-14zm22 25a3 3 0 0 0 0 7h19a3 3 0 0 0 0-7h-19z",
        fill: "url(#bm-grad-codex)",
      },
    ],
  },
  // Antigravity · LobeHub Icons, MIT (Google 4-colour gradient)
  agy: {
    gradient: {
      id: "bm-grad-agy",
      x1: "8%",
      y1: "88%",
      x2: "92%",
      y2: "18%",
      stops: [
        { offset: "0%", color: "#4285F4" },
        { offset: "36%", color: "#EA4335" },
        { offset: "68%", color: "#FBBC04" },
        { offset: "100%", color: "#34A853" },
      ],
    },
    parts: [
      {
        d: "M87 90c5 4 13 2 6-6c-22-21-17-80-45-80c-27 0-23 59-45 80c-8 8 1 10 6 6c21-14 20-38 39-38c20 0 18 24 39 38z",
        fill: "url(#bm-grad-agy)",
      },
    ],
  },
  // Kiro · LobeHub Icons, MIT (#9046FF violet)
  kiro: {
    parts: [
      {
        d: "M18 27c9-36 57-36 67 0c1 5 7 30-7 55c-6 11-23 21-28 7c-16 13-37 7-27-15l-1 1c-14 5-16-5-13-10c2-3 3-5 4-8c1-4 2-6 2-10c1-7 1-14 3-20zm34 0a4 4 0 0 0-3 1c-1 2-2 4-2 6c0 3 1 8 5 8h0c3 0 5-3 5-8c0-2-1-4-2-6a4 4 0 0 0-3-1zm16 0a4 4 0 0 0-3 1c-1 2-1 4-1 6c0 3 0 8 4 8h0c3 0 5-3 5-8c0-2 0-4-1-6a4 4 0 0 0-4-1z",
        fill: "#9046FF",
      },
    ],
  },
  // Cursor · Simple Icons, CC0 (natively monochrome)
  cursor: {
    parts: [
      {
        d: "M46 1l-38 22a3 3 0 0 0-2 3v44c0 2 1 3 2 3l38 22a4 4 0 0 0 4 0l38-22a3 3 0 0 0 2-3v-44a3 3 0 0 0-2-3l-38-22a4 4 0 0 0-4 0m-35 24h74c1 0 2 2 1 2l-37 65c0 0-1 0-1-1v-42a2 2 0 0 0-1-2l-37-21c0 0 0-1 1-1",
        fill: "currentColor",
      },
    ],
  },
  // MLflow · Simple Icons, CC0 (#0194E2 MLflow blue)
  mlflow: {
    parts: [
      {
        d: "M48 0a48 48 0 0 0-38 78l15-11a30 30 0 0 1 23-49v11l28-20a48 48 0 0 0-28-9zm38 18l-15 11a30 30 0 0 1-23 49v-11l-28 20a48 48 0 0 0 66-69z",
        fill: "#0194E2",
      },
    ],
  },
  // Langfuse · LobeHub Icons, MIT (natively monochrome)
  langfuse: {
    parts: [
      {
        d: "M48 59l7 6s6-4 10-5c4 0 9 2 13 5c6 4 12 10 12 10l6-7s-17-18-31-17c-9 1-17 8-17 8zm-42-36l-6 7s17 15 30 15c6 0 14-5 21-11c4-3 9-7 13-7c3 0 7 2 11 6c0 0 3-2 4-3c1-1 3-2 3-2c-5-6-13-10-18-10c-7 0-13 5-20 10c-6 6-9 8-14 8c-8 0-24-13-24-13zm0 50l-6-6s17-16 30-16c6 0 14 5 21 11c4 3 9 7 13 7c3 0 7-2 11-6c0 0 2 2 4 3c1 1 3 2 3 2c-5 6-13 10-18 10c-7 0-12-4-19-10c-7-5-10-8-15-8c-8 0-24 13-24 13zm78-35c-2 1-4 2-4 2s1 4 1 8c0 4-1 8-1 8s2 1 4 2c1 1 4 3 4 3s2-6 2-13c0-7-2-13-2-13s-3 2-4 3zm-36-1l7-6s6 4 10 5c4 0 9-2 13-5c6-4 12-10 12-10l6 7s-17 18-31 17c-9-1-17-8-17-8zm-17-19c9 0 17 8 17 8s-2 1-4 2c-1 2-3 3-3 3s-4-4-10-4c-2 0-5 2-8 4c-2 2-5 5-6 8c-2 2-2 6-3 9c0 4 2 9 4 12c2 2 4 4 6 6c3 2 5 3 7 3c2 0 4-1 6-1c2-2 4-3 4-3l7 6s-3 2-7 5c-2 1-6 2-10 2c-4 0-8-2-13-5c-2-2-5-5-7-8c-4-5-6-11-6-17a30 30 0 0 1 6-17c6-7 14-13 20-13z",
        fill: "currentColor",
      },
    ],
  },
  // OpenTelemetry · Simple Icons, CC0 (#425CC7 indigo + #F5A800 amber)
  otlp: {
    parts: [
      {
        d: "M65 1l-6 6c-1 2-1 4 0 5l25 25c1 1 3 1 5 0l6-6c1-2 1-4 0-5l-25-25c-1-1-3-1-5 0zm-11 18l-14 15c-1 1-1 3 0 4l9 9c6-4 15-4 21 2l7-7c1-2 1-4 0-5l-18-18c-1-1-3-1-5 0zm-9 32l-5-5c-1-2-3-2-4 0l-19 18c-1 1-1 3 0 4l11 11c1 1 3 1 4 0l12-12c-3-5-2-11 1-16z",
        fill: "#425CC7",
      },
      {
        d: "M51 52c-4 5-4 11 0 15c4 4 11 4 15 0c4-4 4-10 0-15c-4-4-11-4-15 0zm11 12c-2 2-5 2-7 0s-2-6 0-8c2-2 5-2 7 0c2 2 2 6 0 8zm-42 19c2-1 2-3 0-4l-3-3c-1-2-3-2-4 0l-7 6l0 0l-2-2c-1-1-2-1-3 0c-1 1-1 3 0 4l11 11c1 1 3 1 4 0c1-1 1-2 0-3l-2-2l0 0z",
        fill: "#F5A800",
      },
    ],
  },
  // Apple · Simple Icons, CC0 (natively monochrome)
  macos: {
    parts: [
      {
        d: "M49 28c-4 0-10-5-16-5c-8 1-16 5-20 12c-9 15-2 37 6 49c4 6 9 12 15 12c6 0 9-4 16-4c7 0 9 4 16 4c6 0 10-6 14-12c5-7 7-13 7-14c0 0-13-4-13-19c0-12 10-18 11-18c-6-9-15-10-18-10c-8 0-15 5-18 5zm13-13c3-4 6-9 5-15c-5 0-11 3-14 7c-3 4-6 10-5 15c5 1 11-3 14-7",
        fill: "currentColor",
      },
    ],
  },
  // Tailscale · Simple Icons, CC0 (natively monochrome)
  tailscale: {
    parts: [
      {
        d: "M24 12a12 12 0 1 1-24 0 12 12 0 1 1 24 0zm-2 0a10 10 0 1 1-20 0 10 10 0 1 1 20 0zM60 12a12 12 0 1 1-24 0 12 12 0 1 1 24 0zm-2 0a10 10 0 1 1-20 0 10 10 0 1 1 20 0zM96 12a12 12 0 1 1-24 0 12 12 0 1 1 24 0zm-2 0a10 10 0 1 1-20 0 10 10 0 1 1 20 0zM24 84a12 12 0 1 1-24 0 12 12 0 1 1 24 0zm-2 0a10 10 0 1 1-20 0 10 10 0 1 1 20 0zM96 84a12 12 0 1 1-24 0 12 12 0 1 1 24 0zm-2 0a10 10 0 1 1-20 0 10 10 0 1 1 20 0zM24 48a12 12 0 1 1-24 0 12 12 0 1 1 24 0zM60 48a12 12 0 1 1-24 0 12 12 0 1 1 24 0zM96 48a12 12 0 1 1-24 0 12 12 0 1 1 24 0zM60 84a12 12 0 1 1-24 0 12 12 0 1 1 24 0z",
        fill: "currentColor",
      },
    ],
  },
  // GitHub · Simple Icons, CC0 (natively monochrome)
  github: {
    parts: [
      {
        d: "M48 1c-27 0-48 22-48 48c0 21 14 39 33 46c2 0 3-1 3-3c0-1 0-4 0-8c-13 3-16-6-16-6c-2-6-5-7-5-7c-5-3 0-3 0-3c5 0 7 5 7 5c4 7 11 5 14 4c1-3 2-5 3-7c-10-1-22-5-22-23c0-6 2-10 5-13c0-1-2-6 1-13c0 0 4-1 13 5c4-1 8-2 12-2c4 0 8 1 12 2c9-6 13-5 13-5c3 7 1 12 1 13c3 3 4 7 4 13c0 18-11 22-21 23c1 2 3 5 3 9c0 7 0 12 0 13c0 2 1 3 3 3c19-7 33-25 33-46c0-26-21-48-48-48",
        fill: "currentColor",
      },
    ],
  },
  // Phoenix · rising flame (#FF6B35 outer flame + #F5A800 inner ember)
  phoenix: {
    parts: [
      {
        d: "M48 6c2 17 27 27 27 53a27 31 0 0 1-54 0c0-12 6-20 11-28c1 7 4 10 8 12c-1-13 1-27 8-37zm1 46c-5 6-11 10-11 18a10 11 0 0 0 21 0c0-8-7-11-10-18z",
        fill: "#FF6B35",
      },
      {
        d: "M49 52c-5 6-11 10-11 18a10 11 0 0 0 21 0c0-8-7-11-10-18z",
        fill: "#F5A800",
        colorOnly: true,
      },
    ],
  },
  // Linux · seated penguin (theme-legible currentColor body + #F5A800 beak)
  linux: {
    parts: [
      {
        d: "M48 6c-12 0-19 9-19 20c0 10 1 14-5 22c-6 9-10 16-10 24c0 12 13 18 34 18s34-6 34-18c0-8-4-15-10-24c-6-8-5-12-5-22c0-11-7-20-19-20zm-8 14a4 5 0 1 1 0 10a4 5 0 0 1 0-10zm16 0a4 5 0 1 1 0 10a4 5 0 0 1 0-10zm-15 14h14l-7 7zm7 13c-9 0-16 10-16 21c0 9 6 13 16 13s16-4 16-13c0-11-7-21-16-21z",
        fill: "currentColor",
      },
      {
        d: "M41 34h14l-7 7z",
        fill: "#F5A800",
        colorOnly: true,
      },
    ],
  },
};

/** Stroked geometric marks on a 24-unit grid. */
const STROKED: Record<string, StrokedMark> = {
  // A split terminal pane with a prompt (#0EA5E9 sky).
  rex: {
    d: "M5 3.5h14a2 2 0 0 1 2 2v13a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-13a2 2 0 0 1 2-2zM15.5 3.5v17M6.8 9l3 3-3 3",
    stroke: "#0EA5E9",
  },
  // A ship's wheel (#D97706 brass amber).
  coordinator: {
    d: "M18 12a6 6 0 1 1-12 0 6 6 0 0 1 12 0zM13.6 12a1.6 1.6 0 1 1-3.2 0 1.6 1.6 0 0 1 3.2 0zM12 1.5v8.9M12 13.6v8.9M1.5 12h8.9M13.6 12h8.9M4.6 4.6l6.3 6.3M13.1 13.1l6.3 6.3M19.4 4.6l-6.3 6.3M10.9 13.1l-6.3 6.3",
    stroke: "#D97706",
  },
  // One core with three agents in orbit (#14B8A6 teal).
  "control-plane": {
    d: "M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0zM14 3.5a2 2 0 1 1-4 0 2 2 0 0 1 4 0zM6.5 17.5a2 2 0 1 1-4 0 2 2 0 0 1 4 0zM21.5 17.5a2 2 0 1 1-4 0 2 2 0 0 1 4 0zM12 5.5V9M9.5 13.7l-3.2 2.7M14.5 13.7l3.2 2.7",
    stroke: "#14B8A6",
  },
};

const ALIASES: Record<string, string> = {
  anthropic: "claude",
  openai: "codex",
  antigravity: "agy",
  gemini: "agy",
  "kiro-cli": "kiro",
  "cursor-cli": "cursor",
  darwin: "macos",
  mac: "macos",
  ubuntu: "linux",
  debian: "linux",
  alpine: "linux",
  tailnet: "tailscale",
  // Tool names that hosts still report for these roles.
  firstmate: "coordinator",
  "first-mate": "coordinator",
  omnigent: "control-plane",
  omni: "control-plane",
};

const own = <T,>(table: Record<string, T>, key: string): T | undefined =>
  Object.hasOwn(table, key) ? table[key] : undefined;

/** The registry key for an ID or alias. Unknown IDs pass through in lowercase. */
export function brandId(id: string): string {
  const key = id.trim().toLowerCase();
  return own(ALIASES, key) ?? key;
}

/** Whether an ID has a drawn mark, for lists where a monogram would be noise. */
export function hasBrandMark(id: unknown): id is string {
  if (typeof id !== "string") return false;
  const key = brandId(id);
  return Boolean(own(FILLED, key) ?? own(STROKED, key));
}

/** The first one or two letters or digits of an unknown ID. */
const monogram = (id: string) =>
  [...id.replace(/[^\p{L}\p{N}]/gu, "")].slice(0, 2).join("").toUpperCase() ||
  "?";

/** An inline brand mark for a known ID, or a calm monogram for any other one. */
export function BrandMark({
  id,
  size = 16,
  tone = "muted",
  colorMode = BRAND_MARK_COLOR_MODE,
  label,
  className,
}: BrandMarkProps) {
  const uid = useId().replace(/[^A-Za-z0-9_-]/g, "");
  const key = brandId(id);
  const filled = own(FILLED, key);
  const stroked = own(STROKED, key);
  const known = filled ?? stroked;
  const colored = colorMode === "color";
  // Scope gradient IDs per instance so hidden display:none workspaces never shadow visible marks.
  const gradId =
    colored && filled?.gradient ? `${filled.gradient.id}-${uid}` : undefined;
  return (
    <svg
      className={`brand-mark tone-${tone}${className ? ` ${className}` : ""}`}
      data-brand={known ? key : "monogram"}
      data-brand-mode={colorMode}
      width={size}
      height={size}
      viewBox={filled ? "0 0 96 96" : stroked ? "0 0 24 24" : "0 0 16 16"}
      focusable="false"
      {...(label
        ? { role: "img", "aria-label": label }
        : { "aria-hidden": true })}
    >
      {filled ? (
        <>
          {gradId && filled.gradient && (
            <defs>
              <linearGradient
                id={gradId}
                x1={filled.gradient.x1}
                y1={filled.gradient.y1}
                x2={filled.gradient.x2}
                y2={filled.gradient.y2}
              >
                {filled.gradient.stops.map((stop) => (
                  <stop
                    key={stop.offset}
                    offset={stop.offset}
                    stopColor={stop.color}
                  />
                ))}
              </linearGradient>
            </defs>
          )}
          {filled.parts
            .filter((part) => colored || !part.colorOnly)
            .map((part, i) => (
              <path
                key={i}
                d={part.d}
                fill={
                  !colored
                    ? "currentColor"
                    : gradId && part.fill.startsWith("url(#")
                      ? `url(#${gradId})`
                      : part.fill
                }
                fillRule="evenodd"
              />
            ))}
        </>
      ) : stroked ? (
        <path
          d={stroked.d}
          fill="none"
          stroke={colored ? stroked.stroke : "currentColor"}
          strokeWidth="1.8"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      ) : (
        <>
          <rect
            x="1"
            y="1"
            width="14"
            height="14"
            rx="3.5"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.2"
          />
          <text
            x="8"
            y="10.7"
            textAnchor="middle"
            fontSize="7.5"
            fontWeight="600"
            fill="currentColor"
          >
            {monogram(id)}
          </text>
        </>
      )}
    </svg>
  );
}
