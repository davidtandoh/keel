import {
  createContext,
  useContext,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  Check,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  CircleX,
} from "lucide-react";
import {
  ActivityTimeline,
  timelineStatus,
} from "../components/ActivityTimeline";
import { StagePipeline } from "../components/StagePipeline";
import { AddMachineModal } from "../components/AddMachineModal";
import { BrandMark } from "../components/BrandMark";
import { DomainIcon, type DomainIconName } from "../components/icons";
import { InfoTip, MarkRow, Pill } from "../components/kit";
import { HostMark, hostOs } from "../components/PeerHealth";
import { RunAction } from "../components/RunAction";
import { StartWorker } from "../components/StartWorker";
import {
  openDoctor,
  openGovernor,
  openHost,
  openHostRecovery,
  workerDecision,
} from "../console/inspectors";
import {
  HARNESS_TOOLS,
  escalates,
  pendingMcpProposals,
  spawnWords,
  type Api,
  type Gauge,
} from "../console/model";
import {
  bars,
  checksStep,
  fleetSnapshot,
  needsYouQueue,
  gaugeStates,
  NOT_REPORTED,
  QUOTA_BAD,
  QUOTA_WARN,
  type ChecksStep,
  type ReadyCheck,
} from "../console/headline";
import { useConsole, type Console } from "../console/store";
import { GIB, MIB, plural } from "../format";
import {
  isWorker,
  persist,
  stored,
  workerKey,
  workerLifecycle,
  workerState,
  type Worker,
} from "../model";
import { lvl } from "../stage/stageEngine";
import { harnessName, roleNames } from "../vocab";

// Only affirmative health is suppressed; observed warnings remain visible.
const QuietHealth = createContext(false);
function useHealthTone(tone: string) {
  const quiet = useContext(QuietHealth);
  return quiet && tone === "good" ? "" : tone;
}

/** One status icon per tone. The word beside it carries the meaning. */
function StatusIcon({ tone }: { tone: string }) {
  tone = useHealthTone(tone);
  const Icon =
    { good: CircleCheck, warn: CircleAlert, bad: CircleX }[tone] ??
    CircleDashed;
  return (
    <Icon
      size={15}
      aria-hidden="true"
      className={`ov-icon ${tone || "pending"}`}
    />
  );
}

interface NetworkReading {
  timestamp?: number;
  stale: boolean;
  direct: boolean;
  relay?: number;
  mtu?: boolean;
  ipv6?: boolean;
  failed?: string[];
}

// Match the Network view's receipt age and clock-skew tolerances.
const MAX_AGE_S = 180;
const MAX_CLOCK_SKEW_S = 60;
function networkReading(sample: Api, now: number): NetworkReading {
  const seconds = sample?.timestamp;
  const timestamp =
    typeof seconds === "number" &&
    Number.isFinite(new Date(seconds * 1000).getTime())
      ? seconds
      : undefined;
  if (
    timestamp == null ||
    now - timestamp > MAX_AGE_S ||
    timestamp - now > MAX_CLOCK_SKEW_S
  )
    return { timestamp, stale: Boolean(sample), direct: false };
  const failed = [
    "gateway",
    "gateway_mtu",
    "ipv4",
    "dns",
    "https4",
    "udp",
  ].filter((key) => sample[key] === false);
  return {
    timestamp,
    failed,
    stale: false,
    direct:
      !failed.length &&
      sample.tailnet_running !== false &&
      sample.direct > 0 &&
      sample.relay === 0 &&
      (sample.active_peers == null || sample.direct === sample.active_peers),
    relay: sample.relay,
    mtu: sample.gateway_mtu,
    ipv6: sample.ipv6,
  };
}

function meshSummary(hosts: NetworkReading[]) {
  if (!hosts.length)
    return { value: "Not reported", note: "No network checks yet", tone: "" };
  const failed = [...new Set(hosts.flatMap((h) => h.failed ?? []))];
  const missing = hosts.filter((h) => h.timestamp == null).length;
  const direct = hosts.filter((host) => host.direct).length;
  const relayed = hosts.filter((host) => (host.relay ?? 0) > 0).length;
  const stale = hosts.filter((host) => host.stale).length;
  const mtuMeasured = hosts.filter((host) => host.mtu != null);
  const mtuFailed = mtuMeasured.some((host) => host.mtu === false);
  const mtuOk =
    mtuMeasured.length > 0 && mtuMeasured.every((host) => host.mtu === true);
  const known = hosts.some((host) => host.relay != null);
  return {
    value: !known
      ? "Not reported"
      : direct === hosts.length
        ? `${plural(direct, "machine")} direct`
        : `${direct} of ${hosts.length} direct`,
    note:
      [
        mtuFailed ? "Packet size check failed" : mtuOk ? "Packet size OK" : "",
        failed
          .filter((key) => key !== "gateway_mtu")
          .map((key) => `${key} failed`)
          .join(", "),
        missing ? `${missing} not reported` : "",
        relayed ? `${relayed} relayed` : "",
        stale ? `${plural(stale, "old reading")}` : "",
      ]
        .filter(Boolean)
        .join(" · ") || "Open Network for details",
    tone:
      failed.length || mtuFailed
        ? "bad"
        : stale || relayed || missing
          ? "warn"
          : direct === hosts.length && mtuOk
            ? "good"
            : "",
  };
}

const units = (bytes: number, divisor: number) =>
  Number((bytes / divisor).toFixed(1));

function pressureGauge(gauges: Gauge[]) {
  return (
    gauges.find((g) => escalates(g) && g.tone === "bad") ??
    gauges.find(escalates)
  );
}

