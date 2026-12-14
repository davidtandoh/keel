import { useState } from "react";
import { copyText, Pill } from "../components/kit";
import { persist, stored } from "../model";
import {
  decisionGroups,
  governorTones,
  openGovernor,
  openHost,
  openWaiting,
} from "../console/inspectors";
import {
  declaredHosts,
  hardware,
  providers,
  type Api,
  type Gauge,
} from "../console/model";
import { useConsole, type Console, type ViewId } from "../console/store";
import { GIB, MIB, plural } from "../format";
import { isWorker, workerState } from "../model";
import { lvl } from "../stage/stageEngine";
import { harnessName, roleNames } from "../vocab";

const quotaProviders = ["codex", "claude", "agy"];
const quotaLabel = quotaProviders.map(harnessName).join(" · ");

const governorLabels: Record<string, string> = {
  GREEN: "Admitting",
  YELLOW: "Caution",
  RED: "Hold",
};

// The shell API keys metadata by ID. A declared host list can also supply IDs
// with their metadata while status and network probes are still loading.
function hostMetadata(shell: Api): Record<string, Api> {
  const hosts = shell?.hosts;
  if (!Array.isArray(hosts)) return hosts ?? shell?.hosts_meta ?? {};
  return Object.fromEntries(
    hosts.map((host: Api) => {
      const id = typeof host === "string" ? host : host.id;
      return [
        id,
        {
          ...shell.hosts_meta?.[id],
          ...(typeof host === "string" ? {} : host),
        },
      ];
    }),
  );
}

