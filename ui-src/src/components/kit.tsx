// Small drafting pieces shared by every sheet and by the inspector drawer.
import {
  createContext,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type ReactElement,
  type ReactNode,
  type DependencyList,
} from "react";
import {
  HEALTH_MARKS,
  lvl,
  Motion,
  type Mechanism,
} from "../stage/stageEngine";
import { harnessName } from "../vocab";
import { BrandMark } from "./BrandMark";
import { DomainIcon, type DomainIconName } from "./icons";

type Value = string | number | ReactElement | null | undefined | false;

/**
 * Lets a page give icons to the pills of a component it does not own, by pill
 * text. An `icon` on the pill itself wins.
 */
export const PillIcons = createContext<(text: string) => ReactNode>(() => null);

/**
 * A status pill. `quiet` drops the border and fill for secondary metadata
 * (scope, provenance, counts), so coloured pills stay reserved for status.
 */
export function Pill({
  tone = "",
  icon,
  title,
  quiet = false,
  children,
}: {
  tone?: string;
  icon?: ReactNode;
  title?: string;
  quiet?: boolean;
  children: ReactNode;
}) {
  const iconFor = useContext(PillIcons);
  return (
    <span className={`pill ${quiet ? "quiet " : ""}${tone}`} title={title}>
      {icon ?? iconFor([children].flat().join(""))}
      {children}
    </span>
  );
}

/** Harness names, each after its mark, read as one comma-separated list. */
export const HarnessNames = ({ ids }: { ids: string[] }) => (
  <span className="harness-names">
    {ids.map((id, index) => (
      <span key={id}>
        <BrandMark id={id} size={14} className="inline-icon" />
        {harnessName(id)}
        {index < ids.length - 1 && ", "}
      </span>
    ))}
  </span>
);

/** Marks without visible names. The group carries one accessible name. */
export const MarkRow = ({
  ids,
  label,
  strong = [],
}: {
  ids: string[];
  label: string;
  /** IDs drawn in full ink, such as agents that are running now. */
  strong?: string[];
}) =>
  ids.length ? (
    <span className="mark-row" role="img" aria-label={label} title={label}>
      {ids.map((id) => (
        <BrandMark
          key={id}
          id={id}
          size={14}
          tone={strong.includes(id) ? "ink" : "muted"}
        />
      ))}
    </span>
  ) : null;

export const Tags = ({
  children,
  className = "",
}: {
  children: ReactNode;
  className?: string;
}) => <div className={`tags ${className}`}>{children}</div>;

/** Label and value pairs. Rows without a value are left out. */
export function Values({
  rows,
  className = "",
}: {
  rows: [string, Value][];
  className?: string;
}) {
  return (
    <dl className={className ? `values ${className}` : "values"}>
      {rows
        .filter(([, value]) => value != null && value !== "" && value !== false)
        .map(([label, value]) => (
          <div key={label}>
            <dt title={label}>{label}</dt>
            <dd>{typeof value === "object" ? value : String(value)}</dd>
          </div>
        ))}
    </dl>
  );
}

export const Bullets = ({
  items,
  className = "",
}: {
  items: string[];
  className?: string;
}) => (
  <ul className={className}>
    {items.map((item, index) => (
      <li key={index}>{item}</li>
    ))}
  </ul>
);