function recoveryLabel(gauge?: Gauge) {
  if (gauge?.key === "disk") return "Free up disk";
  if (gauge?.key === "ram" || gauge?.key === "swap") return "Free up memory";
  return "Review options";
}

function hostBadge(report: Api, pressure?: Gauge, network?: NetworkReading) {
  if (report?.error && !report.data) return ["Offline", "bad"];
  if (!report?.data) return ["Unknown", "pending"];
  if (report?.stale) return ["Old reading", "warn"];
  if (network?.failed?.length) return ["Network check failed", "bad"];
  if (pressure)
    return [
      pressure.key === "disk" ? "Disk low" : pressure.word,
      pressure.tone,
    ];
  if ((network?.relay ?? 0) > 0) return ["Relay", "warn"];
  // A direct path is the normal case: a quiet label, not a status colour.
  if (network?.direct) return ["Direct", ""];
  return report?.data ? ["Online", ""] : ["Unknown", "pending"];
}

function networkCheck(network?: NetworkReading) {
  if (network?.stale) return "Old network reading";
  if (network?.mtu != null)
    return network.mtu ? "Packet size OK" : "Packet size check failed";
  return network?.ipv6 ? "IPv6 OK" : "Network not reported";
}

function HostCard({
  id,
  meta,
  report,
  network,
  gauges,
  os,
  agents,
  count,
  onClick,
  onRecover,
  stopped = false,
  workersUnknown = false,
}: {
  id: string;
  stopped?: boolean;
  workersUnknown?: boolean;
  meta: Api;
  report: Api;
  network?: NetworkReading;
  gauges: Gauge[];
  os?: string;
  /** Agents installed on this machine. */
  agents: string[];
  count?: number;
  onClick: () => void;
  onRecover?: () => void;
}) {
  const metrics = report?.data?.metrics;
  const pressure = pressureGauge(gauges);
  const [badge, rawBadgeTone] = stopped
    ? ["Stopped", "bad"]
    : metrics?.active_memory_pressure === true && !pressure
      ? ["Memory pressure", "warn"]
      : hostBadge(report, pressure, network);
  const badgeTone = useHealthTone(rawBadgeTone);
  const pressured =
    Boolean(report?.data) &&
    !stopped &&
    (Boolean(pressure) || metrics?.active_memory_pressure === true);
  const reviewSwap = gauges.some((g) => g.key === "swap" && g.tone === "warn");
  const roles: string[] = (meta.roles ?? []).map(
    (role: string) => roleNames[role] ?? role,
  );
  const values = {
    ram:
      metrics?.ram_used_bytes == null || !metrics.ram_total_bytes
        ? NOT_REPORTED
        : `${units(metrics.ram_used_bytes, GIB)}/${units(metrics.ram_total_bytes, GIB)}G`,
    swap:
      metrics?.swap_used_bytes == null
        ? NOT_REPORTED
        : `${units(metrics.swap_used_bytes, MIB)}M`,
    disk:
      metrics?.free_disk_bytes == null
        ? NOT_REPORTED
        : `${units(metrics.free_disk_bytes, GIB)}G free`,
  };
  const workers = workersUnknown
    ? undefined
    : (count ?? metrics?.active_workers);
  return (
    <article
      className="ov-host"
      role="button"
      tabIndex={0}
      onClick={onClick}
      onKeyDown={(event) => {
        if (event.target !== event.currentTarget) return;
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onClick();
        }
      }}
    >
      <div className="ov-host-head">
        <div>
          <strong>
            <HostMark os={os} className="inline-icon" />
            {id}
          </strong>
          <div className="hint">
            {[meta.profile, ...roles].filter(Boolean).join(" · ") ||
              "No profile"}
          </div>
        </div>
        <Pill tone={badgeTone}>{badge}</Pill>
      </div>
      <div className="ov-bars">
        {bars.map(([key, label]) => {
          const gauge = gauges.find((g) => g.key === key);
          const tone =
            gauge?.tone === "warn" || gauge?.tone === "bad" ? gauge.tone : "";
          return (
            <div key={key} className="ov-gbar" title={gauge?.reference}>
              <span>
                <DomainIcon name={key} className="inline-icon" />
                {label}
              </span>
              <span className="ov-track" aria-hidden="true">
                <i className={`ov-fill ${lvl(gauge?.ratio ?? 0)} ${tone}`} />
              </span>
              <span>
                {gauge?.diagnostic && gauge.tone === "warn"
                  ? gauge.word
                  : (gaugeStates[gauge?.tone ?? ""] ??
                    (!meta.resources ? "Limits not configured" : undefined))}
              </span>
              <strong>{values[key]}</strong>
            </div>
          );
        })}
      </div>
      <div className="ov-foot">
        <MarkRow
          ids={agents}
          label={`Agents installed: ${agents.map(harnessName).join(", ")}`}
        />
        <span>
          {[
            metrics?.load_1m == null
              ? "Load not reported"
              : `Load ${metrics.load_1m}`,
            workers == null
              ? "Workers not reported"
              : plural(workers, "worker"),
          ].join(" · ")}
        </span>
        {(pressured || reviewSwap) && onRecover && (
          <button
            type="button"
            className="ov-recover-btn"
            onClick={(event) => {
              event.stopPropagation();
              onRecover();
            }}
          >
            {pressure && <DomainIcon name="cleanup" />}
            {metrics?.active_memory_pressure === true && !pressure
              ? "Free up memory"
              : pressured
                ? recoveryLabel(pressure)
                : "Review swap"}
          </button>
        )}
        {network && <span>{networkCheck(network)}</span>}
      </div>
    </article>
  );
}

interface SparkSegment {
  value: number;
  tone: "good" | "warn" | "bad" | "accent" | "muted";
}

