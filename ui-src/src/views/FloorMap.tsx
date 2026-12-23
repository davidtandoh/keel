// The default Floor: one card per machine and one wire per connection.
// Cards are plain HTML, so the theme, focus ring and text size come for free.
import { useLayoutEffect, useRef, useState } from "react";
import { Laptop, Plus, Server } from "lucide-react";
import { BrandMark } from "../components/BrandMark";
import { MarkRow, StateGlyph } from "../components/kit";
import { StatusIcon } from "../components/TraceStatus";
import {
  HostConnectionCue,
  type ConnectionMode,
} from "../components/PeerHealth";
import { groupClass } from "../lib/groupTint";
import { plural } from "../format";
import { harnessName } from "../vocab";
import type { FloorLink, FloorModel, HostView } from "../stage/stageEngine";

/** One plain word and one icon tone. Green needs a complete healthy reading. */
export function hostStatus(host: HostView): [word: string, tone: string] {
  if (host.health === "Offline") return ["Offline", "bad"];
  if (host.tone === "pending")
    return [host.health === "Unknown" ? "Unknown" : "Checking", ""];
  if (host.red) return ["Critical", "bad"];
  if (host.outline) return ["Warning", "warn"];
  const gauges = Object.values(host.gauges ?? {});
  // A diagnostic gauge only has to be measured; its tone is advisory.
  return gauges.length &&
    gauges.every(({ tone, diagnostic }) =>
      diagnostic ? tone !== "pending" : tone === "good",
    )
    ? ["Healthy", "good"]
    : ["Online", ""];
}

/** The answer to "is my fleet fine?" in one line. */
export function fleetVerdict(hosts: HostView[]): [text: string, tone: string] {
  const tones = hosts.map((host) => hostStatus(host)[1]);
  const troubled = tones.filter((tone) => tone === "bad" || tone === "warn");
  const total = plural(hosts.length, "machine");
  if (!hosts.length) return ["No machines yet", ""];
  if (troubled.length)
    return [
      hosts.length === 1
        ? "This machine needs attention"
        : `${troubled.length} of ${total} ${troubled.length === 1 ? "needs" : "need"} attention`,
      tones.includes("bad") ? "bad" : "warn",
    ];
  if (tones.every((tone) => tone === "good"))
    return [
      hosts.length === 1
        ? "This machine is healthy"
        : `All ${total} are healthy`,
      "good",
    ];
  return [
    hosts.some((host) => host.tone === "pending")
      ? `Waiting for readings from ${total}`
      : `${total} online, some readings missing`,
    "",
  ];
}

const WIRES: Record<FloorLink["type"], { word: string; lane: number }> = {
  control: { word: "Control", lane: -1 },
  ssh: { word: "SSH", lane: 0 },
  trace: { word: "Traces", lane: 1 },
};
const LANE_GAP = 20;

interface Wire {
  link: FloorLink;
  path: string;
  at: [number, number];
}
interface Box {
  x: number;
  top: number;
  bottom: number;
}

/** Wires leave the lower edge of one card and enter the upper edge of the next. */
export function wirePath(
  from: Box,
  to: Box,
  lane: number,
): Pick<Wire, "path" | "at"> {
  const shift = lane * LANE_GAP;
  const [x1, x2] = [from.x + shift, to.x + shift];
  const down = from.bottom <= to.top;
  if (!down && to.bottom > from.top) {
    // Machines in one row connect through an arc below their cards.
    const [y1, y2] = [from.bottom, to.bottom];
    const dip = Math.max(y1, y2) + 48 + lane * 10;
    return {
      path: `M${x1} ${y1}C${x1} ${dip} ${x2} ${dip} ${x2} ${y2}`,
      at: [(x1 + x2) / 2, (y1 + y2 + 6 * dip) / 8],
    };
  }
  const [y1, y2] = down ? [from.bottom, to.top] : [from.top, to.bottom];
  const mid = (y1 + y2) / 2;
  return {
    path: `M${x1} ${y1}C${x1} ${mid} ${x2} ${mid} ${x2} ${y2}`,
    at: [(x1 + x2) / 2, mid],
  };
}

