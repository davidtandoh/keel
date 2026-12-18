// Security workspace (Spec 35): Tier 1 posture and findings, the Tier 2
// opt-in box watchdog and the Tier 3 open-source sensor catalog. Every
// change goes through a guarded Plan → Confirm action.
import { useEffect, useState } from "react";
import { getJson } from "../api";
import { BrandMark, hasBrandMark } from "../components/BrandMark";
import { DomainIcon } from "../components/icons";
import {
  CommandDisclosure,
  InfoTip,
  Pill,
  StatusIcon,
} from "../components/kit";
import type { Api } from "../console/model";
import { useConsole } from "../console/store";

/** The interval the watchdog toggle proposes; the server owns the bounds. */
export const WATCHDOG_INTERVAL_S = 900;

/** The watchdog reports its scheduler, which belongs to one system. */
const PLATFORM_OS: Record<string, string> = {
  launchd: "macos",
  systemd: "linux",
};

/** Rust `security.rs` emits `clean`, `warning` or `critical`. */
const GRADE_META: Record<string, [label: string, tone: string]> = {
  clean: ["Clean", "good"],
  warning: ["Needs review", "warn"],
  critical: ["Critical", "bad"],
};
const SEVERITY_TONES: Record<string, string> = {
  critical: "bad",
  high: "bad",
  medium: "warn",
  low: "",
  info: "",
};

function formatInterval(seconds: number): string {
  if (seconds >= 3600 && seconds % 3600 === 0) {
    const hours = seconds / 3600;
    return hours === 1 ? "1 hour" : `${hours} hours`;
  }
  if (seconds >= 60 && seconds % 60 === 0) {
    return `${seconds / 60} min`;
  }
  return `${seconds} s`;
}

const ShieldSketch = () => (
  <svg className="sec-sketch" viewBox="0 0 120 56" aria-hidden="true">
    <path d="M60 6L84 14V29C84 41 74 49 60 53C46 49 36 41 36 29V14Z" />
    <path className="sketch-accent" d="M51 29L57 35L70 22" />
  </svg>
);

const list = (value: unknown): Api[] => (Array.isArray(value) ? value : []);
const count = (value: unknown) =>
  typeof value === "number" && Number.isFinite(value) ? value : 0;
const text = (value: unknown) =>
  value == null || value === "" ? "—" : String(value);

/**
 * Action IDs the server advertises at `/api/actions`, or null when the
 * catalog is unavailable or empty (older servers): then only the console's
 * interactive mode gates the buttons.
 */
export function advertisedActions(raw: unknown): Set<string> | null {
  const entries = Array.isArray(raw)
    ? raw
    : Array.isArray((raw as Api)?.actions)
      ? (raw as Api).actions
      : [];
  const ids = entries
    .map((entry: Api) => (typeof entry === "string" ? entry : entry?.action_id))
    .filter((id: unknown): id is string => typeof id === "string");
  return ids.length ? new Set(ids) : null;
}

function useActionCatalog(active: boolean): Set<string> | null {
  const [catalog, setCatalog] = useState<Set<string> | null>(null);
  useEffect(() => {
    // Read the catalog whenever the workspace is shown; it is small.
    if (!active) return;
    let live = true;
    getJson("/api/actions")
      .then((raw) => live && setCatalog(advertisedActions(raw)))
      .catch(() => live && setCatalog(null));
    return () => {
      live = false;
    };
  }, [active]);
  return catalog;
}

const UNSUPPORTED = "This server does not offer this action.";

function PostureStrip({ posture }: { posture: Api }) {
  const grade = String(posture?.grade ?? "unknown");
  const [gradeLabel, gradeTone] = GRADE_META[grade] ?? ["Not scanned", ""];
  const leaks: [string, number][] = [
    ["hostnames", count(posture?.hostnames_leaked)],
    ["paths", count(posture?.paths_leaked)],
    ["secrets", count(posture?.secrets_leaked)],
  ];
  return (
    <article className="sheet sec-posture" aria-label="Security posture">
      <div className="sec-posture-row">
        <span className="sec-grade" role="status">
          <StatusIcon tone={gradeTone} />
          <DomainIcon name="shield" size={16} />
          <span>{gradeLabel}</span>
        </span>
        <dl className="sec-leaks">
          {leaks.map(([label, value]) => (
            <div key={label} className={value > 0 ? "hit" : ""}>
              <dt>{label} leaked</dt>
              <dd>{value}</dd>
            </div>
          ))}
          <div>
            <dt>open findings</dt>
            <dd>{count(posture?.open_findings)}</dd>
          </div>
        </dl>
        <span className="hint mono">
          {posture?.scanned_utc
            ? `Scanned ${posture.scanned_utc}`
            : "Not scanned yet"}
        </span>
      </div>
    </article>
  );
}