function KpiSparkBar({
  segments,
  total,
}: {
  segments: SparkSegment[];
  total?: number;
}) {
  const quiet = useContext(QuietHealth);
  const active = segments.filter((seg) => seg.value > 0);
  const activeSum = active.reduce((acc, seg) => acc + seg.value, 0);
  const denom = Math.max(total ?? 0, activeSum);
  const w = 64;
  let remainingBudget =
    denom > 0 ? Math.min(w, Math.round((activeSum / denom) * w)) : 0;
  if (activeSum > 0 && remainingBudget === 0) {
    remainingBudget = 1;
  }
  const minSeg = remainingBudget >= active.length * 2 ? 2 : 0;
  let remainingVal = activeSum;
  let x = 0;
  const rects = active.map((seg, idx) => {
    const restCount = active.length - 1 - idx;
    const maxAllowed = Math.max(0, remainingBudget - restCount * minSeg);
    const raw =
      idx === active.length - 1
        ? remainingBudget
        : Math.round((seg.value / Math.max(remainingVal, 1)) * remainingBudget);
    const segW = Math.max(0, Math.min(Math.max(minSeg, raw), maxAllowed));
    const at = x;
    x += segW;
    remainingBudget -= segW;
    remainingVal -= seg.value;
    return { at, segW, tone: seg.tone, key: idx };
  });
  return (
    <svg
      className="ov-spark"
      viewBox={`0 0 ${w} 8`}
      preserveAspectRatio="none"
      aria-hidden="true"
    >
      <rect
        x="0"
        y="1"
        width={w}
        height="6"
        rx="3"
        className="ov-spark-track"
      />
      {rects.map(
        (rect) =>
          rect.segW > 0 && (
            <rect
              key={rect.key}
              x={rect.at}
              y="1"
              width={rect.segW}
              height="6"
              rx="3"
              className={`ov-spark-fill ${quiet && rect.tone === "good" ? "muted" : rect.tone}`}
            />
          ),
      )}
    </svg>
  );
}

// Remaining percent at which a provider reads as low, then nearly out.
function QuotaMiniBars({
  items,
}: {
  items: { percent: number; tone: string }[];
}) {
  const quiet = useContext(QuietHealth);
  const shown = items;
  const w = 64;
  const gap = 2;
  const slotW = shown.length
    ? Math.max(2, (w - gap * (shown.length - 1)) / shown.length)
    : w;
  return (
    <svg
      className="ov-spark"
      viewBox={`0 0 ${w} 8`}
      preserveAspectRatio="none"
      aria-hidden="true"
    >
      {shown.map((item, idx) => {
        const x = idx * (slotW + gap);
        const ratio = Math.max(0, Math.min(1, item.percent / 100));
        const fillW =
          item.percent <= 0 ? 0 : Math.max(2, Math.round(ratio * slotW));
        const tone =
          quiet || item.tone === "muted"
            ? "muted"
            : item.percent <= QUOTA_BAD
              ? "bad"
              : item.percent <= QUOTA_WARN || item.tone === "warn"
                ? "warn"
                : "good";
        return (
          <g key={idx}>
            <rect
              x={x}
              y="1"
              width={slotW}
              height="6"
              rx="2"
              className="ov-spark-track"
            />
            {fillW > 0 && (
              <rect
                x={x}
                y="1"
                width={fillW}
                height="6"
                rx="2"
                className={`ov-spark-fill ${tone}`}
              />
            )}
          </g>
        );
      })}
    </svg>
  );
}

function SummaryCell({
  label,
  icon,
  value,
  note,
  tone = "",
  visual,
  onClick,
}: {
  label: string;
  icon: DomainIconName;
  value: string;
  note: ReactNode;
  tone?: string;
  visual?: ReactNode;
  onClick: () => void;
}) {
  tone = useHealthTone(tone);
  return (
    <button type="button" className="ov-cell" onClick={onClick}>
      <span className="ov-label">
        <DomainIcon name={icon} className="inline-icon" />
        {label}
      </span>
      <span className="ov-value">
        <StatusIcon tone={tone} />
        <strong className={tone}>{value}</strong>
      </span>
      {visual}
      <span className="hint">{note}</span>
    </button>
  );
}

function pendingProposals(e: Console["e"]) {
  const evidence = e.methodEvidence?.proposals;
  const mcp = pendingMcpProposals(e.methodEvidence);
  const inbox = e.method?.proposals?.snapshot?.items;
  const count =
    (Array.isArray(evidence)
      ? evidence.filter((p: Api) => p.status === "pending").length
      : 0) + mcp.length;
  return (
    count ||
    (Array.isArray(inbox)
      ? inbox.filter((p: Api) => p.decision === "pending").length
      : 0)
  );
}

const steps: {
  title: string;
  icon: DomainIconName;
  note: string;
  done: string;
}[] = [
  {
    title: "Set up this machine",
    icon: "host",
    note: "Keel saves one small config file. You see it before it is written.",
    done: "Your fleet config is saved.",
  },
  {
    title: "Check it's ready",
    icon: "check",
    note: "Looks at memory, disk and the agents you have installed.",
    done: "",
  },
  {
    title: "See your first agent",
    icon: "worker",
    note: "Give an agent a task and watch it work from here.",
    done: "Your agents show up in Workers.",
  },
];