interface NetworkReading {
  timestamp?: number;
  stale: boolean;
  direct: boolean;
  relay?: number;
  mtu?: boolean;
  ipv6?: boolean;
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
  return {
    timestamp,
    stale: false,
    direct:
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
    return { value: "—", note: "No network receipts", tone: "" };
  const direct = hosts.filter((host) => host.direct).length;
  const relayed = hosts.filter((host) => (host.relay ?? 0) > 0).length;
  const stale = hosts.filter((host) => host.stale).length;
  const mtuFailed = hosts.some((host) => host.mtu === false);
  const mtuOk = hosts.every((host) => host.mtu === true);
  const known = hosts.some((host) => host.relay != null);
  return {
    value: `${known ? direct : "—"}/${hosts.length} Direct`,
    note: [
      mtuFailed ? "MTU failed" : mtuOk ? "MTU OK" : "MTU —",
      known ? plural(relayed, "relay host") : "Relay —",
      stale ? `${stale} stale` : "",
    ]
      .filter(Boolean)
      .join(" · "),
    tone: mtuFailed
      ? "bad"
      : stale || relayed
        ? "warn"
        : direct === hosts.length && mtuOk
          ? "good"
          : "",
  };
}

function Stat({
  label,
  value,
  note,
  tone = "",
  onClick,
  disabled,
}: {
  label: string;
  value: string;
  note: string;
  tone?: string;
  onClick: () => void;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      className="ov-stat"
      onClick={onClick}
      disabled={disabled}
    >
      <span>{label}</span>
      <strong className={`mono tabular-nums ${tone}`}>{value}</strong>
      <span>{note}</span>
    </button>
  );
}

const bars = [
  ["ram", "RAM"],
  ["swap", "Swap"],
  ["disk", "Disk"],
] as const;
const gaugeStates: Record<string, string> = {
  good: "OK",
  warn: "Caution",
  bad: "Critical",
};
const units = (bytes: number, divisor: number) =>
  Number((bytes / divisor).toFixed(1));

function hostBadge(report: Api, gauges: Gauge[], network?: NetworkReading) {
  if (report?.error && !report.data) return ["Offline", "bad"];
  const pressure =
    gauges.find((g) => g.tone === "bad") ??
    gauges.find((g) => g.tone === "warn");
  if (pressure)
    return [
      pressure.key === "disk" ? "Disk low" : pressure.word,
      pressure.tone,
    ];
  if ((network?.relay ?? 0) > 0) return ["Relay", "warn"];
  if (network?.direct) return ["Direct", "good"];
  return report?.data ? ["Online", ""] : ["Unknown", "pending"];
}

function networkCheck(network?: NetworkReading) {
  if (network?.stale) return "Stale";
  if (network?.mtu != null) return network.mtu ? "MTU OK" : "MTU failed";
  return network?.ipv6 ? "IPv6 OK" : "—";
}

function HostCard({
  id,
  meta,
  report,
  network,
  count,
  onClick,
}: {
  id: string;
  meta: Api;
  report: Api;
  network?: NetworkReading;
  count?: number;
  onClick: () => void;
}) {
  const metrics = report?.data?.metrics;
  const gauges = metrics && meta.resources ? hardware(report, meta) : [];
  const [badge, badgeTone] = hostBadge(report, gauges, network);
  const roles: string[] = (meta.roles ?? []).map(
    (role: string) => roleNames[role] ?? role,
  );
  const values = {
    ram:
      metrics?.ram_used_bytes == null || !metrics.ram_total_bytes
        ? "—"
        : `${units(metrics.ram_used_bytes, GIB)}/${units(metrics.ram_total_bytes, GIB)}G`,
    swap:
      metrics?.swap_used_bytes == null
        ? "—"
        : `${units(metrics.swap_used_bytes, MIB)}M`,
    disk:
      metrics?.free_disk_bytes == null
        ? "—"
        : `${units(metrics.free_disk_bytes, GIB)}G free`,
  };
  const workers = count ?? metrics?.active_workers;
  return (
    <article
      className="ov-host"
      role="button"
      tabIndex={0}
      onClick={onClick}
      onKeyDown={(event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onClick();
        }
      }}
    >
      <div className="ov-host-head">
        <div>
          <strong>{id}</strong>
          <div className="hint mono">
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
              <span>{label}</span>
              <span className="ov-track" aria-hidden="true">
                <i className={`ov-fill ${lvl(gauge?.ratio ?? 0)} ${tone}`} />
              </span>
              <span>{gaugeStates[gauge?.tone ?? ""] ?? "No data"}</span>
              <strong>{values[key]}</strong>
            </div>
          );
        })}
      </div>
      <div className="ov-foot">
        <span>
          Load {metrics?.load_1m ?? "—"} ·{" "}
          {workers == null ? "— workers" : plural(workers, "worker")}
        </span>
        <span>{networkCheck(network)}</span>
      </div>
    </article>
  );
}

function admissionCounts(
  ids: string[],
  meta: Record<string, Api>,
  reports: Map<string, Api>,
  governor: Api | null,
) {
  let green = 0;
  let yellow = 0;
  let red = 0;
  let online = 0;
  for (const id of ids) {
    const report = reports.get(id);
    const metrics = report?.data?.metrics;
    const gauges =
      metrics && meta[id]?.resources ? hardware(report, meta[id]) : [];
    const offline = Boolean(report?.error && !report?.data);
    if (report?.data) online++;
    const localMatch =
      meta[id]?.connection_kind === "local" || ids.length === 1;
    const govState = localMatch ? governor?.state : undefined;
    if (offline || gauges.some((g) => g.tone === "bad") || govState === "RED") {
      red++;
    } else if (gauges.some((g) => g.tone === "warn") || govState === "YELLOW") {
      yellow++;
    } else if (report?.data || govState === "GREEN") {
      green++;
    }
  }
  if (!ids.length && governor?.state) {
    if (governor.state === "RED") red = 1;
    else if (governor.state === "YELLOW") yellow = 1;
    else if (governor.state === "GREEN") green = 1;
  }
  return { green, yellow, red, online };
}