/** Write to the clipboard when the browser allows it. Plain HTTP pages have no clipboard. */
export async function copyText(text: string): Promise<boolean> {
  try {
    if (!navigator.clipboard?.writeText) return false;
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** A copyable command. Without a clipboard the text is selected for a manual copy. */
export function Command({ text }: { text: string }) {
  const code = useRef<HTMLElement>(null);
  const [state, setState] = useState("Copy");
  useEffect(() => {
    if (state !== "Copied") return;
    const timer = window.setTimeout(() => setState("Copy"), 2000);
    return () => window.clearTimeout(timer);
  }, [state]);
  return (
    <div className="command">
      <code ref={code}>{text}</code>
      <button
        type="button"
        aria-label={`Copy ${text}`}
        onClick={async () => {
          if (await copyText(text)) return setState("Copied");
          const selection = window.getSelection();
          if (code.current && selection) {
            const range = document.createRange();
            range.selectNodeContents(code.current);
            selection.removeAllRanges();
            selection.addRange(range);
          }
          setState("Select and copy");
        }}
      >
        {state}
      </button>
      <span className="sr-only" role="status">
        {state === "Copied"
          ? `Copied ${text}`
          : state === "Select and copy"
            ? "Command selected. Use your keyboard to copy."
            : ""}
      </span>
    </div>
  );
}

export interface GaugeSpec {
  ratio: number;
  tone?: string;
  mark?: number;
}
const BAR_TICKS = Array.from(
  { length: 11 },
  (_, index) => `M${index * 10} ${index % 5 ? 7.5 : 6}V10`,
).join("");

/** A calibrated horizontal gauge. `mark` draws a threshold hairline. */
export function BarGauge({
  ratio,
  tone = "",
  mark,
  label,
}: GaugeSpec & { label: string }) {
  return (
    <svg
      className="dia bar"
      viewBox="0 0 100 10"
      preserveAspectRatio="none"
      role="img"
      aria-label={label}
    >
      <rect y="1" width="100" height="5" className="bar-track" />
      <rect
        y="1"
        width="100"
        height="5"
        className={`bar-fill ${lvl(ratio)} ${tone}`}
      />
      <path d={BAR_TICKS} className="bar-ticks" />
      {mark != null && (
        <path
          d={`M${Number((mark * 100).toFixed(2))} 0V10`}
          className="bar-mark"
        />
      )}
    </svg>
  );
}

export function GaugeRow({
  label,
  icon,
  value,
  gauge,
  onClick,
}: {
  label: string;
  icon?: ReactNode;
  value: string;
  gauge: GaugeSpec;
  onClick?: () => void;
}) {
  const body = (
    <>
      <span className="gauge-line">
        <span>
          {icon}
          {label}
        </span>
        <span>{value}</span>
      </span>
      <BarGauge {...gauge} label={`${label}: ${value}`} />
    </>
  );
  return onClick ? (
    <button type="button" className="gauge-row" onClick={onClick}>
      {body}
    </button>
  ) : (
    <div className="gauge-row">{body}</div>
  );
}

export interface Segment {
  weight: number;
  label: string;
  tone: string;
}
/** A proportional bar of clickable segments. Zero-weight segments are skipped. */
export function SegBar<S extends Segment>({
  segments,
  label,
  onPick,
}: {
  segments: S[];
  label: string;
  onPick: (segment: S) => void;
}) {
  const total = segments.reduce((sum, segment) => sum + segment.weight, 0);
  let x = 0;
  return (
    <svg
      className="dia seg"
      viewBox="0 0 1000 26"
      preserveAspectRatio="none"
      role="group"
      aria-label={label}
    >
      <rect width="1000" height="26" className="bar-track" />
      {segments
        .filter((segment) => segment.weight)
        .map((segment, index) => {
          const width = (segment.weight / total) * 1000;
          const at = x;
          x += width;
          return (
            <g
              key={index}
              className={`hot seg-part ${segment.tone}`}
              role="button"
              tabIndex={0}
              aria-label={segment.label}
              onClick={() => onPick(segment)}
              onKeyDown={(event) => {
                if (event.key === "Enter" || event.key === " ") {
                  event.preventDefault();
                  onPick(segment);
                }
              }}
            >
              <title>{segment.label}</title>
              <rect
                x={at + 1}
                y="1"
                width={Math.max(1, width - 2)}
                height="24"
              />
            </g>
          );
        })}
    </svg>
  );
}

export function Banner({
  tone = "",
  title,
  icon,
  children,
}: {
  tone?: string;
  title: string;
  icon?: DomainIconName;
  children?: ReactNode;
}) {
  return (
    <div className={`banner ${tone}`}>
      <strong>
        {icon && <DomainIcon name={icon} className="inline-icon" />}
        {title}
      </strong>
      {typeof children === "string" ? <p>{children}</p> : children}
    </div>
  );
}

/** Only an http or https address from the API becomes a link. */
export function Ext({
  url,
  label = "Open in MLflow UI ↗",
}: {
  url?: string | null;
  label?: string;
}) {
  if (!/^https?:\/\//.test(url ?? "")) return null;
  return (
    <a
      className="ext"
      href={url ?? undefined}
      target="_blank"
      rel="noopener noreferrer"
    >
      {label}
    </a>
  );
}

/** A filled dot means present and a hollow ring means missing. */
export function Checks({
  rows,
  className = "",
}: {
  rows: [string, boolean][];
  className?: string;
}) {
  return (
    <div className={`checks ${className}`}>
      {rows.map(([label, on]) => (
        <span key={label} className={on ? "on" : ""}>
          {label}
          <i className="sr-only">{on ? ", present" : ", missing"}</i>
        </span>
      ))}
    </div>
  );
}

export function ListRow({
  title,
  icon,
  tag,
  sub,
  onClick,
  pressed,
  children,
}: {
  title: string;
  icon?: ReactNode;
  tag?: string;
  sub?: string;
  onClick?: () => void;
  pressed?: boolean;
  children?: ReactNode;
}) {
  const body = (
    <>
      <span className="row-top">
        <span className="row-title" title={title}>
          {icon}
          {title}
        </span>
        {tag && <span className="hint">{tag}</span>}
        {children}
      </span>
      {sub && <span className="hint">{sub}</span>}
    </>
  );
  return onClick ? (
    <button
      type="button"
      className="row"
      onClick={onClick}
      aria-pressed={pressed}
    >
      {body}
    </button>
  ) : (
    <div className="row">{body}</div>
  );
}

/**
 * Mount one engine mechanism in a frame. The mechanism is rebuilt when `deps`
 * change, joins the shared clock while mounted and leaves it on cleanup.
 */
export function Mount({
  build,
  deps,
  className = "dia-frame",
}: {
  build: () => Mechanism | null;
  deps: DependencyList;
  className?: string;
}) {
  const frame = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const target = frame.current;
    const mechanism = build();
    if (!target || !mechanism) return;
    target.replaceChildren(mechanism.root);
    const tick = mechanism.tick;
    const leave = tick
      ? Motion.add({
          active: () =>
            mechanism.root.isConnected && !mechanism.root.closest("[hidden]"),
          tick,
        })
      : undefined;
    return () => {
      leave?.();
      mechanism.root.remove();
    };
    // The caller lists what the mechanism reads.
  }, deps);
  return <div ref={frame} className={className} />;
}

export const LockGlyph = () => (
  <svg className="lock" viewBox="0 0 16 16" aria-hidden="true">
    <path d="M4.5 7V5a3.5 3.5 0 0 1 7 0v2M3 7h10v7H3z" />
  </svg>
);

/** Shared status ring used across every workspace and inspector. */
export function StatusIcon({
  tone = "",
  label,
}: {
  tone?: string;
  label?: string;
}) {
  return (
    <svg
      className={`health status-icon ${tone || "off"}`}
      viewBox="-8 -8 16 16"
      {...(label
        ? { role: "img", "aria-label": label }
        : { "aria-hidden": true })}
    >
      {label && <title>{label}</title>}
      <circle r="6.2" />
      {HEALTH_MARKS[tone] && <path d={HEALTH_MARKS[tone]} />}
    </svg>
  );
}

/** Muted redaction badge used anywhere Studio displays redacted text. */
export const SecretsHidden = () => (
  <span
    className="secrets-hidden"
    title="Keel removes tokens and other secrets before showing this."
  >
    <LockGlyph />
    Secrets hidden
  </span>
);

/** Keeps CLI commands tucked behind a calm disclosure instead of on-screen prose. */
export function CommandDisclosure({
  commands,
  label,
}: {
  commands: string | string[];
  label?: string;
}) {
  const list = Array.isArray(commands) ? commands : [commands];
  const filtered = list.filter(Boolean);
  if (!filtered.length) return null;
  // Keyed by its commands so a new command never opens already expanded.
  return (
    <details key={filtered.join("\n")} className="command-disclosure">
      <summary>
        {label ?? (filtered.length > 1 ? "Show commands" : "Show command")}
      </summary>
      <div className="command-disclosure-list">
        {filtered.map((text, index) => (
          <Command key={`${index}:${text}`} text={text} />
        ))}
      </div>
    </details>
  );
}

let activeInfoTipClose: (() => void) | null = null;

function supportsAnchorTopLayer(): boolean {
  return (
    typeof CSS !== "undefined" &&
    typeof HTMLElement !== "undefined" &&
    "showPopover" in HTMLElement.prototype &&
    CSS.supports("anchor-name", "--a") &&
    (CSS.supports("position-area", "bottom span-right") ||
      CSS.supports("inset-area", "bottom span-right"))
  );
}

function findClippingRight(el: HTMLElement): number {
  let limit = typeof window !== "undefined" ? window.innerWidth - 16 : 1024;
  let parent = el.parentElement;
  while (parent && parent !== document.body) {
    const overflowX = getComputedStyle(parent).overflowX;
    if (overflowX !== "visible") {
      limit = Math.min(limit, parent.getBoundingClientRect().right - 12);
    }
    parent = parent.parentElement;
  }
  return limit;
}

/** Subtle progressive-disclosure tooltip button. Keeps concept copy hidden until requested. */
export function InfoTip({
  label,
  text,
  className = "",
}: {
  label: string;
  text: string;
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const [alignRight, setAlignRight] = useState(false);
  const rootRef = useRef<HTMLSpanElement>(null);
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLSpanElement>(null);
  const popId = useId();
  const useTopLayer = supportsAnchorTopLayer();

  useEffect(() => {
    if (!open) return;
    const closeSelf = () => setOpen(false);
    if (activeInfoTipClose && activeInfoTipClose !== closeSelf) {
      activeInfoTipClose();
    }
    activeInfoTipClose = closeSelf;

    const popEl = popRef.current as
      | (HTMLSpanElement & {
          showPopover?: () => void;
          hidePopover?: () => void;
        })
      | null;
    if (useTopLayer && popEl?.showPopover) {
      try {
        popEl.showPopover();
      } catch {
        // Fallback when top-layer popover cannot open in non-visual hosts.
      }
    } else if (rootRef.current && typeof window !== "undefined") {
      const rect = rootRef.current.getBoundingClientRect();
      const clipRight = findClippingRight(rootRef.current);
      setAlignRight(rect.left + 304 > clipRight && rect.right > 220);
    }

    const onPointerDown = (event: Event) => {
      if (!rootRef.current?.contains(event.target as Node)) {
        setOpen(false);
      }
    };
    const onFocusIn = (event: FocusEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.key === "Escape" &&
        rootRef.current?.contains(event.target as Node)
      ) {
        event.stopPropagation();
        setOpen(false);
        btnRef.current?.focus();
      }
    };
    const onNav = () => setOpen(false);
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("mousedown", onPointerDown, true);
    document.addEventListener("focusin", onFocusIn, true);
    document.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("hashchange", onNav);
    window.addEventListener("popstate", onNav);
    return () => {
      if (activeInfoTipClose === closeSelf) {
        activeInfoTipClose = null;
      }
      if (useTopLayer && popEl?.hidePopover) {
        try {
          popEl.hidePopover();
        } catch {
          // Ignore already-closed popover state on teardown.
        }
      }
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("mousedown", onPointerDown, true);
      document.removeEventListener("focusin", onFocusIn, true);
      document.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("hashchange", onNav);
      window.removeEventListener("popstate", onNav);
    };
  }, [open, useTopLayer]);

  return (
    <span
      ref={rootRef}
      className={className ? `infotip ${className}` : "infotip"}
      onBlur={(event) => {
        const next = event.relatedTarget as Node | null;
        if (next && !rootRef.current?.contains(next)) {
          setOpen(false);
        }
      }}
    >
      <button
        ref={btnRef}
        type="button"
        className="infotip-btn"
        aria-label={label}
        aria-expanded={open}
        aria-controls={open ? popId : undefined}
        onClick={(event) => {
          event.stopPropagation();
          setOpen((prev) => !prev);
        }}
      >
        ?
      </button>
      {open && (
        <span
          ref={popRef}
          id={popId}
          role="note"
          aria-label={label}
          {...(useTopLayer
            ? ({ popover: "manual" } as Record<string, string>)
            : {})}
          className={`infotip-pop ${useTopLayer ? "is-toplayer" : alignRight ? "is-right" : ""}`}
          onClick={(event) => event.stopPropagation()}
        >
          {text}
        </span>
      )}
    </span>
  );
}

/** Calm rotating arc-spinner for live actions and experiment runs. */
export function LiveSpinner({ size = 14 }: { size?: 12 | 14 | 16 }) {
  return (
    <svg
      className="keel-spinner"
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
      focusable="false"
    >
      <circle
        cx="8"
        cy="8"
        r="5.8"
        stroke="currentColor"
        strokeOpacity="0.22"
        strokeWidth="1.75"
      />
      <path
        d="M8 2.2a5.8 5.8 0 0 1 5.8 5.8"
        stroke="currentColor"
        strokeWidth="1.75"
        strokeLinecap="round"
      />
    </svg>
  );
}

/** Crisp drawn checkmark for completed actions (instant under reduced motion). */
export function CheckDraw({ size = 14 }: { size?: 12 | 14 | 16 }) {
  return (
    <svg
      className="keel-check"
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
      focusable="false"
    >
      <path
        d="M3.2 8.4 6.5 11.6 12.8 4.8"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

// --- Shape-coded state glyphs (P2-1, P2-7) -----------------------------------

/** The six lifecycle shapes plus the healthy/succeeded check. */
export type GlyphShape =
  | "arc"
  | "ring"
  | "diamond"
  | "dashed-ring"
  | "square"
  | "square-bad"
  | "check";
/** Glyph tones. Green (`good`) is reserved for healthy or succeeded. */
export type GlyphTone = "info" | "muted" | "warn" | "bad" | "good";
export interface GlyphSpec {
  shape: GlyphShape;
  tone: GlyphTone;
  word: string;
}

const GLYPHS: Record<string, [GlyphShape, GlyphTone]> = {
  working: ["arc", "info"],
  starting: ["dashed-ring", "info"],
  idle: ["ring", "muted"],
  waiting: ["dashed-ring", "muted"],
  recovering: ["dashed-ring", "warn"],
  reconnecting: ["dashed-ring", "muted"],
  stopping: ["dashed-ring", "muted"],
  // Fail closed: an incomplete probe needs the same attention as a failure.
  unknown: ["square-bad", "bad"],
  "needs you": ["diamond", "warn"],
  "you're in control": ["diamond", "warn"],
  "handed back": ["ring", "muted"],
  stopped: ["square", "muted"],
  blocked: ["square-bad", "bad"],
  failed: ["square-bad", "bad"],
  "not delivered": ["square-bad", "bad"],
  "outcome unknown": ["diamond", "warn"],
  online: ["ring", "muted"],
  checking: ["dashed-ring", "muted"],
  warning: ["diamond", "warn"],
  critical: ["square-bad", "bad"],
  offline: ["square", "bad"],
  // A machine whose worker scan failed: its workers are not known (Spec 40).
  "scan incomplete": ["square-bad", "bad"],
  // Worktree states (P3-2): stale and broken are flagged by shape.
  clean: ["ring", "muted"],
  changed: ["ring", "info"],
  stale: ["dashed-ring", "warn"],
  broken: ["square-bad", "bad"],
  healthy: ["check", "good"],
  succeeded: ["check", "good"],
  delivered: ["check", "good"],
};

/** The glyph for a state word. Unknown words fall back to a muted dashed ring. */
export function stateGlyph(state: string): GlyphSpec {
  const word = state === "Human Driving" ? "You're in control" : state;
  const [shape, tone] = GLYPHS[word.toLowerCase()] ?? ["dashed-ring", "muted"];
  return { shape, tone, word };
}

const reducedMotion = () =>
  typeof window !== "undefined" &&
  typeof window.matchMedia === "function" &&
  Boolean(window.matchMedia("(prefers-reduced-motion: reduce)")?.matches);

function GlyphSvg({ spec, live }: { spec: GlyphSpec; live: boolean }) {
  const { shape } = spec;
  return (
    <svg
      className={`state-glyph ${shape} ${spec.tone}${live && shape === "arc" ? " is-live" : ""}`}
      viewBox="-8 -8 16 16"
      aria-hidden="true"
      focusable="false"
      data-shape={shape}
    >
      {shape === "arc" && <path d="M5.6 0A5.6 5.6 0 1 1 0 -5.6" />}
      {shape === "ring" && <circle r="5.6" />}
      {shape === "dashed-ring" && <circle r="5.6" className="dashed" />}
      {shape === "diamond" && (
        <path className="fill" d="M0 -6.4 6.4 0 0 6.4 -6.4 0Z" />
      )}
      {shape === "square" && (
        <rect x="-4.8" y="-4.8" width="9.6" height="9.6" />
      )}
      {shape === "square-bad" && (
        <>
          <rect className="fill" x="-5.2" y="-5.2" width="10.4" height="10.4" />
          <path className="knock" d="M-2.2 -2.2 2.2 2.2M2.2 -2.2-2.2 2.2" />
        </>
      )}
      {shape === "check" && (
        <>
          <circle r="5.8" />
          <path d="M-2.8 0.2-0.9 2.2 2.9-2" />
        </>
      )}
    </svg>
  );
}

/**
 * A shape-coded state glyph. Pair it with the state word: pass `decorative`
 * when the word is visible beside it, otherwise it carries its own name.
 * State changes crossfade over 140 ms with both glyphs mounted in one fixed
 * slot, so rows never shift. The crossfade is driven by the state value, so a
 * pushed change animates once and a later poll with the same state does not.
 */
export function StateGlyph({
  state,
  decorative = false,
  label,
  animate = true,
}: {
  state: string;
  decorative?: boolean;
  label?: string;
  /** False freezes the working arc even outside reduced motion. */
  animate?: boolean;
}) {
  const spec = stateGlyph(state);
  const key = `${spec.shape}|${spec.tone}|${spec.word}`;
  const [shown, setShown] = useState({ key, spec, seq: 0 });
  const [out, setOut] = useState<{
    key: string;
    spec: GlyphSpec;
    seq: number;
  } | null>(null);
  if (shown.key !== key) {
    setOut(reducedMotion() ? null : shown);
    setShown({ key, spec, seq: shown.seq + 1 });
  }
  useEffect(() => {
    if (!out) return;
    const timer = window.setTimeout(() => setOut(null), 140);
    return () => window.clearTimeout(timer);
  }, [out]);
  const name = label ?? spec.word;
  return (
    <span
      className="glyph-slot"
      data-state={spec.word}
      data-transitions={shown.seq}
      {...(decorative
        ? { "aria-hidden": true }
        : { role: "img", "aria-label": name, title: name })}
    >
      {out && (
        <span key={`out-${out.seq}`} className="glyph-layer is-out">
          <GlyphSvg spec={out.spec} live={false} />
        </span>
      )}
      <span
        key={`in-${shown.seq}`}
        className={`glyph-layer${shown.seq > 0 ? " is-in" : ""}`}
      >
        <GlyphSvg spec={shown.spec} live={animate} />
      </span>
    </span>
  );
}

/** A glyph and its word, read as one status. */
export function StateBadge({
  state,
  title,
  className = "",
}: {
  state: string;
  title?: string;
  className?: string;
}) {
  const spec = stateGlyph(state);
  return (
    <span
      className={`state-badge ${spec.tone} ${className}`.trim()}
      title={title}
    >
      <StateGlyph state={state} decorative />
      {spec.word}
    </span>
  );
}

// --- Delivery receipts (P2-10) -------------------------------------------------

/** How a host reports back: a live helper, SSH polling, or this machine. */
export type DeliveryMode = "live" | "polling" | "local";
export type DeliveryPhase =
  "idle" | "sending" | "slow" | "sent" | "delivered" | "failed" | "unknown";
/** A live host that has not acknowledged within this long shows a spinner. */
export const ACK_SPINNER_MS = 1500;

export interface Delivery {
  phase: DeliveryPhase;
  error: string;
  /**
   * Send once. A response counts as delivered only when it explicitly
   * acknowledges the delivery (see `isAcknowledged`); otherwise the send
   * stays pending until `confirm` sees the acknowledgement arrive.
   */
  send: (run: () => Promise<unknown>) => Promise<void>;
  /** Repeat the last send. */
  retry: () => void;
  /** The acknowledgement arrived after the response (a poll or push). */
  confirm: () => void;
  reset: () => void;
}

const ACK_STATUSES = new Set(["delivered", "acknowledged", "acked"]);

/**
 * True when the server says it cannot tell whether the send landed (an
 * interrupted transport). Neither delivered nor failed: the operator checks
 * again instead of resending blind.
 */
export function isOutcomeUnknown(response: unknown): boolean {
  if (!response || typeof response !== "object") return false;
  const status = (response as Record<string, unknown>).status;
  return typeof status === "string" && status.toLowerCase() === "unknown";
}

/** True when the server reports nothing was written. */
function isRefused(response: unknown): boolean {
  if (!response || typeof response !== "object") return false;
  const status = (response as Record<string, unknown>).status;
  return (
    typeof status === "string" &&
    ["failed", "not_delivered"].includes(status.toLowerCase())
  );
}

/**
 * True only when a send's response explicitly confirms delivery: `ack`,
 * `delivered`, or a delivered status. An empty or merely accepted response
 * is not an acknowledgement.
 */
export function isAcknowledged(response: unknown): boolean {
  if (!response || typeof response !== "object") return false;
  const row = response as Record<string, unknown>;
  return (
    row.ack === true ||
    row.acknowledged === true ||
    row.delivered === true ||
    (typeof row.status === "string" &&
      ACK_STATUSES.has(row.status.toLowerCase()))
  );
}

/**
 * The delivery state machine. A response that acknowledges delivery marks it
 * Delivered. Without an acknowledgement, live and local hosts stay pending
 * (a spinner appears after 1.5 s) and SSH-polling hosts say "sent"; only
 * `confirm` — a later poll or push that saw the acknowledgement — marks them
 * delivered, so the UI never fakes an ack. A receipt's own `status` wins:
 * `sent` (written, unconfirmed), `failed` (not written) or `unknown`.
 */
export function useDelivery(mode: DeliveryMode): Delivery {
  const [phase, setPhase] = useState<DeliveryPhase>("idle");
  const [error, setError] = useState("");
  const last = useRef<(() => Promise<unknown>) | null>(null);
  const seq = useRef(0);
  const timer = useRef<number | undefined>(undefined);
  const modeRef = useRef(mode);
  modeRef.current = mode;
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const send = async (run: () => Promise<unknown>) => {
    last.current = run;
    const id = ++seq.current;
    window.clearTimeout(timer.current);
    setError("");
    setPhase("sending");
    timer.current = window.setTimeout(() => {
      if (seq.current === id) setPhase((p) => (p === "sending" ? "slow" : p));
    }, ACK_SPINNER_MS);
    const settle = (next: DeliveryPhase, detail = "") => {
      window.clearTimeout(timer.current);
      setError(detail);
      setPhase(next);
    };
    try {
      const response = await run();
      if (seq.current !== id) return;
      const receipt = (response ?? {}) as Record<string, unknown>;
      const reason = typeof receipt.reason === "string" ? receipt.reason : "";
      if (isAcknowledged(response)) settle("delivered");
      else if (isRefused(response)) settle("failed", reason);
      else if (isOutcomeUnknown(response)) settle("unknown", reason);
      else if (receipt.status === "sent" || modeRef.current === "polling")
        settle("sent");
      // Live or local without an ack: stay pending; the spinner timer runs on.
    } catch (reason) {
      if (seq.current !== id) return;
      window.clearTimeout(timer.current);
      setError(reason instanceof Error ? reason.message : "");
      setPhase("failed");
    }
  };
  return {
    phase,
    error,
    send,
    retry: () => {
      if (last.current) void send(last.current);
    },
    confirm: () => {
      window.clearTimeout(timer.current);
      setPhase((p) =>
        p === "sent" || p === "sending" || p === "slow" || p === "unknown"
          ? "delivered"
          : p,
      );
    },
    reset: () => {
      seq.current += 1;
      window.clearTimeout(timer.current);
      setPhase("idle");
      setError("");
    },
  };
}

/** The receipt line for one send, announced politely to screen readers. */
export function DeliveryReceipt({
  delivery,
  failedText,
  onRetry = delivery.retry,
  onCheck = delivery.retry,
}: {
  delivery: Delivery;
  /** What Retry would resend, shown beside it so the two always match. */
  failedText?: string;
  /** Resend after a refusal. Defaults to repeating the last send. */
  onRetry?: () => void;
  /** Ask again about an unknown outcome without sending anything new. */
  onCheck?: () => void;
}) {
  const { phase } = delivery;
  return (
    <span
      className={`delivery-receipt is-${phase}`}
      role="status"
      aria-live="polite"
    >
      {phase === "slow" && (
        <>
          <LiveSpinner size={14} />
          Sending…
        </>
      )}
      {phase === "sent" && (
        <>
          <StateGlyph state="Waiting" decorative />
          Sent · confirming on next check
        </>
      )}
      {phase === "delivered" && (
        <>
          <CheckDraw size={14} />
          Delivered
        </>
      )}
      {phase === "unknown" && (
        <>
          <StateGlyph state="Unknown" decorative />
          <span title={delivery.error || undefined}>Outcome unknown</span>
          <span aria-hidden="true">·</span>
          {/* The same request again: the server replays, never resends. */}
          <button type="button" className="link-button" onClick={onCheck}>
            Check again
          </button>
        </>
      )}
      {phase === "failed" && (
        <>
          <StateGlyph state="Not delivered" decorative />
          <span title={delivery.error || undefined}>Not delivered</span>
          {failedText && <q className="delivery-failed-text">{failedText}</q>}
          <span aria-hidden="true">·</span>
          <button type="button" className="link-button" onClick={onRetry}>
            Retry
          </button>
        </>
      )}
    </span>
  );
}