/** One small drawing per step: a config sheet, a checklist, an agent card. */
function StepArt({ step }: { step: number }) {
  const quiet = useContext(QuietHealth);
  return (
    <svg
      className={quiet ? "ov-art quiet-health" : "ov-art"}
      viewBox="0 0 132 60"
      aria-hidden="true"
    >
      <rect className="art-sheet" x="1" y="1" width="130" height="58" rx="8" />
      {step === 0 && (
        <>
          <rect
            className="art-key"
            x="14"
            y="15"
            width="30"
            height="5"
            rx="2.5"
          />
          <rect
            className="art-line"
            x="50"
            y="15"
            width="44"
            height="5"
            rx="2.5"
          />
          <rect
            className="art-key"
            x="24"
            y="28"
            width="24"
            height="5"
            rx="2.5"
          />
          <rect
            className="art-line"
            x="54"
            y="28"
            width="58"
            height="5"
            rx="2.5"
          />
          <rect
            className="art-key"
            x="24"
            y="41"
            width="34"
            height="5"
            rx="2.5"
          />
          <rect
            className="art-line"
            x="64"
            y="41"
            width="30"
            height="5"
            rx="2.5"
          />
        </>
      )}
      {step === 1 &&
        [17.5, 30.5, 43.5].map((y, row) => (
          <g key={y}>
            <path className="art-tick" d={`M14 ${y}l3 3l6-6`} />
            <rect
              className="art-line"
              x="32"
              y={y - 2.5}
              width={[62, 46, 74][row]}
              height="5"
              rx="2.5"
            />
          </g>
        ))}
      {step === 2 && (
        <>
          <circle className="art-dot" cx="18" cy="18" r="4" />
          <rect
            className="art-key"
            x="29"
            y="15.5"
            width="42"
            height="5"
            rx="2.5"
          />
          <rect
            className="art-line"
            x="14"
            y="31"
            width="88"
            height="5"
            rx="2.5"
          />
          <rect
            className="art-line"
            x="14"
            y="42"
            width="60"
            height="5"
            rx="2.5"
          />
        </>
      )}
    </svg>
  );
}

function Setup({
  stepDone,
  current,
  checks,
  checksStatus,
  blockerSummary,
  onCreateConfig,
  onDetails,
  recoverLabel,
  onRecover,
  hide,
  stopped = false,
}: {
  stopped?: boolean;
  stepDone: [boolean, boolean, boolean];
  current: number;
  checks: ReadyCheck[];
  /** Step 2's note and status once the checks have run, from the headline. */
  checksStatus?: ChecksStep;
  blockerSummary?: string;
  onCreateConfig: () => void;
  onDetails: () => void;
  recoverLabel: string;
  onRecover?: () => void;
  hide: () => void;
}) {
  const quiet = useContext(QuietHealth);
  const completedCount = stepDone.filter(Boolean).length;
  const actions = [
    <RunAction
      key="config"
      label="Create fleet config"
      icon="create"
      onOpen={onCreateConfig}
      command="keel init --write"
    />,
    <div key="doctor" className="ov-step-actions">
      <RunAction
        label="Run doctor"
        icon="check"
        source="doctor"
        command="keel doctor"
      />
      <button type="button" onClick={onDetails}>
        Details
      </button>
      {onRecover && (
        <button type="button" onClick={onRecover}>
          <DomainIcon name="cpu" />
          {recoverLabel}
        </button>
      )}
    </div>,
    stopped ? (
      <p key="worker" className="warn">
        New work held by emergency stop.
      </p>
    ) : (
      <StartWorker key="worker" />
    ),
  ];
  return (
    <section className="ov-onboard" aria-label="First-run onboarding">
      <header className="ov-sec-head">
        <h2 className="ov-label">Setup · {completedCount}/3 complete</h2>
        <button type="button" onClick={hide}>
          Hide setup
        </button>
      </header>
      <ol>
        {steps.map(({ title, icon, note, done: doneNote }, index) => {
          const done = stepDone[index];
          const ran = index === 1 ? checksStatus : undefined;
          const status = done ? "Complete" : ran?.status;
          return (
            <li
              key={title}
              className={done && !quiet ? "is-done" : undefined}
              aria-current={index === current ? "step" : undefined}
            >
              <StepArt step={index} />
              <span className="ov-step-number" aria-hidden="true">
                {done ? <Check size={14} /> : index + 1}
              </span>
              <strong>
                {status && <span className="sr-only">{status} · </span>}
                <DomainIcon name={icon} className="inline-icon" />
                {title}
              </strong>
              <p className="hint">{ran ? ran.note : done ? doneNote : note}</p>
              {index === 1 && stepDone[0] && checks.length > 0 && (
                <dl className="ov-checks" aria-label="Doctor results">
                  {checks.map(({ label, tone, word }) => (
                    <div key={label}>
                      <StatusIcon tone={tone} />
                      <dt>{label}</dt>
                      <dd
                        className={
                          quiet && tone === "good"
                            ? "pending"
                            : tone || "pending"
                        }
                      >
                        {word}
                      </dd>
                    </div>
                  ))}
                </dl>
              )}
              {index === current && (
                <div className="ov-step-body">
                  {index === 1 && blockerSummary && (
                    <p className="bad">{blockerSummary}</p>
                  )}
                  {actions[index]}
                </div>
              )}
            </li>
          );
        })}
      </ol>
    </section>
  );
}