const linkId = (link: FloorLink) => `${link.type}:${link.from}>${link.to}`;

export function FloorMap({
  model,
  layers,
  selected,
  os = {},
  active = {},
  onPick,
  onAdd,
  tints = new Map(),
  modes = {},
  workers = {},
  onWorkers,
}: {
  model: FloorModel;
  layers: Record<string, boolean>;
  selected: string | null;
  /** Reported operating system by host ID. */
  os?: Record<string, string | undefined>;
  /** Harnesses with a running worker, by host ID. */
  active?: Record<string, string[]>;
  onPick: (kind: string, id: string) => void;
  onAdd: () => void;
  /** Stable machine tint indexes (secondary cue). */
  tints?: Map<string, number>;
  /** Connection mode by host ID; local hosts are absent or null. */
  modes?: Record<string, ConnectionMode | null>;
  /** Worker count by host ID. */
  workers?: Record<string, number>;
  /** Show Workers filtered to one machine. */
  onWorkers?: (id: string) => void;
}) {
  const sheet = useRef<HTMLDivElement>(null);
  const [wires, setWires] = useState<Wire[]>([]);
  const { hosts, links, providers, alerts } = model;
  // The machine with the most connections sits on top as the hub.
  const degree = (id: string) =>
    links.filter(({ from, to }) => from === id || to === id).length;
  const hub = hosts.reduce<HostView | undefined>(
    (best, host) => (best && degree(best.id) >= degree(host.id) ? best : host),
    undefined,
  );
  const rest = hosts.filter((host) => host !== hub);
  const solo = hosts.length === 1;

  useLayoutEffect(() => {
    const root = sheet.current;
    if (!root) return;
    const measure = () => {
      const boxes = new Map<string, Box>();
      for (const node of root.querySelectorAll<HTMLElement>("[data-host]")) {
        boxes.set(node.dataset.host ?? "", {
          x: node.offsetLeft + node.offsetWidth / 2,
          top: node.offsetTop,
          bottom: node.offsetTop + node.offsetHeight,
        });
      }
      setWires(
        links.flatMap((link) => {
          const from = boxes.get(link.from),
            to = boxes.get(link.to);
          return from && to
            ? [{ link, ...wirePath(from, to, WIRES[link.type].lane) }]
            : [];
        }),
      );
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(root);
    return () => observer.disconnect();
  }, [links, hosts, layers.boundaries, layers.quota]);

  const card = (host: HostView) => {
    const [word, tone] = hostStatus(host);
    const flagged = alerts.filter(
      ({ kind, id }) => kind === "host" && id === host.id,
    ).length;
    const count = layers.alerts ? host.issues.length + flagged : 0;
    const Glyph = host.profile === "laptop" ? Laptop : Server;
    const details = `floor-map-${host.id}`;
    const running = active[host.id] ?? [];
    const agents = [
      ...new Set([
        ...running,
        ...host.harnesses
          .filter(({ present }) => present)
          .map(({ name }) => name),
      ]),
    ];
    const system = os[host.id];
    return (
      <li
        key={host.id}
        data-host={host.id}
        className={`fm-node ${groupClass(tints, host.id)} ${selected === host.id ? "is-selected" : ""}`}
      >
        <button
          type="button"
          className={`fm-card group-bar group-tinted ${tone}`}
          aria-pressed={selected === host.id}
          aria-label={[host.id, word, count && plural(count, "alert")]
            .filter(Boolean)
            .join(", ")}
          aria-describedby={details}
          onClick={() => onPick("host", host.id)}
        >
          <span className="fm-glyph" aria-hidden="true">
            <Glyph size={18} strokeWidth={1.6} />
          </span>
          <span className="fm-name">{host.title}</span>
          <span className={`fm-status ${tone}`}>
            <StateGlyph state={word} decorative />
            {word}
          </span>
          <HostConnectionCue mode={modes[host.id] ?? null} />
          {(system || agents.length > 0) && (
            <span className="fm-marks" aria-hidden="true">
              {system && <BrandMark id={system} size={14} />}
              <MarkRow
                ids={agents}
                strong={running}
                label={[
                  running.length &&
                    `Running: ${running.map(harnessName).join(", ")}`,
                  `Agents: ${agents.map(harnessName).join(", ")}`,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              />
            </span>
          )}
          {count > 0 && (
            <span className="fm-count" title={plural(count, "alert")}>
              {count}
            </span>
          )}
        </button>
        {onWorkers && (workers[host.id] ?? 0) > 0 && (
          <button
            type="button"
            className="fm-workers"
            aria-label={`Show ${plural(workers[host.id], "worker")} on ${host.id}`}
            onClick={() => onWorkers(host.id)}
          >
            {plural(workers[host.id], "worker")} →
          </button>
        )}
        <span id={details} className="fm-more">
          {host.plate.map(([text], index) => (
            <span key={index}>{text}</span>
          ))}
          {host.issues.map((issue, index) => (
            <span key={`issue-${index}`} className={issue.tone}>
              {issue.label} · {issue.detail}
            </span>
          ))}
        </span>
      </li>
    );
  };

  return (
    // The map scrolls on its own when the fleet outgrows the screen, so it
    // is a named, focusable region that keyboard users can scroll too.
    <div className="fm" role="region" aria-label="Fleet map" tabIndex={0}>
      <div ref={sheet} className="fm-sheet">
        {wires.length > 0 && (
          <svg className="fm-wires" role="group" aria-label="Connections">
            {wires
              .filter(
                ({ link }) => layers[link.type === "trace" ? "trace" : "ssh"],
              )
              .map(({ link, path, at }) => {
                const held = link.paused || link.still;
                // A wire to an unreachable machine carries nothing.
                const down = hosts.some(
                  ({ id, offline }) =>
                    offline && (id === link.from || id === link.to),
                );
                const state = down ? "offline" : held ? "held" : "";
                const { word } = WIRES[link.type];
                return (
                  <g
                    key={linkId(link)}
                    className={`fm-wire ${link.type} ${down ? "is-down" : held ? "is-held" : ""}`}
                    role="button"
                    tabIndex={0}
                    aria-label={`${word} from ${link.from} to ${link.to}${state && `, ${state}`}`}
                    onClick={() => onPick("link", linkId(link))}
                    onKeyDown={(event) => {
                      if (event.key !== "Enter" && event.key !== " ") return;
                      event.preventDefault();
                      onPick("link", linkId(link));
                    }}
                  >
                    <title>{link.tip.join("\n")}</title>
                    <path className="fm-hit" d={path} />
                    <path className="fm-line" d={path} />
                    <text x={at[0]} y={at[1]} dy="0.35em">
                      {state ? `${word} ${state}` : word}
                    </text>
                  </g>
                );
              })}
          </svg>
        )}
        <div className={`fm-net ${layers.boundaries ? "is-on" : ""}`}>
          {layers.boundaries && (
            <span className="fm-net-label">Private network</span>
          )}
          <ul className="fm-row">{hub && card(hub)}</ul>
          {rest.length > 0 && <ul className="fm-row">{rest.map(card)}</ul>}
        </div>
        {solo && (
          <div className="fm-grow">
            <button type="button" className="fm-add" onClick={onAdd}>
              <Plus size={18} strokeWidth={1.6} aria-hidden="true" />
              Add a machine
            </button>
            <p className="hint">
              Connect another computer to see its health, workers and traces on
              this map.
            </p>
          </div>
        )}
        {layers.quota && providers.length > 0 && (
          <ul className="fm-row fm-providers" aria-label="AI provider limits">
            {providers.map((provider) => (
              <li key={provider.id}>
                <button
                  type="button"
                  onClick={() => onPick("provider", provider.id)}
                >
                  <StatusIcon tone={provider.tone} />
                  <BrandMark id={provider.id} size={14} />
                  {provider.label}
                  <span className="hint">{provider.reading}</span>
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