function Findings({ findings }: { findings: Api[] }) {
  if (!findings.length)
    return (
      <article className="sheet sec-clean" aria-label="Findings">
        <div className="sec-clean-body">
          <StatusIcon tone="good" />
          <p>All local hygiene checks clean.</p>
        </div>
      </article>
    );
  return (
    <article className="sheet sheet-wide" aria-labelledby="sec-findings-title">
      <header className="sheet-head">
        <h2 id="sec-findings-title">Findings</h2>
        <Pill>{findings.length}</Pill>
      </header>
      <div className="scroll">
        <table className="sec-table">
          <thead>
            <tr>
              {["Severity", "Category", "Finding", "Target", "Remediation"].map(
                (name) => (
                  <th scope="col" key={name}>
                    {name}
                  </th>
                ),
              )}
            </tr>
          </thead>
          <tbody>
            {findings.map((f, index) => {
              const severity = String(f.severity ?? "info").toLowerCase();
              return (
                <tr key={String(f.id ?? index)}>
                  <td>
                    <Pill tone={SEVERITY_TONES[severity] ?? ""}>
                      {severity}
                    </Pill>
                  </td>
                  <td>
                    <span className="mono">{text(f.category)}</span>
                    {f.source && <span className="hint"> · {f.source}</span>}
                  </td>
                  <td>
                    <strong>{text(f.title)}</strong>
                    {f.detail && <span className="hint">{f.detail}</span>}
                  </td>
                  <td className="mono">{text(f.target)}</td>
                  <td>{text(f.remediation)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </article>
  );
}

function Watchdog({
  watchdog,
  onPlan,
  interactive,
  supported,
}: {
  watchdog: Api;
  onPlan: (id: string, params?: Record<string, unknown>) => void;
  interactive: boolean;
  supported: boolean;
}) {
  const installed = watchdog?.installed === true;
  const interval = count(watchdog?.interval_seconds) || WATCHDOG_INTERVAL_S;
  return (
    <article className="sheet sec-card" aria-labelledby="sec-watchdog-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="watchdog" size={16} />
          <h2 id="sec-watchdog-title">Box watchdog</h2>
          <InfoTip
            label="Box watchdog"
            text="Tier 2 opt-in watchdog: a native user-space schedule (launchd on macOS, systemd --user on Linux) that reruns the local scan. Off by default; no remote daemon."
          />
        </span>
        <span className="sec-inline-state">
          <StatusIcon tone={installed ? "good" : ""} />
          {installed ? "Installed" : "Off"}
        </span>
      </header>
      <div className="sec-card-body">
        <dl className="values">
          <div>
            <dt>Platform</dt>
            <dd>
              {watchdog?.platform && (
                <BrandMark
                  id={PLATFORM_OS[watchdog.platform] ?? watchdog.platform}
                  size={14}
                  className="inline-icon"
                />
              )}
              {text(watchdog?.platform)}
            </dd>
          </div>
          <div>
            <dt>Interval</dt>
            <dd className="mono">{formatInterval(interval)}</dd>
          </div>
          <div>
            <dt>Unit path</dt>
            <dd className="mono">{text(watchdog?.unit_path)}</dd>
          </div>
          <div>
            <dt>Last run (UTC)</dt>
            <dd className="mono">{text(watchdog?.last_run_utc)}</dd>
          </div>
        </dl>
        <div className="sec-actions">
          <button
            type="button"
            className={installed ? undefined : "primary"}
            disabled={!interactive || !supported}
            title={supported ? undefined : UNSUPPORTED}
            onClick={() =>
              onPlan("security.watchdog", {
                enable: !installed,
                interval_seconds: WATCHDOG_INTERVAL_S,
              })
            }
          >
            <DomainIcon name="watchdog" />
            {installed ? "Disable watchdog…" : "Enable watchdog…"}
          </button>
        </div>
      </div>
    </article>
  );
}

function Sensors({
  sensors,
  onPlan,
  interactive,
  supported,
}: {
  sensors: Api[];
  onPlan: (id: string, params?: Record<string, unknown>) => void;
  interactive: boolean;
  supported: boolean;
}) {
  return (
    <section className="sec-sensors" aria-labelledby="sec-sensors-title">
      <div className="subhead-row">
        <DomainIcon name="sensor" size={16} />
        <h2 id="sec-sensors-title">Open-source sensors</h2>
        <InfoTip
          label="Open-source sensors"
          text="Tier 3 optional open-source sensors. Keel verifies each sensor's prerequisites on PATH; it installs nothing. Install a sensor yourself with its own instructions."
        />
      </div>
      {sensors.length ? (
        <div className="sec-sensor-grid">
          {sensors.map((s) => {
            const id = String(s.id);
            const missing = list(s.missing_prerequisites).map(String);
            const requires = list(s.requires).map(String);
            // Presence is known only when the server checked PATH.
            const checked =
              Array.isArray(s.missing_prerequisites) ||
              s.prerequisites_met === true;
            return (
              <article
                key={id}
                className="sheet sec-sensor"
                aria-label={`${s.label || id} sensor`}
              >
                <header className="sheet-head">
                  <h3>
                    {hasBrandMark(id) ? (
                      <BrandMark id={id} className="inline-icon" />
                    ) : (
                      <DomainIcon
                        name="sensor"
                        size={16}
                        className="inline-icon"
                      />
                    )}
                    {s.label || id}
                  </h3>
                  <Pill tone={s.installed ? "good" : ""}>
                    {s.installed ? "Installed" : "Not installed"}
                  </Pill>
                </header>
                <div className="sec-card-body">
                  {s.role && <p className="hint">{s.role}</p>}
                  {requires.length > 0 && (
                    <div className="tags" aria-label="Prerequisites">
                      {requires.map((group) => (
                        <Pill
                          key={group}
                          tone={
                            missing.includes(group)
                              ? "warn"
                              : checked
                                ? "good"
                                : ""
                          }
                        >
                          {group.split("|").join(" or ")}
                        </Pill>
                      ))}
                    </div>
                  )}
                  {s.bootstrap_command && (
                    <CommandDisclosure
                      label="Show install command"
                      commands={String(s.bootstrap_command)}
                    />
                  )}
                  <div className="sec-actions">
                    <button
                      type="button"
                      disabled={!interactive || !supported}
                      title={supported ? undefined : UNSUPPORTED}
                      aria-label={`Verify prerequisites for ${s.label || id}`}
                      onClick={() =>
                        onPlan("security.bootstrap", { sensor: id })
                      }
                    >
                      <DomainIcon name="check" />
                      Verify prerequisites
                    </button>
                  </div>
                </div>
              </article>
            );
          })}
        </div>
      ) : (
        <p className="hint">No sensor recipes advertised by this server.</p>
      )}
    </section>
  );
}

export function SecurityView() {
  const c = useConsole();
  const data: Api | null = c.e.security ?? null;
  const interactive = c.e.session?.interactive !== false;
  const onPlan = (id: string, params?: Record<string, unknown>) =>
    c.plan(id, params);
  const catalog = useActionCatalog(c.view === "security");
  const supports = (id: string) => catalog === null || catalog.has(id);
  return (
    <section
      id="security"
      className="view view-security"
      aria-label="Security"
      hidden={c.view !== "security"}
    >
      <header className="net-head">
        <div className="net-head-title">
          <h1>Security</h1>
          <p className="net-sub">
            Local hygiene scan · opt-in watchdog · open-source sensors
          </p>
        </div>
        <div className="net-head-actions">
          <button
            type="button"
            className="primary"
            disabled={!interactive || !supports("security.scan")}
            title={supports("security.scan") ? undefined : UNSUPPORTED}
            onClick={() => onPlan("security.scan")}
          >
            <DomainIcon name="shield" />
            Run security scan
          </button>
        </div>
      </header>
      {data ? (
        <>
          <PostureStrip posture={data.posture ?? {}} />
          <Findings findings={list(data.findings)} />
          <Watchdog
            watchdog={data.watchdog ?? {}}
            onPlan={onPlan}
            interactive={interactive}
            supported={supports("security.watchdog")}
          />
          <Sensors
            sensors={list(data.sensors)}
            onPlan={onPlan}
            interactive={interactive}
            supported={supports("security.bootstrap")}
          />
        </>
      ) : (
        <article className="sheet sheet-wide" aria-label="Security posture">
          <div className="roster-empty sec-empty">
            <ShieldSketch />
            <h2>Security scan unavailable on this server</h2>
            <p>
              Security checks scan your machine for leaked hostnames, paths and
              secrets. Upgrade Keel to run scans from Studio.
            </p>
            <CommandDisclosure commands="keel security scan" />
          </div>
        </article>
      )}
    </section>
  );
}