function OverviewContent({ c }: { c: Console }) {
  const { e } = c;
  const snapshot = fleetSnapshot(c);
  const {
    ids,
    machines,
    online,
    offline,
    red,
    yellow,
    pressure,
    knownMachines,
    knownCapacity,
    machinesChecking,
    checking,
    config,
    roster,
    rosterKnown,
    queueKnown,
    waiting,
    urgent,
    notices,
    gaps,
    quota,
    quotaLow,
    quotaOut,
    checks,
    headline: result,
  } = snapshot;
  const queue = needsYouQueue(c);
  const stopped = result.state === "stopped";
  const quiet =
    stopped ||
    snapshot.dispatch.status !== "open" ||
    c.connected === false ||
    queue.stale ||
    e.workers?.stale ||
    e.status?.stale ||
    e.governor?.stale ||
    machines.some((m) => m.report?.stale);
  const workersStale = Boolean(e.workers?.stale);
  const reviewQueue = () =>
    c.show(
      queue.decisionCount > 0
        ? "decisions"
        : queue.workerOnly.length
          ? "workers"
          : "decisions",
    );
  const redOnline = machines.filter((m) => m.online && m.state === "RED");
  const affected =
    red[0] ??
    yellow[0] ??
    pressure[0] ??
    machines.find((m) => snapshot.flaggedHosts.has(m.id));
  const unavailable = new Set<string>(e.workers?.hosts_unavailable ?? []);
  const workerCoverage = e.workers?.stale
    ? "Stale roster"
    : e.workers?.partial || unavailable.size
      ? "Partial scan"
      : "";
  const counts = new Map<string, number>();
  const validWorkers: Worker[] = [];
  let active = 0;
  let waitingWorkers = 0;
  let idleWorkers = 0;
  let needsCaptain = 0;
  let unknownWorkers = 0;
  let hasLifecycle = false;
  const queueItems = needsYouQueue(c).items;
  for (const worker of roster ?? []) {
    if (!isWorker(worker)) continue;
    validWorkers.push(worker);
    counts.set(worker.host, (counts.get(worker.host) ?? 0) + 1);
    const tl = timelineStatus(worker);
    if (tl === "working") active++;
    else if (tl === "waiting") waitingWorkers++;
    else idleWorkers++;
    const matched = workerDecision(
      queueItems,
      worker,
      c.leases?.[workerKey(worker)]?.milestone,
      e.loops,
    );
    if (typeof worker.lifecycle === "string") {
      hasLifecycle = true;
      const lc = workerLifecycle(worker);
      if (lc === "needs_captain" || matched) needsCaptain++;
      else if (lc === "unknown") unknownWorkers++;
    } else if (matched || workerState(worker) === "Needs you") {
      needsCaptain++;
    } else if (workerState(worker) === "Unknown") {
      unknownWorkers++;
    }
  }
  const lifecycleCounts =
    e.workers?.lifecycle_counts &&
    typeof e.workers.lifecycle_counts === "object"
      ? (e.workers.lifecycle_counts as Record<string, unknown>)
      : null;
  if (lifecycleCounts && !hasLifecycle) {
    if (typeof lifecycleCounts.needs_captain === "number")
      needsCaptain = lifecycleCounts.needs_captain;
    if (typeof lifecycleCounts.unknown === "number")
      unknownWorkers = lifecycleCounts.unknown;
  }

  const proposals = pendingProposals(e);
  const unavailableCount = c.unavailable ?? 0;
  const queueUnavailable =
    !c.decisionsChecking &&
    ((!queueKnown && unavailableCount > 0) || queue.stale) &&
    !waiting;
  const queueChecking =
    c.decisionsChecking || (!queueKnown && unavailableCount === 0);
  // The verdict that asks for action leads the page as an alert card.
  const attention = [
    "stopped",
    "restricted",
    "needs-you",
    "attention",
    "quota",
    "setup-incomplete",
  ].includes(result.state)
    ? result.tone
    : "";

  const now = Date.now() / 1000;
  const network = new Map<string, NetworkReading>(
    (e.network?.hosts ?? []).map((h: Api) => [
      h.id,
      networkReading(h.data?.latest, now),
    ]),
  );
  const readings = ids.map(
    (id) => network.get(id) ?? networkReading(null, now),
  );
  const decisionTime = Date.parse(e.decisions?.generated_utc);
  const subline = [
    !machinesChecking && knownMachines && `${plural(online, "machine")} online`,
    !e.workersChecking &&
      roster &&
      validWorkers.length === roster.length &&
      `${plural(active, "agent")} working`,
    Number.isFinite(decisionTime) &&
      `decisions ${new Date(decisionTime).toISOString().slice(11, 16)} UTC`,
    (queue.stale || workersStale || e.status?.stale) && "stale readings",
    c.connected === false && "snapshot (disconnected)",
  ]
    .filter(Boolean)
    .join(" · ");
  const mesh = e.network
    ? meshSummary(readings)
    : {
        value: e.overviewChecking ? "Checking…" : NOT_REPORTED,
        note: "Open Network for details",
        tone: "",
      };

  const [setupOverride, setSetupOverride] = useState<boolean | null>(() => {
    const saved = stored("keel.overview.setup", "");
    return saved === "show" ? true : saved === "hide" ? false : null;
  });
  const autoSetup = Boolean(
    typeof config === "boolean" &&
    rosterKnown &&
    (config === false || (ids.length === 1 && !roster?.length)),
  );
  const showSetup = setupOverride ?? autoSetup;
  const setSetup = (show: boolean) => {
    setSetupOverride(show);
    persist("keel.overview.setup", show ? "show" : "hide");
  };
  const [addMachineOpen, setAddMachineOpen] = useState(false);
  const setupRef = useRef<HTMLDivElement>(null);
  const checksRan = Boolean(config === true && online > 0 && knownCapacity);
  const checksStatus = checksRan ? checksStep(checks, result) : undefined;
  const stepDone: [boolean, boolean, boolean] = [
    config === true,
    Boolean(checksStatus?.complete),
    Boolean(roster && roster.length > 0),
  ];
  // Open decisions do not hold the walkthrough on step 2; the step still
  // reports them instead of claiming completion.
  const rawCurrent = [
    stepDone[0],
    checksRan && red.length === 0 && !stopped,
    stepDone[2],
  ].findIndex((done) => !done);
  const current = rawCurrent === -1 ? 3 : rawCurrent;
  const recoveryTarget = stopped
    ? undefined
    : (redOnline[0] ?? yellow[0] ?? pressure[0]);
  const targetGauge = pressureGauge(recoveryTarget?.gauges ?? []);
  const recoverLabel = recoveryLabel(targetGauge);
  const blockerParts: string[] = [];
  if (!stopped && redOnline.length > 0) {
    const primaryRed = redOnline[0];
    const redGauge = targetGauge?.tone === "bad" ? targetGauge : undefined;
    blockerParts.push(
      `${bars.find(([key]) => key === redGauge?.key)?.[1] ?? "Capacity"} is critical on ${primaryRed.id}. Select ${recoverLabel}.`,
    );
  }
  if (offline > 0) {
    blockerParts.push(`${plural(offline, "remote host")} offline`);
  }
  const blockerSummary = blockerParts.join(" · ");
  const details = () => {
    if (!queueKnown || gaps) c.show("decisions");
    else if (!rosterKnown) c.show("workers");
    else if (!knownCapacity && ids.length)
      openHost(c, machines.find((m) => !m.measured)?.id ?? ids[0]);
    else if (c.unavailable > 0)
      c.open("Checks", "Unavailable sources", (current) => (
        <>
          <p>
            {current.unavailable
              ? `${plural(current.unavailable, "data source")} unavailable. Refresh to try again.`
              : "No requests failed."}
          </p>
          <button type="button" onClick={() => current.refresh(true)}>
            Refresh checks
          </button>
        </>
      ));
    else c.show("machines");
  };
  const primary = () => {
    if (stopped || result.state === "restricted") openGovernor(c);
    else if (config === false) {
      setSetup(true);
      setupRef.current?.focus();
    } else if (waiting) reviewQueue();
    else if (affected) openHost(c, affected.id);
    else if (quotaLow.length) c.show("machines");
    else details();
  };
  const capacityPending =
    (machinesChecking || unavailableCount === 0) &&
    !knownCapacity &&
    !red.length &&
    !yellow.length;
  const capacityUnavailable =
    !machinesChecking &&
    unavailableCount > 0 &&
    !knownCapacity &&
    !red.length &&
    !yellow.length;
  const connectivityPending =
    machinesChecking || (!knownMachines && unavailableCount === 0);
  const connectivityUnavailable =
    !machinesChecking && !knownMachines && unavailableCount > 0;
  // One card, placed first when elevated so visual and keyboard order agree.
  const needsCard = (
    <div className={waiting ? "ov-needs lead" : "ov-needs"}>
      <SummaryCell
        label="Needs you"
        icon="takeover"
        value={
          queueChecking
            ? "Checking…"
            : queueUnavailable
              ? "Unavailable"
              : waiting
                ? `${waiting} waiting`
                : notices
                  ? plural(notices, "notice")
                  : "Nothing waiting"
        }
        tone={
          queueChecking || queueUnavailable || queue.stale
            ? ""
            : urgent
              ? "bad"
              : waiting
                ? "warn"
                : notices
                  ? ""
                  : "good"
        }
        visual={
          <KpiSparkBar
            total={Math.max(1, waiting + notices)}
            segments={
              queueChecking || queueUnavailable || queue.stale
                ? [{ value: 1, tone: "muted" }]
                : waiting + notices > 0
                  ? [
                      { value: urgent, tone: "bad" },
                      {
                        value: Math.max(0, waiting - urgent),
                        tone: "warn",
                      },
                      { value: notices, tone: "muted" },
                    ]
                  : [{ value: 1, tone: "good" }]
            }
          />
        }
        note={
          queue.stale
            ? "Stale decisions · refresh to verify"
            : notices
              ? plural(notices, "coverage notice")
              : urgent
                ? plural(urgent, "urgent item")
                : "Approvals, sign-ins and held jobs"
        }
        onClick={reviewQueue}
      />
      {queue.workerOnly.length > 0 && queue.decisionCount > 0 && (
        <button
          type="button"
          className="ov-proposals-link"
          onClick={() => c.show("workers")}
        >
          {plural(queue.workerOnly.length, "worker")} needs input → Workers
        </button>
      )}
      {proposals > 0 && (
        <button
          type="button"
          className="ov-proposals-link"
          onClick={() => c.show("method")}
        >
          {plural(proposals, "proposal")} in Method →
        </button>
      )}
    </div>
  );
  return (
    <QuietHealth.Provider value={quiet}>
      <header
        className={attention ? `ov-head ov-attention ${attention}` : "ov-head"}
      >
        <div>
          <h1>{result.title}</h1>
          {subline && <span className="ov-subline">{subline}</span>}
        </div>
        {/* With the steps open, the current step owns the primary action. */}
        {result.action && !(showSetup && config === false) && (
          <button type="button" className="primary" onClick={primary}>
            {result.action}
          </button>
        )}
      </header>
      {(stopped || result.state === "restricted") && (
        <p className={stopped ? "bad" : "warn"} role="status">
          {e.control?.reason ||
            e.governor?.reasons?.[0] ||
            "Dispatch restricted"}{" "}
          · From this console · <code>keel stop --clear</code>
        </p>
      )}
      <div ref={setupRef} tabIndex={-1}>
        {showSetup ? (
          <Setup
            stopped={stopped}
            stepDone={stepDone}
            current={current}
            blockerSummary={blockerSummary}
            checks={checks}
            checksStatus={checksStatus}
            onCreateConfig={() =>
              c.e.session?.interactive === true
                ? c.plan("fleet.init", { profile: "laptop" })
                : c.openSetupHub?.()
            }
            onDetails={() => openDoctor(c)}
            recoverLabel={recoverLabel}
            onRecover={
              recoveryTarget
                ? () => openHostRecovery(c, recoveryTarget.id)
                : undefined
            }
            hide={() => setSetup(false)}
          />
        ) : (
          <section className="ov-control" aria-label="Control summary">
            {/* When work waits, the priority card leads in DOM and tab order. */}
            {waiting ? needsCard : null}
            <SummaryCell
              label="Machines"
              icon="host"
              value={
                connectivityPending
                  ? machinesChecking
                    ? "Checking…"
                    : NOT_REPORTED
                  : connectivityUnavailable
                    ? "Unavailable"
                    : `${online}/${ids.length} online`
              }
              tone={
                connectivityPending || connectivityUnavailable
                  ? ""
                  : offline
                    ? "bad"
                    : "good"
              }
              visual={
                <KpiSparkBar
                  total={Math.max(1, ids.length)}
                  segments={[
                    { value: online, tone: "good" },
                    { value: offline, tone: "bad" },
                    {
                      value: Math.max(0, ids.length - online - offline),
                      tone: "muted",
                    },
                  ]}
                />
              }
              note={
                offline
                  ? `${offline} offline`
                  : plural(ids.length, "configured machine")
              }
              onClick={() => c.show("machines")}
            />
            <SummaryCell
              label="Capacity"
              icon="cpu"
              value={
                stopped
                  ? "Stopped"
                  : capacityPending
                    ? machinesChecking
                      ? "Checking…"
                      : NOT_REPORTED
                    : capacityUnavailable
                      ? "Unavailable"
                      : redOnline.length && offline
                        ? `${redOnline.length} can't take work · ${offline} offline`
                        : redOnline.length
                          ? `${redOnline.length} can't take work`
                          : offline && yellow.length
                            ? `${yellow.length} under pressure · ${offline} offline`
                            : offline
                              ? `${offline} offline`
                              : yellow.length || pressure.length
                                ? `${yellow.length + pressure.length} under pressure`
                                : "Ready"
              }
              tone={
                stopped
                  ? "bad"
                  : capacityPending || capacityUnavailable
                    ? ""
                    : red.length
                      ? "bad"
                      : yellow.length || pressure.length
                        ? "warn"
                        : "good"
              }
              visual={
                <KpiSparkBar
                  total={Math.max(1, machines.length)}
                  segments={
                    capacityPending || !e.governor
                      ? [{ value: Math.max(1, machines.length), tone: "muted" }]
                      : [
                          {
                            value: Math.max(
                              0,
                              machines.length -
                                red.length -
                                yellow.length -
                                pressure.length,
                            ),
                            tone: "good",
                          },
                          {
                            value: yellow.length + pressure.length,
                            tone: "warn",
                          },
                          { value: red.length, tone: "bad" },
                        ]
                  }
                />
              }
              note={
                stopped
                  ? `New dispatch blocked · ${e.control?.reason || "Review stop details"}`
                  : ids.length > 1 &&
                      (offline ||
                        redOnline.length ||
                        yellow.length ||
                        pressure.length)
                    ? "Review affected machines for capacity details"
                    : e.governor?.reasons?.[0] ||
                      spawnWords(e.governor) ||
                      "Checking local resources…"
              }
              onClick={() =>
                e.governor ? openGovernor(c) : c.show("machines")
              }
            />
            <SummaryCell
              label="Workers"
              icon="worker"
              value={
                e.workersChecking
                  ? "Checking…"
                  : !roster
                    ? "Unavailable"
                    : validWorkers.length
                      ? needsCaptain > 0
                        ? `${needsCaptain} needs you`
                        : active > 0
                          ? `${active} working`
                          : unknownWorkers === validWorkers.length
                            ? "Unknown"
                            : needsCaptain > 0
                              ? `${needsCaptain} needs you`
                              : "0 active"
                      : "0 active"
              }
              tone={
                e.workersChecking || !roster
                  ? ""
                  : needsCaptain > 0
                    ? "warn"
                    : unknownWorkers > 0
                      ? "bad"
                      : "" // Working and waiting (tool/model I/O) are neutral (OQ-1).
              }
              visual={
                <KpiSparkBar
                  total={Math.max(1, validWorkers.length)}
                  segments={
                    validWorkers.length
                      ? [
                          { value: active, tone: "accent" },
                          { value: needsCaptain, tone: "warn" },
                          {
                            value: Math.max(0, waitingWorkers - needsCaptain),
                            tone: "muted",
                          },
                          {
                            value: Math.max(0, idleWorkers - unknownWorkers),
                            tone: "muted",
                          },
                          ...(unknownWorkers > 0
                            ? [{ value: unknownWorkers, tone: "bad" as const }]
                            : []),
                        ]
                      : [{ value: 1, tone: "muted" }]
                  }
                />
              }
              note={
                <>
                  {workerCoverage && (
                    <>
                      <span>{workerCoverage}</span> ·{" "}
                    </>
                  )}
                  {roster
                    ? [
                        plural(validWorkers.length, "worker"),
                        active ? `${active} working` : "",
                        needsCaptain ? `${needsCaptain} needs you` : "",
                        waitingWorkers > needsCaptain
                          ? `${waitingWorkers - needsCaptain} waiting`
                          : "",
                        unknownWorkers
                          ? `${unknownWorkers} unknown`
                          : `${idleWorkers} idle`,
                        workersStale ? "stale roster" : "",
                        unavailable.size
                          ? `${[...unavailable].join(", ")} unavailable`
                          : "",
                        stopped ? "New work held" : "",
                      ]
                        .filter(Boolean)
                        .join(" · ")
                    : "Worker scan pending"}
                </>
              }
              onClick={() => c.show("workers")}
            />
            {!waiting && needsCard}
            {ids.length >= 2 && (
              <SummaryCell
                label="Network"
                icon="network"
                {...mesh}
                visual={
                  <KpiSparkBar
                    total={Math.max(1, readings.length)}
                    segments={[
                      {
                        value: readings.filter((r) => r.direct).length,
                        tone: mesh.tone === "good" ? "good" : "muted",
                      },
                      {
                        value: readings.filter((r) => (r.relay ?? 0) > 0)
                          .length,
                        tone: "warn",
                      },
                      {
                        value: readings.filter((r) => r.stale).length,
                        tone: "muted",
                      },
                    ]}
                  />
                }
                onClick={() => c.show("network")}
              />
            )}
            {(quota.length > 0 || (ids.length >= 2 && e.quota)) && (
              <SummaryCell
                label="Quota"
                icon="cpu"
                value={
                  !quota.length
                    ? NOT_REPORTED
                    : quotaLow.length === 1
                      ? `${quotaLow[0].label} quota low`
                      : quotaLow.length > 1
                        ? `${quotaLow.length} providers low`
                        : quota.every(
                              (p) => p.row.stale || p.status === "stale",
                            )
                          ? "Old readings"
                          : "Available"
                }
                tone={
                  !quota.length
                    ? ""
                    : quotaOut
                      ? "bad"
                      : quotaLow.length ||
                          quota.every(
                            (p) => p.row.stale || p.status === "stale",
                          )
                        ? "warn"
                        : "good"
                }
                visual={
                  quota.length > 0 && (
                    <QuotaMiniBars
                      items={quota.map((p) => ({
                        percent: p.percent ?? 0,
                        tone:
                          p.row.stale || p.status === "stale"
                            ? "muted"
                            : p.tone,
                      }))}
                    />
                  )
                }
                note={
                  quota.length
                    ? quota.map((p, index) => (
                        <span key={p.id}>
                          {index > 0 && " · "}
                          <span className="ov-quota">
                            <BrandMark
                              id={p.id}
                              size={14}
                              className="inline-icon"
                            />
                            {`${p.label} ${p.percent}%${
                              p.row.stale || p.status === "stale"
                                ? " (old)"
                                : ""
                            }`}
                          </span>
                        </span>
                      ))
                    : "No provider shared its usage"
                }
                onClick={() => c.show("machines")}
              />
            )}
          </section>
        )}
      </div>
      <section aria-labelledby="ov-hosts-title">
        <header className="ov-sec-head">
          <div className="title-with-tip">
            <h2 id="ov-hosts-title" className="ov-label">
              Machines
            </h2>
            <InfoTip
              label="Machine health gauges"
              text="Bars fill toward local RED limits. Click any card for swap attribution and recovery."
            />
          </div>
          <button type="button" onClick={() => setAddMachineOpen(true)}>
            <DomainIcon name="create" />
            Add machine
          </button>
          {!showSetup && config !== false && (
            <button type="button" onClick={() => setSetup(true)}>
              Setup guide
            </button>
          )}
          {ids.length >= 2 && (
            <button type="button" onClick={() => c.plan("fleet.sync")}>
              Sync fleet
            </button>
          )}
          {ids.length >= 2 && (
            <button type="button" onClick={() => c.show("floor")}>
              Open Floor
            </button>
          )}
        </header>
        <div className="ov-hosts">
          {machines.map((machine) => (
            <HostCard
              key={machine.id}
              {...machine}
              stopped={
                stopped &&
                (machine.meta.connection_kind === "local" || ids.length === 1)
              }
              workersUnknown={workersStale || unavailable.has(machine.id)}
              network={network.get(machine.id)}
              os={hostOs(e, machine.id)}
              agents={HARNESS_TOOLS.filter(
                (tool) => e.toolMatrix?.[tool]?.hosts?.[machine.id]?.present,
              )}
              count={
                roster && !e.workers?.stale && !unavailable.has(machine.id)
                  ? (counts.get(machine.id) ?? 0)
                  : undefined
              }
              onClick={() => openHost(c, machine.id)}
              onRecover={() => openHostRecovery(c, machine.id)}
            />
          ))}
          {!ids.length && (
            <p className="hint">
              {machinesChecking ? "Loading machines…" : "No machines reported."}
            </p>
          )}
        </div>
      </section>
      <StagePipeline c={c} quietHealth={quiet} />
      {(workersStale || unavailable.size > 0) && (
        <p className="warn">
          {workersStale ? "Stale worker activity. " : ""}
          {unavailable.size > 0
            ? `Workers unavailable on: ${[...unavailable].join(", ")}`
            : ""}
        </p>
      )}
      {!showSetup && (roster || e.workersChecking) && (
        <ActivityTimeline
          workers={validWorkers}
          onSelectWorker={(worker) =>
            c.pin ? c.pin(worker) : c.show("workers")
          }
        />
      )}
      <AddMachineModal
        open={addMachineOpen}
        onOpenChange={setAddMachineOpen}
        interactive={e.session?.interactive === true}
        onAdded={() => c.refresh(true)}
      />
    </QuietHealth.Provider>
  );
}

export function OverviewView() {
  const c = useConsole();
  return (
    <section
      id="overview"
      className="view view-overview"
      aria-label="Overview"
      hidden={c.view !== "overview"}
    >
      {c.view === "overview" && <OverviewContent c={c} />}
    </section>
  );
}
