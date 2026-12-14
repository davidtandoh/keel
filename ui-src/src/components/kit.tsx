// Small drafting pieces shared by every sheet and by the inspector drawer.
import {
  useEffect,
  useRef,
  useState,
  type ReactNode,
  type DependencyList,
} from "react";
import { lvl, Motion, type Mechanism } from "../stage/stageEngine";

type Value = string | number | null | undefined | false;

export const Pill = ({
  tone = "",
  children,
}: {
  tone?: string;
  children: ReactNode;
}) => <span className={`pill ${tone}`}>{children}</span>;

export const Tags = ({
  children,
  className = "",
}: {
  children: ReactNode;
  className?: string;
}) => <div className={`tags ${className}`}>{children}</div>;

/** Label and value pairs. Rows without a value are left out. */
export function Values({ rows }: { rows: [string, Value][] }) {
  return (
    <dl className="values">
      {rows
        .filter(([, value]) => value != null && value !== "" && value !== false)
        .map(([label, value]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>{String(value)}</dd>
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
          setState("Selected");
        }}
      >
        {state}
      </button>
      <span className="sr-only" role="status">
        {state === "Copied"
          ? `Copied ${text}`
          : state === "Selected"
            ? "Command selected. Use your keyboard to copy."
            : ""}
      </span>
    </div>
  );
}

// A hint that reads as a sentence stays prose. Anything else is a command.
export const HintNode = ({ hint }: { hint: string }) =>
  /^[A-Z][a-z]+ /.test(hint) ? (
    <p className="hint">{hint}</p>
  ) : (
    <Command text={hint} />
  );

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
  value,
  gauge,
  onClick,
}: {
  label: string;
  value: string;
  gauge: GaugeSpec;
  onClick?: () => void;
}) {
  const body = (
    <>
      <span className="gauge-line">
        <span>{label}</span>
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
  children,
}: {
  tone?: string;
  title: string;
  children?: ReactNode;
}) {
  return (
    <div className={`banner ${tone}`}>
      <strong>{title}</strong>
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
  tag,
  sub,
  onClick,
  pressed,
  children,
}: {
  title: string;
  tag?: string;
  sub?: string;
  onClick?: () => void;
  pressed?: boolean;
  children?: ReactNode;
}) {
  const body = (
    <>
      <span className="row-top">
        <span>{title}</span>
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