function ControlSummary({
  c,
  ids,
  online,
  admission,
  waitingCount,
  urgentCount,
  showSetup,
  onToggleSetup,
}: {
  c: Console;
  ids: string[];
  online: number;
  admission: { green: number; yellow: number; red: number };
  waitingCount: number | null;
  urgentCount: number;
  showSetup: boolean;
  onToggleSetup: () => void;
}) {
  const { e } = c;
  const totalHosts = ids.length;
  const healthText = !totalHosts
    ? e.shell
      ? "No hosts declared"
      : "Awaiting fleet probe"
    : online === totalHosts
      ? `${online}/${totalHosts} online`
      : e.probing
        ? `${online}/${totalHosts} probing`
        : `${online}/${totalHosts} online`;
  const healthTone =
    admission.red > 0
      ? "bad"
      : admission.yellow > 0 ||
          (totalHosts > 0 && online < totalHosts && !e.probing)
        ? "warn"
        : online > 0
          ? "good"
          : "";
  const pendingProposals = Array.isArray(e.methodEvidence?.proposals)
    ? e.methodEvidence.proposals.filter((p: Api) => p.status === "pending")
        .length
    : 0;
  return (
    <section className="ov-control" aria-label="Control summary">
      <div className="ov-control-cell">
        <span className="ov-control-label">Fleet Health</span>
        <div className="ov-control-main">
          <strong className={`mono ${healthTone}`}>{healthText}</strong>
          <button
            type="button"
            className="ov-setup-toggle"
            aria-expanded={showSetup}
            onClick={onToggleSetup}
          >
            {showSetup ? "Hide setup" : "Setup guide"}
          </button>
        </div>
        <span className="hint">
          {e.shell?.meta?.config_loaded
            ? `Rung ${e.shell.meta.rung ?? 1} · ${plural(totalHosts, "declared host")}`
            : "Single-host or unconfigured manifest"}
        </span>
      </div>

      <button
        type="button"
        className="ov-control-cell ov-control-btn"
        onClick={() => openGovernor(c)}
        disabled={!e.governor}
      >
        <span className="ov-control-label">Machine Readiness</span>
        <span className="ov-admission-counts">
          <Pill tone={admission.green > 0 ? "good" : ""}>
            Green {admission.green}
          </Pill>
          <Pill tone={admission.yellow > 0 ? "warn" : ""}>
            Yellow {admission.yellow}
          </Pill>
          <Pill tone={admission.red > 0 ? "bad" : ""}>Red {admission.red}</Pill>
        </span>
        <span className="hint">
          {e.governor?.state
            ? `Ready · Limit · Hold (${e.governor.state})`
            : "Ready · Limit · Hold (probing)"}
        </span>
      </button>

      <button
        type="button"
        className="ov-control-cell ov-control-btn"
        onClick={() => openWaiting(c)}
      >
        <span className="ov-control-label">Waiting Decisions</span>
        <span className="ov-control-main">
          <strong
            className={`mono ${urgentCount > 0 ? "bad" : (waitingCount ?? 0) > 0 ? "warn" : "good"}`}
          >
            {waitingCount == null
              ? "—"
              : waitingCount === 0
                ? "0 clear"
                : `${waitingCount} waiting`}
          </strong>
          {pendingProposals > 0 && (
            <Pill tone="warn">{pendingProposals} proposals</Pill>
          )}
        </span>
        <span className="hint">
          {urgentCount > 0
            ? `${plural(urgentCount, "urgent item")} require review`
            : "Operator queue & policy gates"}
        </span>
      </button>
    </section>
  );
}

function StepCommand({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="command">
      <code>{text}</code>
      <button
        type="button"
        aria-label={`Copy ${text}`}
        onClick={async () => {
          if (await copyText(text)) setCopied(true);
        }}
      >
        {copied ? "Copied" : "Copy"}
      </button>
    </div>
  );
}

function OnboardingStrip({
  configLoaded,
  doctorReady,
  workerCount,
}: {
  configLoaded: boolean;
  doctorReady: boolean;
  workerCount: number;
}) {
  const steps = [
    {
      num: "01",
      title: "Init",
      done: configLoaded,
      note: configLoaded
        ? "Fleet manifest detected"
        : "Generate fleet.yaml for this machine",
      cmd: "keel init --profile laptop --output ~/.config/keel/fleet.yaml --apply",
    },
    {
      num: "02",
      title: "Doctor",
      done: doctorReady,
      note: doctorReady
        ? "Host probes and governor active"
        : "Verify tools, paths, and admission limits",
      cmd: "keel doctor --json",
    },
    {
      num: "03",
      title: "First Worker",
      done: workerCount > 0,
      note:
        workerCount > 0
          ? `${plural(workerCount, "worker")} observed`
          : "Attach or observe a managed worker session",
      cmd: "keel workers",
    },
  ];
  const firstPending = steps.findIndex((s) => !s.done);
  return (
    <section className="ov-onboard" aria-label="First-run onboarding">
      <div className="ov-onboard-head">
        <span className="eyebrow">
          First-run setup · Init → Doctor → First Worker
        </span>
        <span className="hint mono">
          {steps.filter((s) => s.done).length}/3 complete
        </span>
      </div>
      <div className="ov-onboard-steps">
        {steps.map((step, index) => (
          <div key={step.num} className="ov-onboard-step">
            <div className="ov-onboard-top">
              <span className="mono hint">{step.num}</span>
              <strong>{step.title}</strong>
              <Pill tone={step.done ? "good" : ""}>
                {step.done
                  ? "Done"
                  : index === firstPending
                    ? "Next"
                    : "Queued"}
              </Pill>
            </div>
            <p className="hint">{step.note}</p>
            <StepCommand text={step.cmd} />
          </div>
        ))}
      </div>
    </section>
  );
}

function OverviewContent({ c }: { c: Console }) {
  const { e } = c;
  const meta = hostMetadata(e.shell);
  const ids = declaredHosts(meta);
  const reports = new Map<string, Api>(
    (e.status?.hosts ?? []).map((h: Api) => [h.id, h]),
  );
  const now = Date.now() / 1000;
  const network = new Map<string, NetworkReading>(
    ((e as Api).network?.hosts ?? []).map((h: Api) => [
      h.id,
      networkReading(h.data?.latest, now),
    ]),
  );
  const readings = Array.from(network.values());
  const mesh = meshSummary(readings);
  const latest = readings.reduce(
    (max, h) => Math.max(max, h.timestamp ?? 0),
    Date.parse(e.decisions?.generated_utc) / 1000 || 0,
  );
  const quota = providers(e);
  const remaining = quotaProviders.map((id) => {
    const p = quota.find((entry) => entry.id === id);
    if (p?.percent == null) return "—";
    return `${p.row.stale || p.status === "stale" ? "~" : ""}${p.percent}%`;
  });
  const roster: unknown[] | undefined = e.workers?.workers;
  const counts = new Map<string, number>();
  let active = 0;
  for (const worker of roster ?? []) {
    if (!isWorker(worker)) continue;
    counts.set(worker.host, (counts.get(worker.host) ?? 0) + 1);
    if (workerState(worker) !== "Idle") active++;
  }
  const unavailable = new Set<string>(e.workers?.hosts_unavailable ?? []);
  const groups = e.decisions ? decisionGroups(c) : [];
  const waitingTotal = e.decisions
    ? groups.reduce((sum, group) => sum + group.count, 0)
    : null;
  const waiting = waitingTotal ?? "—";
  const urgentCount = groups.reduce(
    (sum, group) => sum + (group.severity === "urgent" ? group.count : 0),
    0,
  );
  const admission = admissionCounts(ids, meta, reports, e.governor);
  const autoOnboard =
    e.shell?.meta?.config_loaded === false ||
    (ids.length <= 1 && (roster?.length ?? 0) === 0);
  const [setupOverride, setSetupOverride] = useState<boolean | null>(() => {
    const saved = stored("keel.overview.setup", "");
    return saved === "show" ? true : saved === "hide" ? false : null;
  });
  const showSetup = setupOverride ?? autoOnboard;
  const toggleSetup = () => {
    const next = !showSetup;
    setSetupOverride(next);
    persist("keel.overview.setup", next ? "show" : "hide");
  };
  const governor = e.governor;
  const state = governor?.state;
  const governorNote =
    governor?.reasons?.[0] ??
    (state === "GREEN"
      ? "All floors clear"
      : governor
        ? "Worker admission paused"
        : "Awaiting governor evidence");
  const show = c.show as (view: ViewId | "machines" | "network") => void;
  return (
    <>
      <header className="ov-head">
        <h1>Overview</h1>
        <span className="hint mono">
          SSE {c.connected ? "live" : "offline"} ·{" "}
          {e.shell ? plural(ids.length, "host") : "— hosts"} ·{" "}
          {latest
            ? `${new Date(latest * 1000).toISOString().slice(11, 19)} UTC`
            : "—"}
        </span>
      </header>
      <ControlSummary
        c={c}
        ids={ids}
        online={admission.online}
        admission={admission}
        waitingCount={waitingTotal}
        urgentCount={urgentCount}
        showSetup={showSetup}
        onToggleSetup={toggleSetup}
      />
      {showSetup && (
        <OnboardingStrip
          configLoaded={Boolean(e.shell?.meta?.config_loaded)}
          doctorReady={admission.online > 0 && Boolean(e.governor?.state)}
          workerCount={roster?.length ?? 0}
        />
      )}
      <section className="ov-ribbon" aria-label="Fleet readiness summary">
        <Stat
          label="Governor"
          value={
            governorLabels[state] ?? (e.probing ? "Probing" : "Unavailable")
          }
          tone={governorTones[state] ?? "pending"}
          note={governorNote}
          onClick={() => openGovernor(c)}
          disabled={!governor}
        />
        <Stat
          label="Provider Quota"
          value={remaining.join(" / ")}
          note={quotaLabel}
          onClick={() => show("machines")}
        />
        <Stat
          label="Mesh & Network"
          {...mesh}
          onClick={() => show("network")}
        />
        <Stat
          label="Active Workers"
          value={`${roster ? active : (e.workers?.working ?? "—")} running`}
          note={`${waiting} waiting review`}
          onClick={() => c.show("workers")}
        />
      </section>
      <section aria-labelledby="ov-hosts-title">
        <header className="ov-sec-head">
          <h2 id="ov-hosts-title" className="eyebrow">
            Fleet hosts · {e.shell ? ids.length : "—"}
          </h2>
          <button type="button" onClick={() => c.show("floor")}>
            Open 3D Floor →
          </button>
        </header>
        <div className="ov-hosts">
          {ids.map((id) => (
            <HostCard
              key={id}
              id={id}
              meta={meta[id]}
              report={reports.get(id)}
              network={network.get(id)}
              count={
                roster && !unavailable.has(id)
                  ? (counts.get(id) ?? 0)
                  : undefined
              }
              onClick={() => openHost(c, id)}
            />
          ))}
          {!ids.length && (
            <p className="hint">
              {e.shell ? "No fleet hosts declared." : "Loading fleet hosts…"}
            </p>
          )}
        </div>
      </section>
      <aside className="ov-peek" aria-label="Fleet topology">
        <div>
          <strong>Fleet topology</strong>
          <span>
            Explore the interactive 3D Floor, the exploding 5-layer Factory
            Stack and the Schedule Escapement.
          </span>
        </div>
        <div className="chips">
          <button type="button" onClick={() => c.show("floor")}>
            Floor 3D
          </button>
          <button type="button" onClick={() => show("machines")}>
            Machines
          </button>
        </div>
      </aside>
    </>
  );
}

export function OverviewView() {
  const c = useConsole();
  return (
    <section
      id="overview"
      className="view view-overview"
      aria-label="Overview"
      hidden={(c.view as string) !== "overview"}
    >
      {(c.view as string) === "overview" && <OverviewContent c={c} />}
    </section>
  );
}
