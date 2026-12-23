import { isTyping } from "../keyboard";
// Inspector drawers shared across workspaces. Each open* function names the
// drawer and hands the console a render function, so the body follows fresh evidence.
import {
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { getJson, postJson } from "../api";
import { object, type Row } from "../model";
import {
  gib,
  MIB,
  plural,
  runTone,
  shellWord,
  short,
  stamp,
  storage,
  words,
} from "../format";
import { harnessName, roleNames } from "../vocab";
import { BrandMark, hasBrandMark } from "../components/BrandMark";
import {
  actionIcon,
  DomainIcon,
  type DomainIconName,
} from "../components/icons";
import {
  Banner,
  Bullets,
  CheckDraw,
  Command,
  CommandDisclosure,
  LiveSpinner,
  PillIcons,
  StateGlyph,
  GaugeRow,
  InfoTip,
  ListRow,
  Pill,
  StatusIcon,
  Tags,
  Values,
} from "../components/kit";
import { ReclaimBreakdown } from "../components/ReclaimBreakdown";
import { RunAction } from "../components/RunAction";
import {
  HostConnectionCue,
  connectionMode,
  deliveryMode,
} from "../components/PeerHealth";
import { canNudge, useNudgeSender } from "../components/nudge";
import { DeliveryReceipt } from "../components/kit";
import {
  checkAnswer,
  compareDecisions,
  contractOptions,
  decisionContext,
  decisionPriority,
  DELIVERY_WORDS,
  OPTION_KEYS,
  priorityWord,
  recommendationText,
  recordAnswer,
  replyTarget,
  updateAnswerDelivery,
  useDecisionAnswer,
} from "./decisionContract";
import { HostLiveUpdates } from "../components/LiveUpdates";
import {
  authStates,
  dispatchState,
  backendLabel,
  conduitModel,
  extraDecisionMcpProposals,
  controlPlaneLabel,
  GOVERNOR_SPAWN_RULE,
  grouped,
  hardware,
  inFactory,
  priorities,
  providers,
  recommendationTargets,
  spawnWords,
  statusCommand,
  toolLabel,
  traceStore,
  windowSummary,
  type Api,
} from "./model";
import type { Console, ViewId } from "./store";

const H3 = ({ children }: { children: ReactNode }) => <h3>{children}</h3>;
const Hint = ({
  children,
  tone = "",
}: {
  children: ReactNode;
  tone?: string;
}) => <p className={`hint ${tone}`}>{children}</p>;
const cleanProse = (text: unknown): string =>
  String(text ?? "").replaceAll("`", "");

// --- Floor & Recovery -------------------------------------------------------

function HostRecoveryBody({ c, id }: { c: Console; id: string }) {
  const meta = c.e.shell?.hosts_meta?.[id];
  const host = c.e.status?.hosts?.find((entry: Api) => entry.id === id) ?? {
    id,
  };
  const metrics = host.data?.metrics ?? {};
  const swapAttr = metrics.swap_attribution;
  const report = host.governor;
  const swapHeadroom =
    typeof metrics.swap_total_bytes === "number" &&
    metrics.swap_total_bytes > 0 &&
    typeof metrics.swap_used_bytes === "number" &&
    metrics.swap_used_bytes >= 0 &&
    metrics.swap_used_bytes <= metrics.swap_total_bytes
      ? storage(metrics.swap_total_bytes - metrics.swap_used_bytes)
      : "Not reported";
  const memoryPressure =
    metrics.active_memory_pressure === true ||
    swapAttr?.cause === "active_pressure"
      ? "Active"
      : metrics.active_memory_pressure === false
        ? "None detected"
        : "Not measured";
  const admission =
    typeof report?.allow_background_spawns !== "boolean"
      ? "Not measured"
      : report.allow_background_spawns
        ? "Eligible; checked again before launch"
        : "Held by current policy";
  const swapActivity =
    metrics.swap_io_quiet === true
      ? "No swap I/O observed over 1 second"
      : metrics.swap_io_quiet === false
        ? "Swap I/O observed over 1 second"
        : "Not measured";
  const swapUsedMb =
    typeof metrics.swap_used_bytes === "number"
      ? Math.round(metrics.swap_used_bytes / MIB)
      : 0;
  const defaultCeilingMb =
    meta?.resources?.cold_swap_ceiling_mb ?? Math.max(4096, swapUsedMb + 512);
  const defaultYellowWorkers =
    meta?.resources?.yellow_max_background_workers ?? 1;

  const [ceilingMb, setCeilingMb] = useState(String(defaultCeilingMb));
  const [yellowWorkers, setYellowWorkers] = useState(
    String(defaultYellowWorkers),
  );
  const [hkReport, setHkReport] = useState<Api | null>(null);
  const [hkLoading, setHkLoading] = useState(true);
  const [hkError, setHkError] = useState("");

  useEffect(() => {
    let active = true;
    setHkLoading(true);
    setHkError("");
    getJson(`/api/housekeep?host=${encodeURIComponent(id)}`)
      .then((res) => {
        if (!active) return;
        const hostOutcome = Array.isArray(res.hosts)
          ? res.hosts.find((entry: Api) => entry.host_id === id)
          : null;
        setHkReport(hostOutcome?.report ?? res);
      })
      .catch((err) => {
        if (active) {
          setHkError(
            err instanceof Error
              ? err.message
              : "Could not probe housekeeping.",
          );
        }
      })
      .finally(() => {
        if (active) setHkLoading(false);
      });
    return () => {
      active = false;
    };
  }, [id, c.revision]);

  const topProcs: Api[] = Array.isArray(swapAttr?.top_processes)
    ? swapAttr.top_processes
    : [];
  const hkCandidates: Api[] = Array.isArray(hkReport?.candidates)
    ? hkReport.candidates
    : [];
  const coldHolders = hkCandidates.filter(
    (item) => item.category === "cold_swap_holders",
  );
  const tier1Candidates = hkCandidates.filter(
    (item) => item.action === "tier1_safe_reclaim",
  );
  const reclaimableBytes: number =
    hkReport?.estimated_reclaimable_bytes ??
    c.e.housekeep?.estimated_reclaimable_bytes ??
    0;
  const hasSafeTargets =
    !hkLoading && (tier1Candidates.length > 0 || reclaimableBytes > 0);
  const inspectHost = (c.e.inspect?.hosts ?? []).find(
    (entry: Api) => entry.id === id,
  );
  const hasInspectFindings = Boolean(
    inspectHost &&
    !inspectHost.unavailable &&
    (inspectHost.estimated_reclaimable_bytes > 0 ||
      Object.keys(inspectHost.finding_groups ?? {}).length > 0),
  );
  const pressureCause =
    swapAttr?.cause || hkReport?.pressure_cause || "swap_or_resource_pressure";
  const parsedCeiling = Number(ceilingMb);
  const parsedYellow = Number(yellowWorkers);
  const tuneValid =
    Number.isInteger(parsedCeiling) &&
    parsedCeiling >= 1 &&
    Number.isInteger(parsedYellow) &&
    parsedYellow >= 0;

  return (
    <>
      <Tags>
        <Pill tone="warn">Cause · {words(String(pressureCause))}</Pill>
        {swapUsedMb > 0 && <Pill>Swap · {swapUsedMb} MiB</Pill>}
        {reclaimableBytes > 0 && (
          <Pill tone="good">Reclaimable · {storage(reclaimableBytes)}</Pill>
        )}
      </Tags>

      <Values
        rows={[
          ["Memory pressure", memoryPressure],
          ["Swap headroom", swapHeadroom],
          ["Recent swap activity", swapActivity],
          ["Background jobs", admission],
        ]}
      />
      {report?.idle_swap_candidate && (
        <p className="hint">
          Swap is nearly full but idle. It does not hold background jobs.
        </p>
      )}
      {Array.isArray(report?.reasons) && report.reasons.length > 0 && (
        <p className="hint">{report.reasons.join(" · ")}</p>
      )}
      <div className="subhead-row">
        <H3>Swap attribution &amp; top holders</H3>
        <InfoTip
          label="Swap recovery"
          text="Inspect top swap holders, delete safe regenerable caches, or adjust per-host pressure thresholds."
        />
      </div>
      {topProcs.length > 0 ? (
        <Values
          className="values-holders"
          rows={topProcs.map((proc) => [
            `PID ${proc.pid} · ${proc.command}`,
            storage(proc.bytes ?? 0),
          ])}
        />
      ) : coldHolders.length > 0 ? (
        <Values
          className="values-holders"
          rows={coldHolders.map((holder) => [
            String(holder.path ?? "holder"),
            storage(holder.estimated_bytes ?? 0),
          ])}
        />
      ) : (
        <span className="hint">
          {hkLoading ? "Scanning…" : "No holders above threshold."}
        </span>
      )}
      {hkError && <Hint tone="bad">{hkError}</Hint>}

      <H3>1 · Safe cleanup (Tier 1)</H3>
      <span className="hint" role="status">
        {hkLoading
          ? "Measuring reclaimable targets…"
          : `${plural(tier1Candidates.length, "safe target")} · ${storage(reclaimableBytes)} reclaimable`}
      </span>
      <Tags>
        <button
          type="button"
          className={hasSafeTargets ? "primary" : undefined}
          disabled={!hasSafeTargets}
          onClick={() => c.plan("housekeep.safe_reclaim", { host: id })}
        >
          Delete reclaimable files
        </button>
        {hasInspectFindings && (
          <button
            type="button"
            onClick={() => c.plan("inspect.clean", { host: id })}
          >
            Clean managed findings
          </button>
        )}
      </Tags>

      {!hkLoading && <ReclaimBreakdown report={hkReport} />}

      <div className="subhead-row">
        <H3>2 · Tune pressure thresholds</H3>
        <InfoTip
          label="Threshold tuning"
          text={`Updates the advisory swap ceiling and Yellow worker cap for ${id} in fleet.yaml. Swap does not gate jobs.`}
        />
      </div>
      <div className="field">
        <label className="field">
          Advisory cold swap ceiling (MiB)
          <input
            type="number"
            min={1}
            step={256}
            value={ceilingMb}
            onChange={(e) => setCeilingMb(e.target.value)}
          />
        </label>
        <label className="field">
          Yellow max background workers
          <input
            type="number"
            min={0}
            step={1}
            value={yellowWorkers}
            onChange={(e) => setYellowWorkers(e.target.value)}
          />
        </label>
        <button
          type="button"
          disabled={!tuneValid}
          onClick={() =>
            c.plan("host.tune_resources", {
              host: id,
              cold_swap_ceiling_mb: parsedCeiling,
              yellow_max_background_workers: parsedYellow,
            })
          }
        >
          Save pressure thresholds
        </button>
      </div>

      <CommandDisclosure
        commands={`keel housekeep --host ${shellWord(id)} --dry-run --json`}
      />
      <button type="button" onClick={() => openHost(c, id)}>
        ← Back to host engine bay
      </button>
    </>
  );
}

export function openHostRecovery(c: Console, id: string) {
  c.open("Recover / Get Healthy", id, (current) => (
    <HostRecoveryBody c={current} id={id} />
  ));
}

const doctorOutcomeTone: Record<string, string> = {
  pass: "good",
  warn: "warn",
  fail: "bad",
};

const doctorCheckLabels: Record<string, string> = {
  fleet_config: "Fleet config",
  git: "Git",
  ssh: "SSH",
  gh: "GitHub CLI",
  coordinator: "Coordinator",
  control_plane: "Control plane",
  agent_cli: "Agent CLI",
  tailscale: "Tailscale",
  free_disk: "Free disk",
  swap: "Swap",
  tailnet_listeners: "Tailnet listeners",
  isolation_posture: "Isolation posture",
  isolation_coverage: "Isolation coverage",
  component_pins: "Component pins",
  host_probe: "Host probe",
};

const doctorCheckLabel = (id: string): string => {
  if (doctorCheckLabels[id]) return doctorCheckLabels[id];
  const text = words(id);
  return text ? text[0].toUpperCase() + text.slice(1) : id;
};

function DoctorBody({ c }: { c: Console }) {
  const [report, setReport] = useState<Api | null>(null);
  const [loading, setLoading] = useState(true);
  const [fallback, setFallback] = useState(false);

  const runCheck = (refresh: boolean) => {
    setLoading(true);
    getJson(refresh ? "/api/doctor?refresh=1" : "/api/doctor")
      .then((res) => {
        if (Array.isArray(res?.checks)) {
          setReport(res);
          setFallback(false);
        } else {
          setFallback(true);
        }
      })
      .catch(() => {
        setFallback(true);
      })
      .finally(() => setLoading(false));
  };

  useEffect(() => {
    runCheck(false);
  }, [c.revision]);

  const hosts: Api[] = c.e.status?.hosts ?? [];
  const governor = c.e.governor;
  const online = hosts.filter((h) => Boolean(h.data)).length;
  const offline = hosts.filter((h) => !h.data && Boolean(h.error)).length;
  const checks: Api[] = Array.isArray(report?.checks) ? report.checks : [];
  const outcome = String(report?.outcome ?? "");

  return (
    <>
      <Tags>
        {outcome && (
          <Pill tone={doctorOutcomeTone[outcome] ?? ""}>
            {outcome === "pass"
              ? "Ready"
              : outcome === "warn"
                ? "Warnings"
                : "Needs attention"}
          </Pill>
        )}
        {governor && (
          <Pill tone={governorTones[governor.state]}>{governor.state}</Pill>
        )}
        <Pill>{online} online</Pill>
        {offline > 0 && <Pill tone="bad">{offline} offline</Pill>}
      </Tags>
      {loading && !report && <Hint>Running local readiness checks…</Hint>}
      {checks.length > 0 ? (
        <>
          <H3>Local checks</H3>
          {checks.map((check: Api) => {
            const tone = doctorOutcomeTone[String(check.outcome)] ?? "";
            const cardTone = tone === "good" ? "" : tone;
            return (
              <article
                key={String(check.id)}
                className={cardTone ? `card ${cardTone}` : "card"}
              >
                <div className="subhead-row">
                  <StatusIcon
                    tone={tone}
                    label={String(check.outcome ?? "check")}
                  />
                  <h4>{doctorCheckLabel(String(check.id ?? ""))}</h4>
                </div>
                <p>{cleanProse(check.detail)}</p>
                {check.fix_hint && <Hint>{cleanProse(check.fix_hint)}</Hint>}
              </article>
            );
          })}
        </>
      ) : (
        fallback && (
          <>
            {governor?.reasons?.length > 0 && (
              <Bullets items={governor.reasons} />
            )}
            <Values
              rows={hosts.map((h) => [
                h.id,
                h.data
                  ? `Online · swap ${gib(h.data.metrics?.swap_used_bytes)}`
                  : `Offline (${h.error ?? "unreachable"})`,
              ])}
            />
          </>
        )
      )}
      <Tags>
        <button
          type="button"
          className="primary"
          disabled={loading}
          onClick={() => {
            runCheck(true);
            c.refresh(true);
          }}
        >
          {loading ? "Checking…" : "Run doctor again"}
        </button>
        <button type="button" onClick={() => c.plan("component.check_pins")}>
          Check component pins
        </button>
      </Tags>
      <CommandDisclosure commands="keel doctor" />
    </>
  );
}

export function openDoctor(c: Console) {
  c.open("Readiness check", "Fleet doctor", (current) => (
    <DoctorBody c={current} />
  ));
}

// --- Floor ------------------------------------------------------------------

export function openHost(c: Console, id: string) {
  c.open("Host engine bay", id, (c) => {
    const meta = c.e.shell?.hosts_meta[id];
    const view = c.floor?.hosts.find((entry) => entry.id === id);
    if (!meta || !view)
      return (
        <>
          <span className="hint">Host evidence unavailable.</span>
          {meta && meta.connection_kind !== "local" && (
            <HostLiveUpdates c={c} host={id} />
          )}
        </>
      );
    const host = c.e.status?.hosts.find((entry: Api) => entry.id === id) ?? {
      id,
    };
    const subtitle = [
      String(meta.connection_kind).toUpperCase(),
      host.data?.os,
      host.data?.arch,
      host.data && host.data.hostname !== id ? host.data.hostname : null,
    ]
      .filter(Boolean)
      .join(" · ");
    const advice = c.e.advise?.fleet_health?.hosts.find(
      (entry: Api) => entry.id === id,
    );
    const focused = c.stage.current?.focused === id;
    return (
      <>
        <Tags>
          <Pill tone={view.tone}>{view.health}</Pill>
          <Pill>{view.profile}</Pill>
          {view.roles.map((role) => (
            <Pill key={role}>{roleNames[role] ?? role}</Pill>
          ))}
          <HostConnectionCue mode={connectionMode(c.e, id)} />
        </Tags>
        <span className="hint">{subtitle}</span>
        {meta.connection_kind !== "local" && (
          <HostLiveUpdates c={c} host={id} />
        )}
        {c.showWorkersOn && (
          <button
            type="button"
            className="host-workers-link"
            onClick={() => c.showWorkersOn?.(id)}
          >
            <DomainIcon name="worker" />
            Show workers on {id}
          </button>
        )}
        {(view.tone === "bad" ||
          view.tone === "warn" ||
          view.red ||
          advice?.warnings.length > 0 ||
          Boolean(host.data?.metrics?.swap_attribution)) &&
          host.data && (
            <div className="field">
              <button
                type="button"
                className="primary"
                onClick={() => openHostRecovery(c, id)}
              >
                Recover / Get Healthy
              </button>
            </div>
          )}
        {view.issues.length > 0 && (
          <>
            <H3>Sign-in and hygiene callouts</H3>
            {view.issues.map((issue, index) => (
              <article key={index} className={`card ${issue.tone}`}>
                <Tags>
                  <Pill tone={issue.tone}>{issue.label}</Pill>
                  <Pill>{issue.detail}</Pill>
                </Tags>
                {issue.command && <Command text={issue.command} />}
              </article>
            ))}
            <Tags>
              <button type="button" onClick={() => c.show("machines")}>
                Open accounts &amp; machines
              </button>
              <button type="button" onClick={() => c.showPane("mates")}>
                Open coordinator hygiene
              </button>
            </Tags>
          </>
        )}
        {host.data ? (
          <>
            {view.load && (
              <>
                <H3>Live engine telemetry</H3>
                <GaugeRow
                  label="Load, 1 min"
                  value={`${host.data.metrics.load_1m.toFixed(2)} / ${host.data.metrics.cpu_cores ? plural(host.data.metrics.cpu_cores, "core") : "cores unknown"}`}
                  gauge={{
                    ratio: view.load.ratio,
                    tone: view.load.tone === "good" ? "" : view.load.tone,
                    mark: 1,
                  }}
                />
              </>
            )}
            <div className="subhead-row">
              <H3>Chassis gauges</H3>
              <InfoTip
                label="Chassis gauges"
                text="Each bar fills toward its RED threshold."
              />
            </div>
            {hardware(
              host,
              meta,
              meta.connection_kind === "local" ? c.e.governor : undefined,
            ).map((gauge) => (
              <div key={gauge.key} className="field">
                <GaugeRow
                  label={gauge.name}
                  value={gauge.value}
                  gauge={{
                    ratio: gauge.ratio,
                    tone: gauge.tone === "good" ? "" : gauge.tone,
                    mark: 1,
                  }}
                />
                <span
                  className={`hint ${gauge.tone === "good" ? "" : gauge.tone}`}
                >
                  {gauge.word} · {gauge.reference}
                </span>
              </div>
            ))}
          </>
        ) : (
          <span className="hint">
            {!host.error && c.e.probing
              ? "Waiting for metrics…"
              : "Host probe unavailable."}
          </span>
        )}
        {advice?.warnings.length > 0 && (
          <>
            <H3>Advisor evidence</H3>
            <Bullets
              items={advice.warnings.map(
                (warning: Api) => `${warning.severity} · ${warning.reason}`,
              )}
            />
          </>
        )}
        <H3>Worker slots</H3>
        <Values
          rows={[
            ["Active agent processes", view.workers.active],
            ["Concurrent workers", meta.resources.max_concurrent_workers],
            [
              "Admission",
              view.workers.open == null
                ? "Not probed from this console"
                : view.workers.open
                  ? "Open"
                  : "Held · background spawns held",
            ],
            [
              "Worker idle timeout",
              `${meta.resources.worker_idle_timeout_s} s`,
            ],
            ["Free disk floor", `${meta.resources.min_free_disk_gb} GiB`],
          ]}
        />
        <H3>Capabilities</H3>
        {view.capabilities.length ? (
          <Tags>
            {view.capabilities.map((capability) => (
              <Pill key={capability}>{capability}</Pill>
            ))}
          </Tags>
        ) : (
          <span className="hint">None</span>
        )}
        {host.data?.tools && (
          <details>
            <summary>Tools ({Object.keys(host.data.tools).length})</summary>
            <Values
              rows={Object.entries(host.data.tools).map(([name, tool]) => [
                name,
                toolLabel(tool),
              ])}
            />
          </details>
        )}
        <Tags>
          <button
            type="button"
            onClick={() => {
              if (c.showWorkersOn) {
                c.showWorkersOn(id);
              } else {
                c.show("workers");
                c.close();
              }
            }}
          >
            Open workers on this host
          </button>
          {c.stage.current && (
            <button
              type="button"
              onClick={() => {
                c.stage.current?.focus(focused ? null : id);
                openHost(c, id);
              }}
            >
              {focused ? "Back to fleet" : "Fly into engine bay"}
            </button>
          )}
        </Tags>
        <RunAction label="Re-check status" source="status" />
        <CommandDisclosure
          commands={
            meta.connection_kind === "local"
              ? [statusCommand, "keel governor status --config fleet.yaml"]
              : statusCommand
          }
        />
      </>
    );
  });
}

function openLink(c: Console, key: string) {
  const link = c.floor?.links.find(
    ({ type, from, to }) => `${type}:${from}>${to}` === key,
  );
  if (!link) return;
  const titles = {
    control: "Control-plane beam",
    ssh: "SSH execution conduit",
    trace: "Trace stream",
  };
  const section = link.type === "trace" ? "Trace pipeline" : "Conduit";
  c.open(section, titles[link.type], (c) => (
    <>
      <Values
        rows={[
          ["From", link.from],
          ["To", link.to],
          ["Carries", link.label],
        ]}
      />
      <Bullets items={link.tip.slice(2).filter(Boolean)} />
      {link.type === "trace" ? (
        <>
          <button type="button" onClick={() => c.show("flows")}>
            Open Tracing
          </button>
          <CommandDisclosure commands="keel tracing status --config fleet.yaml" />
        </>
      ) : (
        <CommandDisclosure commands={statusCommand} />
      )}
    </>
  ));
}

export function openProvider(c: Console, id: string) {
  const name = providers(c.e).find((entry) => entry.id === id)?.label ?? id;
  c.open("Provider quota", name, (c) => {
    const provider = providers(c.e).find((entry) => entry.id === id);
    if (!provider) return <span className="hint">Provider unavailable.</span>;
    const windows: Api[] = provider.row.windows ?? [];
    const profiles: Api[] = (c.e.accounts?.profiles ?? []).filter(
      (profile: Api) => profile.harness === id,
    );
    return (
      <>
        <Tags>
          <Pill tone={provider.tone}>{provider.reading}</Pill>
          {provider.optional && (
            <InfoTip
              label="Optional provider"
              text="Optional provider. Configure only when you want quota tracking for it."
            />
          )}
        </Tags>
        {windows.length ? (
          windows.map((w) => (
            <GaugeRow
              key={w.id ?? w.label}
              label={
                w.resets_at ? `${w.label} · resets ${w.resets_at}` : w.label
              }
              value={`${w.remaining_percent}%`}
              gauge={{
                ratio: w.remaining_percent / 100,
                tone: w.remaining_percent <= 20 ? "warn" : provider.tone,
              }}
            />
          ))
        ) : (
          <GaugeRow
            label="Remaining"
            value={
              provider.percent == null
                ? "Percentage not reported"
                : `${provider.percent}%`
            }
            gauge={{ ratio: provider.level, tone: provider.tone }}
          />
        )}
        {provider.row.detail && (
          <span className="hint">{provider.row.detail}</span>
        )}
        {provider.row.recovery_hint && (
          <>
            <H3>{provider.optional ? "Optional setup" : "Recovery"}</H3>
            <Hint>{provider.row.recovery_hint}</Hint>
          </>
        )}
        <H3>Across the fleet</H3>
        {profiles.map((profile, index) => (
          <ListRow
            key={index}
            title={`${profile.host} · ${profile.label}`}
            sub={[
              (authStates[profile.auth_state] ?? authStates.unavailable)[0],
              profile.remaining_percent == null
                ? "Quota unavailable"
                : `${profile.remaining_percent}%`,
              windowSummary(profile.windows),
            ]
              .filter(Boolean)
              .join(" · ")}
          />
        ))}
        {!profiles.length && (
          <span className="hint">No matching accounts.</span>
        )}
        <CommandDisclosure commands="keel accounts --json" />
      </>
    );
  });
}

/** Open the inspector for one node picked on the floor stage. */
export function pickFloor(c: Console, kind: string, id: string) {
  if (kind === "host") openHost(c, id);
  else if (kind === "link") openLink(c, id);
  else if (kind === "provider") openProvider(c, id);
  else if (kind === "valve" || kind === "manifold")
    openTrace(
      c,
      kind === "valve" ? "valve" : id === "trace" ? "manifold" : "control",
    );
  else if (kind === "github")
    c.open("External API edge", "GitHub", (c) => (
      <>
        <Values
          rows={Object.entries(c.e.toolMatrix?.gh?.hosts ?? {}).map(
            ([host, tool]) => [host, toolLabel(tool)],
          )}
        />
        <div className="subhead-row">
          <button type="button" onClick={() => openCi(c)}>
            Open CI allowance
          </button>
          <InfoTip
            label="External API edge"
            text="The gh CLI reaches the GitHub API outside the tailnet boundary."
          />
        </div>
      </>
    ));
}

export const governorTones: Record<string, string> = {
  GREEN: "good",
  YELLOW: "warn",
  RED: "bad",
};

export function openGovernor(c: Console) {
  if (!c.e.governor && !c.e.control) return;
  c.open(
    "Governor",
    `Local governor ${c.e.governor?.state ?? "unknown"}`,
    (c) => {
      const governor = c.e.governor;
      const stopped =
        dispatchState(c.e.control).paused || governor?.stopped === true;
      if (!governor)
        return (
          <>
            <p className="warn">Governor unavailable.</p>
            <p>{c.e.control?.reason}</p>
            <Command text="keel stop --clear" />
          </>
        );
      const metrics = governor.metrics ?? {};
      return (
        <>
          <Tags>
            <Pill tone={stopped ? "bad" : governorTones[governor.state]}>
              {stopped ? "Stopped" : governor.state}
            </Pill>
            <Pill
              tone={
                !stopped && governor.allow_background_spawns ? "good" : "bad"
              }
            >
              {stopped ? "New dispatch blocked" : spawnWords(governor)}
            </Pill>
          </Tags>
          {stopped && (
            <>
              <p className="bad">
                {c.e.control?.reason ||
                  governor.reasons?.[0] ||
                  "Emergency stop active"}
              </p>
              <Command text="keel stop --clear" />
            </>
          )}
          {governor.resource_admission && (
            <p>Resource admission: {governor.resource_admission.state}</p>
          )}
          {(governor.reasons?.length ?? 0) > 0 && (
            <Bullets items={governor.reasons} />
          )}
          <Values
            rows={[
              ["RAM used", gib(metrics.ram_used_bytes)],
              ["RAM total", gib(metrics.ram_total_bytes)],
              ["Swap used", gib(metrics.swap_used_bytes)],
              ["Disk free", gib(metrics.free_disk_bytes)],
              [
                "Recommended worker idle timeout",
                `${governor.recommended_worker_idle_timeout_s} s`,
              ],
            ]}
          />
          <div className="subhead-row">
            <H3>Safety invariant</H3>
            <InfoTip label="Governor spawn rule" text={GOVERNOR_SPAWN_RULE} />
          </div>
          <RunAction label="Re-check capacity" source="status" />
          <CommandDisclosure
            commands={[
              "keel governor status --config fleet.yaml",
              "keel inspect --clean --dry-run",
            ]}
          />
        </>
      );
    },
  );
}

// --- Trace pipeline -----------------------------------------------------------

export function openTrace(c: Console, id: string) {
  if (id === "control") {
    c.open("Tailnet manifold", "Control manifold", (c) => {
      const plane = c.e.shell?.topology.control_plane;
      return (
        <>
          <Values
            rows={[
              [`${controlPlaneLabel(plane)} host`, plane?.host],
              ["Exposure", plane?.exposure],
            ]}
          />
          <CommandDisclosure commands={statusCommand} />
        </>
      );
    });
    return;
  }
  const first = conduitModel(c.e);
  const title = [...first.sources, ...first.hops, ...first.branches].find(
    (hop) => hop.id === id,
  )?.title;
  if (!title) return;
  c.open("Trace pipeline", title, (c) => {
    const { sources, hops, branches, report, topology, readerOnly, issues } =
      conduitModel(c.e);
    const entry = [...sources, ...hops, ...branches].find(
      (hop) => hop.id === id,
    );
    if (!entry) return null;
    const serve = report?.tailscale_serve;
    const host = topology?.primary_host;
    const count = (value: unknown) =>
      typeof value === "number" ? value.toLocaleString() : null;
    const yes = (value: unknown) => (value ? "Yes" : "No");
    let about: string;
    let rows: [string, string | number | null | undefined][] = [];
    if (id.startsWith("harness:")) {
      const state = report?.harnesses?.[id.slice(8)];
      about = !state
        ? `Keel hasn't checked whether ${title} sends its runs here.`
        : state.aligned
          ? `${title} sends each run to your trace store.`
          : state.present
            ? `${title} is set up for tracing, but not for this store.`
            : `${title} isn't sending traces yet.`;
      rows = [
        ["Sends traces to", state?.tracking_uri],
        ["Experiment", state?.experiment_id],
      ];
    } else if (id === "valve") {
      const on = topology?.redactor_port != null;
      about = on
        ? "Removes tokens and other secrets from each run before it is stored."
        : "Runs are stored without removing secrets first.";
      rows = [
        ["Listens on", on ? `127.0.0.1:${topology.redactor_port}` : null],
        ["Receives from", topology?.export_from?.join(", ")],
      ];
    } else if (id === "manifold") {
      about = "Lets your other machines send their runs here over Tailscale.";
      rows = [
        ["Address", topology?.ingest_url],
        ["Tailscale running", serve ? yes(serve.available ?? true) : null],
        ["Shared with machines", serve ? yes(serve.ingest_advertised) : null],
      ];
    } else if (id === "collector") {
      const health = report?.collector?.health;
      about = readerOnly
        ? `Keel reads runs straight from ${backendLabel(readerOnly)}. There is no collector to manage.`
        : "Receives finished runs and passes them to the trace store.";
      rows = [
        ["Runs on", host],
        ["Batches received", count(health?.accepted_batches)],
        ["Batches delivered", count(health?.delivered_batches)],
        ["Batches dropped", count(health?.dropped_batches)],
      ];
    } else if (id === "store") {
      const store = report?.storage_diagnostics;
      const declared = c.e.shell?.topology?.tracing;
      about = "Keeps every recorded run so you can read it later.";
      rows = [
        ["Runs on", host],
        ["Engine", topology?.engine ? backendLabel(topology.engine) : null],
        ["Port", topology?.port],
        ["Experiment", topology?.experiment_id],
        ["Retention", declared ? traceStore(declared) : null],
        ["Size", store?.db_bytes != null ? storage(store.db_bytes) : null],
      ];
    } else {
      about = "The web page where you can open the raw traces.";
      rows = [
        ["Address", topology?.ui_url],
        ["Shared with devices", serve ? yes(serve.ui_advertised) : null],
      ];
    }
    const problems = issues[id] ?? [];
    const needsSetup =
      !topology ||
      problems.some(({ setup }) => setup) ||
      (id.startsWith("harness:") && entry.optional);
    return (
      <>
        <p
          className={`conduit-status ${entry.tone || "off"}`}
          title={entry.term}
        >
          <StatusIcon tone={entry.tone} />
          {entry.sub}
        </p>
        <p className="conduit-about">{about}</p>
        {problems.length > 0 && (
          <ul className="conduit-issues" aria-label="What to fix">
            {problems.map(({ problem, fix, raw }) => (
              <li key={problem} title={raw}>
                <strong>{problem}</strong>
                <span>{fix}</span>
              </li>
            ))}
          </ul>
        )}
        <Values
          rows={rows}
          className={id === "ui" || id === "manifold" ? "conduit-address" : ""}
        />
        {needsSetup && c.openSetupHub && (
          <div className="conduit-setup">
            <button
              type="button"
              className="primary"
              onClick={() => c.openSetupHub?.("tracing")}
            >
              Set up tracing
            </button>
          </div>
        )}
        {topology && (
          <div className="conduit-actions">
            <RunAction label="Re-check tracing" source="tracing" />
            <RunAction label="Send test trace" action="tracing.canary" />
            <details>
              <summary>Show commands</summary>
              <Command text="keel tracing status --config fleet.yaml" />
              <Command text="keel tracing canary --config fleet.yaml" />
            </details>
          </div>
        )}
      </>
    );
  });
}

// --- Advisor triage -----------------------------------------------------------

function RecommendationEvidence({ c, rec }: { c: Console; rec: Api }) {
  const advise = c.e.advise;
  if (rec.category === "tool_drift")
    return (
      <>
        {(advise.drift?.tools.remediation ?? []).map((fix: Api, i: number) => (
          <div key={i} className="field">
            <span className="hint">
              {fix.tool}
              {fix.host ? ` on ${fix.host}` : " across the fleet"}
              {fix.requires_owner_approval ? " · owner approval required" : ""}
            </span>
            <Command text={fix.argv.map(shellWord).join(" ")} />
          </div>
        ))}
      </>
    );
  if (rec.category === "instruction_drift")
    return (
      <Bullets
        className="paths"
        items={(advise.drift?.instructions ?? []).map(
          ({ harness, path }: Api) => `${harnessName(harness)} · ${path}`,
        )}
      />
    );
  if (rec.category === "skill_review" || rec.category === "skill_retirement") {
    const review = rec.category === "skill_review";
    const names: string[] =
      (review
        ? advise.method_and_skills?.review_needed_skills
        : advise.method_and_skills?.dormant_skill_sample) ?? [];
    return (
      <Tags>
        {names.map((name) => (
          <Pill key={name} tone={review ? "warn" : ""}>
            {name}
          </Pill>
        ))}
      </Tags>
    );
  }
  if (rec.category === "kb_curation")
    return (
      <>
        {(c.e.method?.kb?.pending ?? []).map((proposal: Api, i: number) => (
          <div key={i} className="field">
            <span className="hint">{proposal.title}</span>
            <Command text={proposal.approve_command} />
          </div>
        ))}
      </>
    );
  if (rec.category === "fleet_health")
    return (
      <>
        {(advise.fleet_health?.hosts ?? []).flatMap((host: Api) => [
          ...host.warnings.map((warning: Api, i: number) => (
            <span key={`${host.id}${i}`} className="hint">
              {host.id} · {warning.severity} · {warning.reason}
            </span>
          )),
          host.reachability === "unavailable" ? (
            <Hint key={host.id} tone="bad">
              {host.id} · probe unavailable
            </Hint>
          ) : null,
        ])}
      </>
    );
  return null;
}

const recViews: Record<string, ViewId> = {
  fleet_health: "floor",
  provider_auth: "floor",
  tool_drift: "machines",
};

/** Jump to the node one severity is about and list its findings with evidence. */
export function openTriage(c: Console, priority: string, current = 0) {
  const all: Api[] = c.e.advise?.prioritized_recommendations ?? [];
  const recs = all.filter((rec) => rec.priority === priority);
  if (!recs.length) return;
  const [label, tone] = priorities[priority];
  const rec = recs[current];
  if (rec.category === "backpass_hygiene") c.showPane("memory");
  else c.show(recViews[rec.category] ?? "method");
  const [target] = recommendationTargets(c.e, rec);
  if (target) {
    c.stage.current?.focus(target.kind === "host" ? target.id : null);
    c.stage.current?.select(target.kind, target.id);
  }
  c.open(
    "Advisor triage",
    `${label} priority · ${plural(recs.length, "finding")}`,
    (c) => (
      <>
        {recs.map((rec, index) => (
          <article
            key={index}
            className={`card ${tone} ${index === current ? "is-current" : ""}`}
          >
            <Tags>
              <Pill tone={tone}>{label}</Pill>
              <Pill>{words(rec.category)}</Pill>
            </Tags>
            <h4>{rec.title}</h4>
            <span className="hint">{rec.evidence}</span>
            {/* A suggested action is copyable only when it is a keel command. */}
            {String(rec.suggested_action).startsWith("keel ") ? (
              <Command text={rec.suggested_action} />
            ) : (
              <span className="hint">{rec.suggested_action}</span>
            )}
            {c.e.advise && <RecommendationEvidence c={c} rec={rec} />}
            {index !== current && (
              <button
                type="button"
                onClick={() => openTriage(c, priority, index)}
              >
                Show on console
              </button>
            )}
          </article>
        ))}
      </>
    ),
  );
}

// --- Console mode, decisions, CI ------------------------------------------------

const modes: Record<string, [string, string, string]> = {
  local_interactive: [
    "Interactive",
    "good",
    "This loopback console can run guarded actions. Each one needs a plan and an explicit confirm.",
  ],
  read_only: [
    "Read-only",
    "",
    "The console was started with --read-only, so every action is disabled.",
  ],
  tailnet_read_only: [
    "Tailnet Read-only",
    "",
    "This page arrived over the tailnet. Actions run only from the loopback console on the host itself.",
  ],
  token_required: [
    "Read-only",
    "",
    "This page has no session token. Open the console from its loopback address to run actions.",
  ],
};
export const modeView = (c: Console) =>
  modes[c.e.session?.mode] ?? modes.read_only;

export function openMode(c: Console) {
  c.open("Console mode", modeView(c)[0], (c) => (
    <>
      <p>{modeView(c)[2]}</p>
      {!c.e.session?.interactive && (
        <>
          <H3>Start an interactive console on the host</H3>
          <Command text="keel ui --config fleet.yaml" />
        </>
      )}
    </>
  ));
}

const sourceNames: Record<string, string> = {
  keel_method_proposal: "Method proposal",
  keel_account: "Account",
  keel_coordinator: "Coordinator",
  keel_job: "Job",
  coordinator_hold: "Hold",
  keel_loop: "Milestone",
  keel_mcp_proposal: "MCP proposal",
};
// Account decisions arrive as "label: auth_state"; show the state in words.
export const decisionTitle = (item: Api): string =>
  item.source === "keel_account"
    ? item.title.replace(/: ([a-z_]+)$/, (whole: string, state: string) =>
        authStates[state] ? `: ${authStates[state][0]}` : whole,
      )
    : item.title;
export const isActionableDecision = (item: Api): boolean =>
  item.severity === "urgent" || item.severity === "warning";
/** Factory-scoped decisions in queue order (priority, oldest, id). */
export const decisionItems = (c: Console): Api[] =>
  (c.e.decisions?.items ?? [])
    .filter((item: Api) => inFactory(c.e, c.factory, item))
    .sort(compareDecisions);
export const decisionGroups = (c: Console) =>
  grouped(decisionItems(c), (item) =>
    [item.severity, item.source, item.host, item.title, item.command_hint].join(
      "|",
    ),
  );
export const actionableDecisionGroups = (c: Console) =>
  decisionGroups(c).filter(isActionableDecision);
export const noticeDecisionGroups = (c: Console) =>
  decisionGroups(c).filter((group) => !isActionableDecision(group));

function decisionActionLabel(actionId: string): string {
  switch (actionId) {
    case "account.guided_auth":
      return "Guided sign-in";
    case "account.refresh_token":
      return "Refresh token";
    case "housekeep.safe_reclaim":
      return "Delete reclaimable files";
    case "inspect.clean":
      return "Clean findings";
    case "host.tune_resources":
      return "Tune thresholds";
    case "fleet.sync_preview":
      return "Check fleet drift";
    default:
      return actionLabels[actionId] ?? "Fix";
  }
}

export function openGuidedAuth(c: Console, item: Api) {
  const params = object(item.action_params);
  c.open("Guided Sign-In", decisionTitle(item), (current) => (
    <PlanBody
      key={`guided:${JSON.stringify(params)}:${Date.now()}`}
      c={current}
      id="account.guided_auth"
      params={params}
      fallbackCommand={item.command_hint}
      fallbackHost={String(params.host ?? item.host ?? "local")}
    />
  ));
}

// A hint that reads as a sentence is already a plain next step.
const isProse = (hint: string) => /^[A-Z][a-z]+ /.test(hint);
const NEXT_STEPS: [RegExp, (match: RegExpMatchArray) => string][] = [
  [
    /^keel method sync\b.*?--harness[ =]([\w-]+)/,
    (m) => `Update the ${harnessName(m[1])} instruction kit`,
  ],
  [/^keel method sync\b/, () => "Update the instruction kit"],
  [/^keel jobs logs\b/, () => "Read the job log"],
  [/^keel loop status\b/, () => "Check the milestone status"],
  [/^keel (?:fleet )?sync\b/, () => "Check fleet drift"],
  [/^keel (?:cleanup|housekeep)\b/, () => "Clean up reclaimable files"],
  [/^keel tracing\b/, () => "Check trace collection"],
  [/^keel doctor\b/, () => "Run the machine checks"],
  [/^keel (?:inspect|status)\b/, () => "Check this machine"],
  // Quota adapters share these flags, whatever the configured command is.
  [
    /^(?:[A-Z_]+=\S+ )?(?:keel accounts\b|\S+ (?:--allow-keychain-prompt|--provider [\w-]+ --json)(?: |$))/,
    () => "Refresh provider quota",
  ],
  [
    /^(claude|codex|agy|kiro-cli|gemini)\b.*\b(?:login|auth)\b/,
    (m) => `Sign in to ${harnessName(m[1])} again`,
  ],
  [/\b(?:login|auth)\b/, () => "Sign in again"],
];

/**
 * The plain-language next step for a decision without a guarded action. The
 * raw command, when there is one, stays behind a "Show command" disclosure.
 */
export function decisionNextStep(item: Api): {
  step: string;
  command: string | null;
} {
  const hint = typeof item.command_hint === "string" ? item.command_hint : "";
  if (hint && isProse(hint)) return { step: cleanProse(hint), command: null };
  const command = hint.trim() || null;
  if (command)
    for (const [pattern, phrase] of NEXT_STEPS) {
      const match = command.match(pattern);
      if (match) return { step: phrase(match), command };
    }
  const host =
    typeof item.host === "string" && item.host && item.host !== "local"
      ? ` on ${item.host}`
      : "";
  return {
    step: command
      ? `Run the suggested command${host}`
      : item.source === "keel_job"
        ? "Open the job to see what it needs"
        : "Review this item",
    command,
  };
}

// A known CLI, or any other program called with a long flag.
const COMMAND =
  /^(?:(?:keel|claude|codex|agy|kiro-cli|gemini|gh|git)\b|(?:[A-Z_]+=\S+ )?[a-z][\w.-]* (?:\S+ )*--[a-z])/;
const sentenceCase = (text: string) =>
  text.charAt(0).toUpperCase() + text.slice(1);

/**
 * A decision's explanation in plain language. Backticked commands are moved
 * out of the prose so they appear only behind the "Show command" disclosure.
 */
export function decisionWhy(why: unknown): {
  text: string;
  commands: string[];
} {
  const commands: string[] = [];
  const text = String(why ?? "")
    .replace(
      /\b(run|use|try)\s+`([^`]+)`/gi,
      (whole, verb: string, command: string) => {
        if (!COMMAND.test(command.trim())) return whole;
        commands.push(command.trim());
        const step = NEXT_STEPS.find(([pattern]) =>
          pattern.test(command.trim()),
        );
        const phrase = step
          ? step[1](command.trim().match(step[0])!)
          : "Run the suggested command";
        // Keep the sentence's case: mid-sentence verbs stay lowercase.
        return verb[0] === verb[0].toLowerCase()
          ? phrase.charAt(0).toLowerCase() + phrase.slice(1)
          : phrase;
      },
    )
    .replace(/`([^`]+)`/g, (whole, command: string) => {
      if (!COMMAND.test(command.trim())) return whole;
      commands.push(command.trim());
      return "the suggested command";
    });
  return { text: sentenceCase(cleanProse(text)), commands };
}

/** A stable React key for a decision, so cards never inherit another's state. */
function decisionKeys(items: Api[], prefix: string): string[] {
  const seen = new Map<string, number>();
  return items.map((item) => {
    const base = `${prefix}:${String(
      item.id ?? `${item.source}|${item.host}|${item.title}`,
    )}`;
    const count = seen.get(base) ?? 0;
    seen.set(base, count + 1);
    return count ? `${base}#${count}` : base;
  });
}

export { decisionPriority };

/**
 * One answer to a decision. An action runs through Plan → Confirm; a reply
 * goes to the worker through the nudge sender.
 */
export interface DecisionOption {
  id: string;
  label: string;
  detail?: string;
  recommended?: boolean;
  kind: "action" | "reply";
  run: () => void;
}

/** The proposal behind an MCP decision, if any. */
function proposalOf(item: Api): string {
  const params = object(item.action_params);
  return String(
    params.proposal_id ??
      (typeof item.id === "string" && item.id.startsWith("mcp_proposal:")
        ? item.id.slice("mcp_proposal:".length)
        : ""),
  );
}

/**
 * The choices a decision offers. Structured `options` from the API win; a
 * proposal offers Approve (recommended) or Dismiss. Action options plan a
 * guarded action, so nothing runs before an explicit confirm. Reply options
 * appear only when `reply` can deliver them to the worker.
 */
export function decisionOptions(
  c: Console,
  item: Api,
  reply?: (text: string, optionId: string) => void,
): DecisionOption[] {
  const structured = contractOptions(item, Boolean(reply)).map(
    (option): DecisionOption => ({
      id: option.id,
      label: option.label,
      detail: option.detail,
      recommended: option.recommended,
      kind: option.kind,
      run:
        option.kind === "reply"
          ? () => reply?.(option.replyText ?? "", option.id)
          : () => c.plan(String(option.actionId), option.actionParams),
    }),
  );
  if (structured.length || item.evidence?.complete === false) return structured;
  const proposal = proposalOf(item);
  if (item.action_id === "mcp.proposal_decide" && proposal)
    return [
      {
        id: "approve",
        kind: "action",
        label: "Approve",
        detail: "Record approval. Apply the change separately.",
        recommended: true,
        run: () =>
          c.plan("mcp.proposal_decide", {
            proposal_id: proposal,
            approve: true,
          }),
      },
      {
        id: "dismiss",
        kind: "action",
        label: "Dismiss",
        detail: "Close the proposal without changing anything",
        run: () =>
          c.plan("mcp.proposal_decide", {
            proposal_id: proposal,
            approve: false,
          }),
      },
    ];
  return [];
}

function openDecisionDetails(c: Console, item: Api) {
  c.open("Decision", cleanProse(decisionTitle(item)), () => {
    const why = decisionWhy(item.why);
    const next = decisionNextStep(item);
    const commands = [
      ...(next.command ? [next.command] : []),
      ...why.commands.filter((command) => !next.command?.startsWith(command)),
    ];
    const refs: string[] = Array.isArray(item.evidence_refs)
      ? item.evidence_refs.map(String)
      : [];
    return (
      <>
        <p>{decisionContext(item) ?? why.text}</p>
        <Values
          rows={[
            ["Priority", priorityWord(item)[0]],
            ["About", item.about],
            ["Source", sourceNames[item.source] ?? item.source],
            ["Host", item.host],
            ["Project", item.project],
            ["Target", object(item.action_params).host as string],
            ["Repeats", item.count > 1 ? `×${item.count}` : null],
            ["Next step", next.step],
          ]}
        />
        {refs.length > 0 && <Bullets items={refs} className="paths" />}
        {commands.length > 0 && <CommandDisclosure commands={commands} />}
        {item.source === "keel_job" && (
          <button
            type="button"
            onClick={() => openJob(c, String(item.id).slice(4))}
          >
            Open job
          </button>
        )}
      </>
    );
  });
}

/**
 * Shown wherever retained decisions are drawn after a failed refresh, so the
 * paused controls on each card are explained once, in plain words.
 */
export function DecisionsStaleNotice({ c }: { c: Console }) {
  if (!c.decisionsStale) return null;
  return (
    <div role="status">
      <Banner
        tone="warn"
        title="These decisions may be out of date"
        icon="alert"
      >
        The latest refresh failed, so this is the last list that loaded. Actions
        are paused until a refresh succeeds.
      </Banner>
    </div>
  );
}

/**
 * A flat, structured decision card (P2-2): a priority pill and a quiet
 * source, the question, one context line, option rows when there is a
 * choice, then one primary action with quiet Later and Details. A/B/C pick an
 * option and Enter runs the primary action while focus is inside the card.
 */
export function DecisionCard({
  c,
  item,
  compact = false,
  events,
}: {
  c: Console;
  item: Api;
  /** The Worker Dock's tighter form. */
  compact?: boolean;
  /** The worker's activity feed, so a reply can be confirmed by its echo. */
  events?: Row[];
}) {
  const [label, tone] = priorityWord(item);
  // A decision retained after a failed refresh is display-only.
  const paused = Boolean(c.decisionsStale);
  const actionId =
    typeof item.action_id === "string" && item.action_id
      ? item.action_id
      : null;
  const actionParams = object(item.action_params);
  const targetHost = String(actionParams.host ?? item.host ?? "");
  const verbIcon = actionIcon(actionId);
  const brand =
    [
      actionParams.provider,
      actionParams.agent,
      item.harness,
      String(item.title ?? "").split(/[\s:]/)[0],
    ]
      .find(hasBrandMark)
      ?.toLowerCase() ?? null;
  // The page's source and machine marks, shown on quiet text, not pills.
  const iconFor = useContext(PillIcons);
  const decisionId = String(
    item.id ?? `${item.source}|${item.host}|${item.title}`,
  );
  // Replies and free text reach the worker only through the nudge sender,
  // and only when the server can deliver to that worker's host.
  const target = replyTarget(item);
  const replyReady = Boolean(
    target && canNudge(c.e?.session, { host: target.host }),
  );
  const sender = useNudgeSender(
    target?.key ?? "",
    deliveryMode(target && c.e ? connectionMode(c.e, target.host) : null),
    events,
  );
  const phase = sender.delivery.phase;
  const answer = useDecisionAnswer(decisionId);
  // True when this card sent the latest answer and owns its receipt.
  const [answering, setAnswering] = useState(false);
  useEffect(() => {
    if (answering) updateAnswerDelivery(decisionId, phase);
  }, [answering, decisionId, phase]);
  const reply = replyReady
    ? (text: string, optionId?: string) => {
        sender.submit(text);
        setAnswering(true);
        recordAnswer({
          decision_id: decisionId,
          ...(optionId ? { selected_option_id: optionId } : {}),
          text,
          answered_utc: new Date().toISOString(),
          delivery: "sending",
        });
      }
    : undefined;
  const options = decisionOptions(c, item, reply);
  const freeText = item.allow_free_text === true && replyReady;
  const [draft, setDraft] = useState("");
  const [draftError, setDraftError] = useState("");
  const draftErrorId = useId();
  const initial = Math.max(
    0,
    options.findIndex((option) => option.recommended),
  );
  const [choice, setChoice] = useState(initial);
  const [later, setLater] = useState(false);
  // A different decision or option set starts fresh: no carried-over answer
  // and not folded away.
  const identity = [
    item.id ?? "",
    item.title ?? "",
    options.map((option) => option.id).join("\u0000"),
  ].join("|");
  const [shownFor, setShownFor] = useState(identity);
  if (shownFor !== identity) {
    setShownFor(identity);
    setChoice(initial);
    setLater(false);
    setDraft("");
    setDraftError("");
    setAnswering(false);
  }
  const picked = options[Math.min(choice, options.length - 1)];
  const next = decisionNextStep(item);
  const why = decisionWhy(item.why);
  const context = decisionContext(item) ?? why.text;
  const recommended = recommendationText(item, options);
  const commands = [
    ...(next.command ? [next.command] : []),
    ...why.commands.filter((command) => !next.command?.startsWith(command)),
  ];
  const source = [
    sourceNames[item.source] ?? item.source,
    item.host,
    item.project,
    targetHost && targetHost !== "local" ? `Target · ${targetHost}` : null,
    item.count > 1 ? `×${item.count}` : null,
  ].filter((part): part is string => Boolean(part));
  const title = cleanProse(decisionTitle(item));
  const primary: {
    label: string;
    icon?: DomainIconName;
    run: () => void;
  } | null = picked
    ? {
        // A reply is an answer typed to the worker; an action opens a plan.
        label: picked.kind === "reply" ? "Send answer" : picked.label,
        run: picked.run,
      }
    : actionId === "account.guided_auth"
      ? {
          label: "Guided Sign-In",
          icon: verbIcon ?? undefined,
          run: () => openGuidedAuth(c, item),
        }
      : actionId
        ? {
            label: decisionActionLabel(actionId),
            icon: verbIcon ?? undefined,
            run: () => c.plan(actionId, actionParams),
          }
        : null;
  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const target = event.target as HTMLElement;
    if (
      event.nativeEvent.isComposing ||
      isTyping(target) ||
      target.closest("summary")
    )
      return;
    if (event.key.toLowerCase() === "l" && target.closest(".worker-detail")) {
      event.preventDefault();
      event.currentTarget.focus();
      setLater(true);
      return;
    }
    const index = OPTION_KEYS.indexOf(event.key.toUpperCase());
    if (index >= 0 && index < options.length) {
      event.preventDefault();
      setChoice(index);
      event.currentTarget
        .querySelectorAll<HTMLElement>("[role=radio]")
        [index]?.focus();
      return;
    }
    if (event.key !== "Enter" || event.repeat || !primary || paused) return;
    // Buttons other than option rows keep their own Enter.
    const button = target.closest("button");
    if (button && !button.matches("[role=radio]")) return;
    event.preventDefault();
    primary.run();
  };
  if (later)
    return (
      <article
        className={`card decision-card is-later ${tone}`}
        aria-label={`${title}, later`}
        tabIndex={-1}
      >
        <p className="decision-later">
          <Pill tone={tone}>{label}</Pill>
          <span className="decision-later-title">{title}</span>
          <span className="hint">Still in the queue</span>
          <button type="button" onClick={() => setLater(false)}>
            Show
          </button>
        </p>
      </article>
    );
  return (
    <article
      className={`card decision-card ${tone}${compact ? " is-compact" : ""}`}
      aria-label={title}
      tabIndex={primary ? 0 : -1}
      onKeyDown={onKeyDown}
    >
      <div className="decision-top">
        <Pill tone={tone}>{label}</Pill>
        {source.length > 0 && (
          <span className="decision-source">
            {source.map((part, index) => (
              <span key={`${index}:${part}`} className="decision-source-part">
                {iconFor(String(part))}
                {part}
              </span>
            ))}
          </span>
        )}
      </div>
      <h4 className="decision-q">
        {brand && <BrandMark id={brand} size={14} className="inline-icon" />}
        {title}
      </h4>
      {context && <p className="decision-context">{context}</p>}
      {recommended && (
        <p className="decision-recommendation">Recommended: {recommended}</p>
      )}
      {options.length > 0 && (
        <div
          className="decision-options"
          role="radiogroup"
          aria-label={`Answer: ${title}`}
        >
          {options.map((option, index) => {
            const checked = index === choice;
            return (
              <button
                key={option.id}
                type="button"
                role="radio"
                aria-checked={checked}
                aria-keyshortcuts={OPTION_KEYS[index]}
                tabIndex={checked ? 0 : -1}
                className={`decision-option${checked ? " is-checked" : ""}`}
                onClick={() => setChoice(index)}
                onKeyDown={(event) => {
                  const step =
                    event.key === "ArrowDown" || event.key === "ArrowRight"
                      ? 1
                      : event.key === "ArrowUp" || event.key === "ArrowLeft"
                        ? -1
                        : 0;
                  if (!step) return;
                  event.preventDefault();
                  const to = (index + step + options.length) % options.length;
                  setChoice(to);
                  const rows =
                    event.currentTarget.parentElement?.querySelectorAll<HTMLElement>(
                      "[role=radio]",
                    );
                  rows?.[to]?.focus();
                }}
              >
                <span className="decision-radio" aria-hidden="true" />
                <span className="decision-option-text">
                  <span className="decision-option-label">
                    {option.label}
                    {option.recommended && (
                      <span className="decision-recommended">Recommended</span>
                    )}
                  </span>
                  {option.detail && !compact && (
                    <span className="decision-option-detail">
                      {option.detail}
                    </span>
                  )}
                </span>
                <kbd className="decision-key-hint" aria-hidden="true">
                  {OPTION_KEYS[index]}
                </kbd>
              </button>
            );
          })}
        </div>
      )}
      {freeText && (
        <form
          className="decision-answer"
          aria-label={`Answer or details: ${title}`}
          onSubmit={(event) => {
            event.preventDefault();
            if (paused) return;
            const checked = checkAnswer(draft);
            if (checked.error !== undefined) {
              setDraftError(checked.error);
              return;
            }
            setDraftError("");
            reply?.(checked.text);
          }}
        >
          <input
            type="text"
            aria-label="Answer or details"
            placeholder="Answer or details…"
            value={draft}
            aria-invalid={draftError ? true : undefined}
            aria-describedby={draftError ? draftErrorId : undefined}
            onChange={(event) => {
              setDraft(event.target.value);
              setDraftError("");
              // Retry must never resend text other than what is shown.
              if (phase === "failed" || phase === "unknown")
                sender.delivery.reset();
            }}
          />
          <button
            type="submit"
            disabled={paused || phase === "sending" || phase === "slow"}
          >
            Send
          </button>
          {draftError && (
            <span id={draftErrorId} className="decision-answer-error">
              {draftError}
            </span>
          )}
        </form>
      )}
      {answering ? (
        <DeliveryReceipt
          delivery={sender.delivery}
          failedText={
            phase === "failed" || phase === "unknown"
              ? sender.sentText()
              : undefined
          }
        />
      ) : (
        answer?.delivery &&
        DELIVERY_WORDS[answer.delivery] && (
          <p className="decision-answered hint" role="status">
            Answered · {DELIVERY_WORDS[answer.delivery]}
          </p>
        )
      )}
      {!primary && (
        <p className="decision-next">
          <span className="decision-next-label">Next step</span>
          {next.step}
        </p>
      )}
      {!actionId && commands.length > 0 && (
        <CommandDisclosure commands={commands} />
      )}
      <div className="decision-actions">
        {primary && (
          <button
            type="button"
            className="primary"
            aria-keyshortcuts="Enter"
            disabled={
              paused ||
              (picked?.kind === "reply" &&
                (phase === "sending" || phase === "slow"))
            }
            title={
              paused ? "Paused until decisions refresh successfully" : undefined
            }
            onClick={primary.run}
          >
            {primary.icon ? (
              <DomainIcon name={primary.icon} />
            ) : picked ? null : (
              <DomainIcon name="check" />
            )}
            {primary.label}
          </button>
        )}
        <button
          type="button"
          className="quiet"
          title="Fold this card away; it stays in the queue"
          onClick={() => setLater(true)}
        >
          Later
        </button>
        <button
          type="button"
          className="quiet"
          onClick={() => openDecisionDetails(c, item)}
        >
          Details
        </button>
        {item.source === "keel_job" && (
          <button
            type="button"
            className="quiet"
            onClick={() => openJob(c, String(item.id).slice(4))}
          >
            Open job
          </button>
        )}
      </div>
      {actionId && commands.length > 0 && !compact && (
        <CommandDisclosure commands={commands} />
      )}
    </article>
  );
}

/** An MCP proposal outside the decision feed, shown with the same card. */
function McpProposalCard({ c, proposal }: { c: Console; proposal: Api }) {
  const proposalId = String(proposal.proposal_id ?? "");
  const isMethod = proposal.tool === "keel_propose_method_update";
  const title = String(
    proposal.title ??
      (proposal.target
        ? `${words(String(proposal.kind ?? "method_update"))} · ${proposal.target}`
        : "MCP proposal awaiting review"),
  );
  const summary = String(
    proposal.rationale ??
      proposal.summary ??
      "Pending MCP proposal awaiting operator approval.",
  );
  const hint = String(proposal.action_hint ?? "");
  return (
    <DecisionCard
      c={c}
      item={{
        id: `mcp_proposal:${proposalId}`,
        source: isMethod ? "keel_method_proposal" : "keel_mcp_proposal",
        severity: "warning",
        host: proposal.host,
        project: proposal.project,
        title,
        why: hint && isProse(hint) ? `${summary} ${hint}` : summary,
        command_hint: hint && !isProse(hint) ? hint : undefined,
        action_id: "mcp.proposal_decide",
        action_params: { proposal_id: proposalId },
        evidence_refs: proposal.evidence_refs,
      }}
    />
  );
}

/** Branch prefixes Keel's milestone loops give their workers. */
const MILESTONE_BRANCHES = ["keel/milestone/", "keel/build/"];

/**
 * The milestone ids a worker belongs to: its CLI lease, a Keel milestone
 * branch (`keel/milestone/<id>`), or the loop record whose branch it runs on.
 */
function workerMilestones(
  branch: string | undefined,
  milestone: string | undefined,
  loops: Api[],
): Set<string> {
  const ids = new Set<string>();
  if (milestone) ids.add(milestone);
  if (!branch) return ids;
  for (const prefix of MILESTONE_BRANCHES)
    if (branch.startsWith(prefix) && branch.length > prefix.length)
      ids.add(branch.slice(prefix.length));
  for (const loop of loops)
    if (loop?.branch === branch && loop.milestone_id)
      ids.add(String(loop.milestone_id));
  return ids;
}

/**
 * The open decision that belongs to one worker, if the queue names it. Matches
 * the decision feed's real shapes: a top-level `worker_id` (or `worker_key`),
 * an action's worker params, a `worker:<key>` id, or a milestone loop
 * (`loop:<milestone>` or a `milestone` field) resolved through loop records.
 */
export function workerDecision(
  items: Api[],
  worker: { host: string; pid: number; id?: string; branch?: string },
  milestone?: string,
  loops: Api[] = [],
): Api | null {
  const key = worker.id ?? `${worker.host}:${worker.pid}`;
  const referenced = items.find((item) => {
    const ref = item?.worker_ref;
    if (!ref || typeof ref !== "object") return false;
    if (ref.host !== undefined && String(ref.host) !== worker.host)
      return false;
    return (
      String(ref.worker_id) === key ||
      (ref.host !== undefined && String(ref.worker_id) === String(worker.pid))
    );
  });
  if (referenced) return referenced;
  const milestones = workerMilestones(worker.branch, milestone, loops);
  return (
    items.find((item) => {
      const params = object(item.action_params);
      const pid = params.pid ?? item.pid;
      const host = params.host ?? item.host;
      return (
        item.id === `worker:${key}` ||
        item.worker_id === key ||
        item.worker_key === key ||
        params.worker_key === key ||
        params.worker_id === key ||
        (pid !== undefined &&
          Number(pid) === worker.pid &&
          String(host) === worker.host) ||
        [...milestones].some(
          (id) =>
            item.id === `loop:${id}` ||
            (typeof item.milestone === "string" && item.milestone === id),
        )
      );
    }) ?? null
  );
}

/** The decision queue, shared by the Decisions workspace and its drawer. */
export function DecisionQueue({ c }: { c: Console }) {
  if (!c.e.decisions)
    return <span className="hint">Decisions loading or unavailable.</span>;
  const actionable = actionableDecisionGroups(c);
  const notices = noticeDecisionGroups(c);
  const extraMcp = extraDecisionMcpProposals(
    c.e.decisions,
    decisionItems(c),
  ).filter((item) => !c.factory || inFactory(c.e, c.factory, item));
  if (!actionable.length && !notices.length && !extraMcp.length)
    return (
      <>
        <span className="hint">
          {c.factory
            ? "No factory-scoped decisions. Select All Factories."
            : "Nothing waiting on you."}
        </span>
        {!c.factory && <Command text="keel decisions --json" />}
      </>
    );
  const actionKeys = decisionKeys(actionable, "act");
  const noticeKeys = decisionKeys(notices, "notice");
  return (
    <>
      <DecisionsStaleNotice c={c} />
      {actionable.length > 0 ? (
        actionable.map((item, index) => (
          <DecisionCard key={actionKeys[index]} c={c} item={item} />
        ))
      ) : extraMcp.length === 0 ? (
        <span className="hint">Nothing actionable waiting.</span>
      ) : null}
      {extraMcp.length > 0 && (
        <>
          <H3>Pending MCP proposals</H3>
          {extraMcp.map((proposal) => (
            <McpProposalCard
              key={String(proposal.proposal_id)}
              c={c}
              proposal={proposal}
            />
          ))}
        </>
      )}
      {notices.length > 0 && (
        <>
          <H3>Coverage &amp; status notices</H3>
          {notices.map((item, index) => (
            <DecisionCard key={noticeKeys[index]} c={c} item={item} />
          ))}
        </>
      )}
    </>
  );
}

export function openWaiting(c: Console) {
  const items = decisionItems(c);
  const count = (severity: string) =>
    items.filter((item) => item.severity === severity).length;
  const extraMcp = extraDecisionMcpProposals(c.e.decisions, items).filter(
    (item) => !c.factory || inFactory(c.e, c.factory, item),
  ).length;
  const title = c.e.decisions
    ? `${count("urgent")} urgent · ${plural(count("warning") + extraMcp, "warning")}`
    : "Decision queue";
  c.open("Waiting on you", title, (c) => <DecisionQueue c={c} />);
}

export const ciStates: Record<string, [string, string]> = {
  green: ["Green", "good"],
  amber: ["Amber", "warn"],
  red: ["Red", "bad"],
};
const runTones: Record<string, string> = {
  success: "good",
  failure: "bad",
  timed_out: "bad",
  cancelled: "warn",
};

export function openCi(c: Console) {
  c.open("CI", "Allowance & preemption", (c) => {
    const ci = c.e.ci;
    const check = <Command text="keel ci status --config fleet.yaml" />;
    if (!ci || !ci.probe_source)
      return (
        <>
          <Hint>CI status unavailable.</Hint>
          {check}
        </>
      );
    const [label, tone] = ciStates[ci.status] ?? ["Unavailable", ""];
    const allowance =
      ci.used_minutes != null
        ? `${ci.used_minutes} / ${ci.included_minutes}`
        : ci.probe_source === "workflow_runs"
          ? "Billing scope unavailable — using workflow runs"
          : "Billing scope unavailable";
    const runs: Api[] = ci.recent_runs ?? [];
    return (
      <>
        <Tags>
          <Pill tone={tone}>CI {label.toUpperCase()}</Pill>
          {ci.preemption_active ? (
            <Pill tone="bad">Preemption active</Pill>
          ) : ci.skip_ci_recommended ? (
            <Pill tone="warn">Skip-CI recommended</Pill>
          ) : null}
          <Pill>Probe source · {words(ci.probe_source)}</Pill>
        </Tags>
        {ci.used_minutes != null && ci.included_minutes > 0 && (
          <GaugeRow
            label="Allowance used"
            value={`${ci.used_minutes} / ${ci.included_minutes} min`}
            gauge={{
              ratio: ci.used_minutes / ci.included_minutes,
              tone: tone === "good" ? "" : tone,
            }}
          />
        )}
        <Values
          rows={[
            ["Used / Included minutes", allowance],
            [
              "Percent used",
              ci.percent_used == null ? "–" : `${ci.percent_used}%`,
            ],
            [
              "Recent failures",
              ["config_only", "unavailable"].includes(ci.probe_source)
                ? "–"
                : ci.recent_failures,
            ],
            ["Local verify host", ci.local_verify_host ?? "–"],
          ]}
        />
        <p>{ci.recommended_action}</p>
        {ci.note && <span className="hint">{ci.note}</span>}
        {runs.length > 0 && <H3>Recent workflow runs</H3>}
        {runs.map((run, index) => (
          <ListRow
            key={index}
            title={run.name}
            sub={`${run.repo} · ${run.branch}`}
          >
            <Pill tone={runTones[run.conclusion] ?? ""}>
              {words(run.conclusion || "pending")}
            </Pill>
          </ListRow>
        ))}
        {check}
      </>
    );
  });
}

// --- Sessions -------------------------------------------------------------------

/** Bounded, redacted turns of one session. */
export function SessionTurns({ id, mark }: { id: string; mark?: number }) {
  const [from, setFrom] = useState(Math.max(0, (mark ?? 0) - 2));
  const [result, setResult] = useState<Api | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    setResult(null);
    setFailed(false);
    const colon = id.indexOf(":");
    const encodedId =
      colon > 0
        ? `${encodeURIComponent(id.slice(0, colon))}:${encodeURIComponent(id.slice(colon + 1))}`
        : encodeURIComponent(id);
    getJson(`/api/sessions/${encodedId}?from=${from}&to=${from + 40}`, {
      signal: controller.signal,
    })
      .then(setResult)
      .catch(() => !controller.signal.aborted && setFailed(true));
    return () => controller.abort();
  }, [id, from]);
  if (failed)
    return (
      <Banner tone="warn" title="Session unavailable">
        The transcript could not be read.
      </Banner>
    );
  if (!result) return <span className="hint">Loading redacted turns…</span>;
  const turns: Api[] = result.turns ?? [];
  return (
    <>
      <Tags>
        <Pill tone="good">[REDACTED]</Pill>
        <Pill>
          Turns {result.from}–{result.to} of {result.total_turns}
        </Pill>
        {result.truncated && <Pill tone="warn">Byte cap reached</Pill>}
      </Tags>
      {turns.map((turn) => (
        <article
          key={turn.index}
          className={`turn ${turn.role === "user" ? "user" : ""} ${turn.index === mark ? "is-current" : ""}`}
        >
          <span className="eyebrow">
            {turn.index} · {turn.role}
            {turn.timestamp_utc ? ` · ${stamp(turn.timestamp_utc)}` : ""}
          </span>
          <pre>{short(String(turn.text ?? ""), 1600)}</pre>
        </article>
      ))}
      <Tags>
        {result.from > 0 && (
          <button
            type="button"
            onClick={() => setFrom(Math.max(0, result.from - 40))}
          >
            Earlier turns
          </button>
        )}
        {result.to < result.total_turns && (
          <button type="button" onClick={() => setFrom(result.to)}>
            Later turns
          </button>
        )}
      </Tags>
      <Command text={`keel sessions read ${id} --from ${result.from}`} />
    </>
  );
}

export function openSession(c: Console, id: string, mark?: number) {
  c.open("L2 session · redacted turns", id, () => (
    <SessionTurns id={id} mark={mark} />
  ));
}

// --- Guarded actions, jobs and receipts -------------------------------------------

export type ActionTier = "immediate" | "preview" | "confirm";

export const actionLabels: Record<string, string> = {
  "fleet.init": "Create fleet config",
  "catalog.init": "Create catalog entry",
  "tracing.auth_init": "Set up trace sign-in",
  "fleet.sync": "Sync fleet",
  "fleet.sync_preview": "Check fleet drift",
  "fleet.deploy_self": "Deploy Keel",
  "fleet.deploy_self_release": "Deploy Keel release",
  "host.onboard": "Add machine",
  "housekeep.safe_reclaim": "Delete reclaimable files",
  "host.tune_resources": "Save pressure thresholds",
  "account.refresh_token": "Refresh token",
  "account.guided_auth": "Guided sign-in",
  "setup.tracing": "Save tracing setup",
  "setup.schedules": "Save schedule setup",
  "setup.method_root": "Save Method paths",
  "backpass.run": "Run Retro analysis",
  "retro.run": "Run Retro analysis",
  "retro.pin_trace": "Pin trace to eval",
  "tracing.canary": "Send test trace",
  "component.check_pins": "Check component pins",
  "inspect.clean_preview": "Preview managed cleanup",
  "inspect.clean": "Clean findings",
  "backpass.dataset": "Export eval dataset",
  "retro.dataset": "Export eval dataset",
  "project.evaluate": "Run semantic audit",
  "job.dispatch": "Start worker",
  "setup.method_pack": "Save Method pack",
  "security.scan": "Run security scan",
  "security.watchdog": "Update watchdog",
  "security.bootstrap": "Check prerequisites",
  "experiment.run": "Run paired experiment",
  "experiment.propose": "Propose skill update",
  "mcp.proposal_decide": "Review MCP proposal",
  "host.live_updates_enable": "Enable live updates",
  "host.live_updates_remove": "Remove live updates helper",
};

const actionTiers: Record<string, ActionTier> = {
  "fleet.init": "preview",
  "catalog.init": "preview",
  "tracing.auth_init": "preview",
  "fleet.sync": "confirm",
  "fleet.sync_preview": "immediate",
  "fleet.deploy_self": "confirm",
  "fleet.deploy_self_release": "confirm",
  "host.onboard": "confirm",
  "housekeep.safe_reclaim": "confirm",
  "host.tune_resources": "confirm",
  "account.refresh_token": "preview",
  "account.guided_auth": "immediate",
  "setup.tracing": "preview",
  "setup.schedules": "preview",
  "setup.method_root": "preview",
  "setup.method_pack": "preview",
  "retro.pin_trace": "preview",
  "retro.run": "preview",
  "retro.dataset": "preview",
  "backpass.run": "preview",
  "backpass.dataset": "preview",
  "tracing.canary": "preview",
  "security.scan": "immediate",
  "security.bootstrap": "preview",
  "security.watchdog": "preview",
  "component.check_pins": "immediate",
  "inspect.clean_preview": "immediate",
  "inspect.clean": "confirm",
  "project.evaluate": "confirm",
  "job.dispatch": "confirm",
  "experiment.run": "confirm",
  "experiment.propose": "preview",
  "mcp.proposal_decide": "preview",
  "host.live_updates_enable": "confirm",
  "host.live_updates_remove": "confirm",
};

export function actionTier(id: string, plan?: Api | null): ActionTier {
  const fromPlan = plan?.tier;
  if (
    fromPlan === "immediate" ||
    fromPlan === "preview" ||
    fromPlan === "confirm"
  ) {
    return fromPlan;
  }
  return actionTiers[id] ?? "confirm";
}

export function actionConfirmLabel(
  id: string,
  params: Row,
  plan?: Api | null,
): string {
  if (
    id === "job.dispatch" &&
    typeof params.agent === "string" &&
    params.agent
  ) {
    return `Start ${harnessName(params.agent)}`;
  }
  if (id === "security.watchdog" && typeof params.enable === "boolean") {
    return params.enable ? "Turn on watchdog" : "Turn off watchdog";
  }
  if (id === "mcp.proposal_decide" && typeof params.approve === "boolean") {
    return params.approve ? "Approve proposal" : "Dismiss proposal";
  }
  if (id === "experiment.propose" && typeof params.decision === "string") {
    return params.decision === "retire"
      ? "Propose retirement"
      : params.decision === "keep"
        ? "Propose keep"
        : "Propose skill update";
  }
  if (id === "account.guided_auth") {
    return "Record guided check";
  }
  if (typeof plan?.confirm_label === "string" && plan.confirm_label) {
    return plan.confirm_label;
  }
  return actionLabels[id] ?? "Run action";
}

function actionEyebrow(tier: ActionTier): string {
  if (tier === "immediate") return "Check";
  if (tier === "preview") return "Review change";
  return "Review before running";
}

function actionImpactHeading(id: string, tier: ActionTier): string {
  if (id === "fleet.init" || id === "catalog.init") return "What this creates";
  if (tier === "immediate") return "What this checks";
  if (tier === "preview") return "What this changes";
  return "What this can touch";
}

const previewList = (value: unknown): Api[] =>
  Array.isArray(value) ? value : [];

/**
 * Structured sections of a plan preview, drawn before Confirm. Each block
 * appears only when the server sent its fields; unknown fields are ignored.
 */
export function PlanPreviewDetails({ preview }: { preview: Api }) {
  if (!preview || typeof preview !== "object") return null;
  const posture = preview.posture;
  const findings = previewList(preview.findings);
  const recipe = preview.recipe ?? {};
  const prerequisites = previewList(
    preview.prerequisites ?? recipe.requires,
  ).map(String);
  const missing = previewList(
    preview.missing_prerequisites ?? recipe.missing_prerequisites,
  ).map(String);
  const commands = previewList(preview.commands).map(String);
  const sensors = previewList(preview.sensors);
  const units = previewList(preview.units);
  const schedules = previewList(preview.schedule_previews);
  const categories = previewList(preview.categories);
  const warnings = previewList(preview.warnings).map(String);
  return (
    <>
      {warnings.length > 0 && (
        <Banner tone="warn" title="Warnings">
          <Bullets items={warnings} />
        </Banner>
      )}
      {posture && typeof posture === "object" && (
        <>
          <H3>Posture</H3>
          <Values
            rows={[
              ["Grade", String(posture.grade ?? "unknown")],
              ["Open findings", String(posture.open_findings ?? 0)],
              ["Hostnames leaked", String(posture.hostnames_leaked ?? 0)],
              ["Paths leaked", String(posture.paths_leaked ?? 0)],
              ["Secrets leaked", String(posture.secrets_leaked ?? 0)],
            ]}
          />
        </>
      )}
      {(posture || Array.isArray(preview.findings)) && (
        <>
          <H3>Findings · {findings.length}</H3>
          {findings.length ? (
            <ul className="plan-findings">
              {findings.slice(0, 50).map((f, index) => (
                <li key={String(f.id ?? index)}>
                  <Pill>{String(f.severity ?? "info")}</Pill>{" "}
                  {String(f.title ?? f.category ?? "Finding")}
                  {f.target && <span className="mono"> · {f.target}</span>}
                </li>
              ))}
            </ul>
          ) : (
            <Hint>No findings.</Hint>
          )}
        </>
      )}
      {(prerequisites.length > 0 || commands.length > 0) && (
        <>
          <H3>Prerequisites checked</H3>
          {prerequisites.length > 0 && (
            <Tags>
              {prerequisites.map((group) => (
                <Pill key={group} tone={missing.includes(group) ? "warn" : ""}>
                  {group.split("|").join(" or ")}
                  {missing.includes(group) ? " · missing" : ""}
                </Pill>
              ))}
            </Tags>
          )}
          {commands.map((command) => (
            <Command key={command} text={command} />
          ))}
          <Hint>
            Verification only: these commands check PATH and install nothing.
          </Hint>
        </>
      )}
      {sensors.length > 0 && !posture && (
        <>
          <H3>Sensors</H3>
          <Bullets
            items={sensors.map((s) => String(s.label ?? s.id ?? "sensor"))}
          />
        </>
      )}
      {(units.length > 0 || preview.unit_content) && (
        <>
          <H3>
            Watchdog units
            {preview.platform ? ` · ${String(preview.platform)}` : ""}
          </H3>
          {preview.activation && <Hint>{String(preview.activation)}</Hint>}
          {preview.unit_content && (
            <pre className="log">{String(preview.unit_content)}</pre>
          )}
          {units.map((unit, index) => (
            <details key={String(unit.path ?? index)}>
              <summary className="mono">
                {String(unit.path ?? `unit ${index + 1}`)}
                {unit.move_to ? ` → ${String(unit.move_to)}` : ""}
              </summary>
              <pre className="log">{String(unit.content ?? "")}</pre>
            </details>
          ))}
        </>
      )}
      {schedules.length > 0 && (
        <>
          <H3>Schedule units · {schedules.length}</H3>
          {schedules.map((sp, index) => (
            <details key={String(sp.id ?? index)}>
              <summary>
                {String(sp.id ?? "schedule")} · {String(sp.host ?? "")}{" "}
                {sp.cron ? `· ${String(sp.cron)}` : ""}
              </summary>
              <pre className="log">
                {sp.recommended_platform === "launchd"
                  ? String(sp.launchd_plist ?? "")
                  : [sp.systemd_service, sp.systemd_timer]
                      .filter(Boolean)
                      .join("\n---\n")}
              </pre>
            </details>
          ))}
        </>
      )}
      {categories.length > 0 && (
        <>
          <H3>Selected assets</H3>
          <Bullets
            items={categories.flatMap((category) =>
              previewList(category.assets)
                .filter((asset) => asset.selected)
                .map(
                  (asset) =>
                    `${String(category.label ?? category.id)} · ${String(asset.name ?? asset.id)}`,
                ),
            )}
          />
        </>
      )}
      {typeof preview.estimated_l0_lines === "number" && (
        <Values
          rows={[
            [
              "L0 lines",
              `${preview.estimated_l0_lines}${
                typeof preview.l0_line_budget === "number"
                  ? ` / ${preview.l0_line_budget}`
                  : ""
              }`,
            ],
          ]}
        />
      )}
      {preview.proposal && typeof preview.proposal === "object" && (
        <>
          <H3>Proposal summary</H3>
          <Values
            rows={[
              [
                "Decision",
                typeof preview.approve === "boolean"
                  ? preview.approve
                    ? "Approve (zero auto-apply)"
                    : "Dismiss"
                  : preview.proposal.decision
                    ? String(preview.proposal.decision)
                    : null,
              ],
              ["Tool", preview.proposal.tool ?? null],
              ["Queue", preview.proposal.queue ?? null],
              [
                "Target",
                preview.proposal.target ??
                  preview.proposal.case ??
                  preview.proposal.title ??
                  null,
              ],
              [
                "Summary",
                preview.proposal.rationale ?? preview.proposal.summary ?? null,
              ],
              [
                "Startup L0 lines saved",
                typeof preview.proposal.l0_lines_saved === "number"
                  ? `${preview.proposal.l0_lines_saved} lines`
                  : null,
              ],
            ]}
          />
        </>
      )}
      {preview.plan_sha256 &&
        (preview.attempts != null || Array.isArray(preview.order)) && (
          <>
            <H3>Experiment schedule</H3>
            <Values
              rows={[
                ["Kind", preview.kind ?? null],
                ["Path", preview.path ?? null],
                ["Attempts", preview.attempts ?? null],
                [
                  "Max spend",
                  typeof preview.max_microdollars === "number"
                    ? `${preview.max_microdollars} µ$`
                    : null,
                ],
                ["Plan digest", String(preview.plan_sha256).slice(0, 12)],
              ]}
            />
          </>
        )}
    </>
  );
}

/** How long the drawn check holds before the receipt replaces the plan. */
const CHECK_HOLD_MS = 200;
const prefersReducedMotion = () =>
  typeof window.matchMedia === "function" &&
  Boolean(window.matchMedia("(prefers-reduced-motion: reduce)")?.matches);

const SUCCESS_STATUSES = new Set(["succeeded", "completed", "ok", "success"]);
const PENDING_STATUSES = new Set([
  "running",
  "queued",
  "pending",
  "started",
  "accepted",
  "sent",
]);
const FAILURE_WORDS: Record<string, string> = {
  failed: "Failed",
  error: "Failed",
  unavailable: "Unavailable",
  auth_required: "Sign-in needed",
  denied: "Denied",
  rejected: "Rejected",
  cancelled: "Cancelled",
  canceled: "Cancelled",
};

/** What a confirm receipt's status means for the plan drawer. */
export type ConfirmOutcome =
  | { kind: "done" }
  | { kind: "pending"; text: string }
  | { kind: "failed"; word: string };

/**
 * Classify a receipt. Only an explicit success is "done"; running work stays
 * pending (and on an SSH-polling host says it is waiting for the next check);
 * everything else — failed, unavailable, sign-in needed or an unknown status —
 * is a failure, never a success check.
 */
export function confirmOutcome(
  status: unknown,
  polling: boolean,
): ConfirmOutcome {
  const word = String(status ?? "")
    .trim()
    .toLowerCase();
  if (SUCCESS_STATUSES.has(word)) return { kind: "done" };
  if (PENDING_STATUSES.has(word))
    return {
      kind: "pending",
      text: polling
        ? "Sent · confirming on next check"
        : "Still running · follow it in the result",
    };
  return {
    kind: "failed",
    word:
      FAILURE_WORDS[word] ??
      (word
        ? words(word).replace(/^./, (first) => first.toUpperCase())
        : "No result"),
  };
}

// Step 1 plans the action and shows its exact command. Step 2 runs it only
// after an explicit confirm from the interactive loopback console.
function PlanBody({
  c,
  id,
  params,
  fallbackCommand,
  fallbackHost,
  launch,
}: {
  c: Console;
  id: string;
  params: Row;
  fallbackCommand?: string;
  fallbackHost?: string;
  launch?: LaunchSummary;
}) {
  const [plan, setPlan] = useState<Api | null>(null);
  const planRef = useRef(plan);
  planRef.current = plan;
  const [error, setError] = useState("");
  const [rawStatus, setStatus] = useState(
    "Nothing changes until you continue.",
  );
  const [busy, setBusy] = useState(false);
  // P2-7: Confirm shows a spinner, then a drawn check, then the receipt —
  // the check only for a confirmed success.
  const [rawPhase, setPhase] = useState<
    "idle" | "running" | "done" | "pending" | "failed" | "bad"
  >("idle");
  const [retryable, setRetryable] = useState(false);
  const [receipt, setReceipt] = useState<Api | null>(null);
  const statusId = useId();
  const interactive = c.e.session?.interactive === true;
  const tier = actionTier(id, plan);
  // A confirmation finishing after this drawer closed or was replaced must
  // never open its result over the newer drawer.
  const alive = useRef(true);
  const holdTimer = useRef<number | undefined>(undefined);
  const latest = useRef(c);
  latest.current = c;
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      window.clearTimeout(holdTimer.current);
    };
  }, []);
  const openResult = (result: Api) => {
    const current = latest.current;
    if (result.job_id) openJob(current, String(result.job_id));
    else openReceipt(current, result);
  };
  const host = String(params.host ?? plan?.host ?? fallbackHost ?? "");
  const polling = Boolean(host) && connectionMode(c.e, host) === "polling";
  // A pending receipt follows its job: once refreshed job status is terminal,
  // the spinner stops and the drawer settles on the job's outcome.
  const settled =
    rawPhase === "pending" && receipt?.job_id
      ? confirmOutcome(receiptStatus(c.e.jobs, receipt), polling)
      : null;
  const phase =
    settled?.kind === "done"
      ? "done"
      : settled?.kind === "failed"
        ? "bad"
        : rawPhase;
  const status =
    settled?.kind === "done"
      ? "Done"
      : settled?.kind === "failed"
        ? settled.word
        : (settled?.text ?? rawStatus);
  const confirmPlan = async () => {
    if (!plan) return;
    const drawerSeq = c.drawer?.seq;
    const planId = plan.plan_id;
    const current = () =>
      alive.current &&
      latest.current.drawer?.seq === drawerSeq &&
      planRef.current?.plan_id === planId;
    setBusy(true);
    setPhase("running");
    setStatus("Running…");
    try {
      const result = await postJson("/api/actions/confirm", {
        plan_id: planId,
      });
      // Evidence refreshes even when the drawer has moved on.
      latest.current.refresh();
      if (!current()) return;
      setReceipt(result);
      const outcome = confirmOutcome(result.status, polling);
      if (outcome.kind === "pending") {
        setPhase("pending");
        setStatus(outcome.text);
        return;
      }
      if (outcome.kind === "failed") {
        setPhase("bad");
        setStatus(outcome.word);
        return;
      }
      setPhase("done");
      setStatus("Done");
      if (prefersReducedMotion()) openResult(result);
      else
        holdTimer.current = window.setTimeout(() => {
          if (current()) openResult(result);
        }, CHECK_HOLD_MS);
    } catch (reason) {
      if (!current()) return;
      const used = reason instanceof Error && reason.message.includes("409");
      setRetryable(!used);
      setPhase("failed");
      setStatus(
        used
          ? "This preview was already used. Open the action again."
          : "Could not finish the action. The preview may have expired — try again.",
      );
      setBusy(false);
    }
  };
  const confirmLabel = actionConfirmLabel(id, params, plan);
  useEffect(() => {
    if (!interactive) return;
    let live = true;
    postJson("/api/actions/plan", { action_id: id, params })
      .then((result) => live && setPlan(result))
      .catch(
        (reason: unknown) =>
          live &&
          setError(
            reason instanceof Error && reason.message.includes("403")
              ? "The session token was rejected. Reload the console from its loopback address."
              : reason instanceof Error && reason.message
                ? reason.message
                : "The server could not prepare this action with the current fleet config and parameters.",
          ),
      );
    return () => {
      live = false;
    };
    // One preview per opened drawer.
  }, []);
  if (!interactive)
    return (
      <>
        <Banner tone="warn" title={`${modeView(c)[0]} console`}>
          {modeView(c)[2]}
        </Banner>
        {fallbackHost && (
          <Tags>
            <Pill>Target host · {fallbackHost}</Pill>
          </Tags>
        )}
        {fallbackCommand && (
          <>
            <H3>Run on {fallbackHost ?? "host"}</H3>
            <Command text={fallbackCommand} />
          </>
        )}
        <Hint>
          Actions are disabled in this read-only console, so nothing was sent to
          the fleet.
        </Hint>
        <button type="button" className="primary" disabled>
          {confirmLabel}
        </button>
      </>
    );
  if (error)
    return (
      <>
        <Banner tone="bad" title="Could not prepare action">
          {error}
        </Banner>
        {fallbackCommand && <Command text={fallbackCommand} />}
      </>
    );
  if (!plan) return <Hint>Preparing preview…</Hint>;
  const paths: string[] = plan.affected_paths ?? [];
  const preview = plan.preview;
  const dispatch = id === "job.dispatch";
  const command = String(preview?.command_hint ?? plan.command_preview ?? "");
  const guidedSteps: string[] = Array.isArray(preview?.steps)
    ? preview.steps.map(String)
    : [];
  const yamlTitle =
    id === "setup.method_pack"
      ? "Method pack manifest preview"
      : id === "fleet.init"
        ? "Generated fleet.yaml"
        : id === "catalog.init"
          ? "Generated catalog-info.yaml"
          : "Configuration preview";
  return (
    <>
      {dispatch && launch && <LaunchPlanSummary launch={launch} />}
      {!dispatch && (
        <>
          {(preview?.run_host || fallbackHost) && (
            <Tags>
              <Pill>Target host · {preview?.run_host ?? fallbackHost}</Pill>
            </Tags>
          )}
          <h4>{plan.summary}</h4>
        </>
      )}
      {guidedSteps.length > 0 && (
        <>
          <H3>
            {id === "account.guided_auth"
              ? "Guided sign-in steps"
              : "What happens"}
          </H3>
          <ol className="guided-steps">
            {guidedSteps.map((step, index) => (
              <li key={index}>{step}</li>
            ))}
          </ol>
        </>
      )}
      {preview?.total_estimated_reclaimable_bytes != null && (
        <Values
          rows={[
            [
              "Estimated reclaimable",
              storage(preview.total_estimated_reclaimable_bytes),
            ],
          ]}
        />
      )}
      <PlanPreviewDetails preview={preview} />
      {preview?.rendered_yaml && (
        <details open>
          <summary>{yamlTitle}</summary>
          <pre className="log">{preview.rendered_yaml}</pre>
        </details>
      )}
      <H3>{actionImpactHeading(id, tier)}</H3>
      <p>{plan.blast_radius}</p>
      {paths.length > 0 && <Bullets items={paths} className="paths" />}
      <details>
        <summary>Details</summary>
        <Tags>
          <Pill>{plan.action_id}</Pill>
          <Pill tone="warn">Awaiting confirm</Pill>
        </Tags>
        <Values
          rows={[
            ["Summary", plan.summary],
            ["Plan", plan.plan_id],
            ["Expires (UTC)", stamp(plan.expires_utc)],
          ]}
        />
        {command && <Command text={command} />}
      </details>
      <Tags>
        <button
          type="button"
          className={`primary confirm-button is-${phase}`}
          disabled={busy}
          aria-describedby={statusId}
          onClick={confirmPlan}
        >
          {(phase === "running" || phase === "pending") && (
            <LiveSpinner size={14} />
          )}
          {phase === "done" && <CheckDraw size={14} />}
          {confirmLabel}
        </button>
        <button type="button" onClick={() => c.close()}>
          Cancel
        </button>
      </Tags>
      <p className="hint plan-status" role="status" id={statusId}>
        {phase === "failed" ? (
          <span className="delivery-receipt is-failed">
            <StateGlyph state="Not delivered" decorative />
            <span>Not delivered</span>
            {retryable && (
              <>
                <span aria-hidden="true">·</span>
                <button
                  type="button"
                  className="link-button"
                  onClick={confirmPlan}
                >
                  Retry
                </button>
              </>
            )}
            <span className="plan-status-detail">{status}</span>
          </span>
        ) : phase === "bad" || phase === "pending" ? (
          <span className={`delivery-receipt is-${phase}`}>
            {phase === "bad" ? (
              <StateGlyph state="Failed" decorative />
            ) : (
              <StateGlyph state="Waiting" decorative />
            )}
            <span>{status}</span>
            {receipt && (
              <>
                <span aria-hidden="true">·</span>
                <button
                  type="button"
                  className="link-button"
                  onClick={() => openResult(receipt)}
                >
                  {receipt.job_id ? "Open job" : "Open result"}
                </button>
              </>
            )}
          </span>
        ) : settled && receipt ? (
          <span className="delivery-receipt is-done">
            <span>{status}</span>
            <span aria-hidden="true">·</span>
            <button
              type="button"
              className="link-button"
              onClick={() => openResult(receipt)}
            >
              Open job
            </button>
          </span>
        ) : (
          status
        )}
      </p>
    </>
  );
}

/** What the launch picker chose, named in plain words on the plan (P3-1). */
export interface LaunchSummary {
  host: string;
  local: boolean;
  agent: string;
  /** Project name, or "" for a typed folder. */
  project: string;
  folder: string;
  isolation: "worktree" | "folder";
  model?: string;
  effort?: string;
}

/** "on builder in payments-api, in a new worktree" */
export function launchWords(launch: LaunchSummary): string {
  const where = launch.local ? "this machine" : launch.host;
  const what = launch.project || launch.folder;
  const how =
    launch.isolation === "worktree"
      ? "in a new worktree"
      : "in the existing folder";
  return `on ${where} in ${what}, ${how}`;
}

function LaunchPlanSummary({ launch }: { launch: LaunchSummary }) {
  return (
    <section className="launch-plan" aria-label="Launch summary">
      <p>
        {harnessName(launch.agent)} will start {launchWords(launch)}.
      </p>
      <Values
        rows={[
          [
            "Where",
            !launch.local
              ? launch.host
              : launch.host === "This machine"
                ? launch.host
                : `${launch.host} (this machine)`,
          ],
          ["Agent", harnessName(launch.agent)],
          ["Project", launch.project || null],
          ["Folder", launch.folder],
          [
            "Isolation",
            launch.isolation === "worktree"
              ? "New worktree, your checkout stays untouched"
              : "Existing folder, the agent edits it directly",
          ],
          ["Model", launch.model ?? null],
          ["Reasoning effort", launch.effort ?? null],
        ]}
      />
    </section>
  );
}

export function openPlan(
  c: Console,
  id: string,
  params: Row = {},
  launch?: LaunchSummary,
) {
  const key = `${id}:${JSON.stringify(params)}:${Date.now()}`;
  const body = (c: Console) => (
    <PlanBody key={key} c={c} id={id} params={params} launch={launch} />
  );
  // A read-only console cannot start anything, so it keeps the action's name.
  if (id === "job.dispatch" && c.e.session?.interactive === true)
    c.open(
      "Start a worker",
      launch
        ? `Ready to start: ${harnessName(launch.agent)} ${launchWords(launch)}`
        : `Ready to start: ${harnessName(String(params.agent))} in ${params.cwd}`,
      body,
    );
  else c.open(actionEyebrow(actionTier(id)), actionLabels[id] ?? id, body);
}

export function openReceipt(c: Console, receipt: Api) {
  c.open("Result", String(receipt.summary ?? "Completed"), (c) => (
    <>
      <Tags>
        <Pill tone={runTone(String(receipt.status))}>{receipt.status}</Pill>
        <Pill>{receipt.action_id}</Pill>
      </Tags>
      <Values
        rows={[
          ["Receipt", receipt.receipt_id],
          ["Created (UTC)", stamp(receipt.created_utc)],
          ["Job", receipt.job_id],
        ]}
      />
      {receipt.output_preview && (
        <>
          <H3>Output preview</H3>
          <pre className="log">{receipt.output_preview}</pre>
        </>
      )}
      {receipt.job_id && (
        <button type="button" onClick={() => openJob(c, receipt.job_id)}>
          Open job
        </button>
      )}
      <button type="button" onClick={() => openJobs(c)}>
        All jobs and receipts
      </button>
    </>
  ));
}

/**
 * A receipt's status, read through its job: a receipt for a detached job
 * records "running" forever, so the job's own refreshed status wins.
 */
export function receiptStatus(jobs: Api[] | null | undefined, receipt: Api) {
  const job = receipt.job_id
    ? (Array.isArray(jobs) ? jobs : []).find(
        (entry) => entry?.job_id === receipt.job_id,
      )
    : undefined;
  return job?.status ?? receipt.status;
}

export const jobLive = (job: Api) =>
  job.status === "running" || job.status === "queued";

function JobsBody({ c }: { c: Console }) {
  const [receipts, setReceipts] = useState<Api[]>([]);
  useEffect(() => {
    let live = true;
    getJson("/api/receipts")
      .then((result) => live && setReceipts((result.receipts as Api[]) ?? []))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [c.revision]);
  const jobs = c.e.jobs ?? [];
  return (
    <>
      <H3>Detached jobs · {jobs.length}</H3>
      {jobs.map((job) => (
        <article key={job.job_id} className={`card ${runTone(job.status)}`}>
          <Tags>
            <Pill tone={runTone(job.status)}>{job.status}</Pill>
            <Pill>{words(job.kind)}</Pill>
            <Pill>{stamp(job.started_utc)}</Pill>
          </Tags>
          <span className="hint mono">
            {short(String(job.command_preview ?? ""), 140)}
          </span>
          <button type="button" onClick={() => openJob(c, job.job_id)}>
            Open job
          </button>
        </article>
      ))}
      {!jobs.length && <span className="hint">No detached jobs.</span>}
      <H3>Receipts · {receipts.length}</H3>
      {receipts.map((receipt) => {
        const status = receiptStatus(jobs, receipt);
        return (
          <article
            key={receipt.receipt_id}
            className={`card ${runTone(status)}`}
          >
            <Tags>
              <Pill tone={runTone(status)}>{status}</Pill>
              <Pill>{receipt.action_id}</Pill>
              <Pill>{stamp(receipt.created_utc)}</Pill>
            </Tags>
            <h4>{receipt.summary}</h4>
            <button
              type="button"
              onClick={() => openReceipt(c, { ...receipt, status })}
            >
              Open receipt
            </button>
          </article>
        );
      })}
      {!receipts.length && <span className="hint">No receipts.</span>}
      <CommandDisclosure commands="keel jobs list --json" />
    </>
  );
}

export function openJobs(c: Console) {
  const jobs = c.e.jobs ?? [];
  c.open(
    "Jobs and receipts",
    `${jobs.filter(jobLive).length} running · ${plural(jobs.length, "job")}`,
    (c) => <JobsBody c={c} />,
  );
}

/** How often an open job inspector re-reads a running job. */
const JOB_POLL_MS = 2000;

// The inspector tails one job. It polls only while the job runs, this drawer
// is open and the page is visible.
function JobBody({ c, id }: { c: Console; id: string }) {
  const [job, setJob] = useState<Api | null>(null);
  const [log, setLog] = useState("");
  const [note, setNote] = useState("");
  const [tick, setTick] = useState(0);
  const tail = useRef<HTMLPreElement>(null);
  useEffect(() => {
    if (document.hidden) return;
    const controller = new AbortController();
    let timer = 0;
    const path = `/api/jobs/${encodeURIComponent(id)}`;
    Promise.all([
      getJson(path, { signal: controller.signal }),
      getJson(`${path}/logs`, { signal: controller.signal }),
    ])
      .then(([state, logs]) => {
        const next = state.job as Api;
        setJob(next);
        setLog(String(logs.log ?? ""));
        if (jobLive(next))
          timer = window.setTimeout(() => setTick((n) => n + 1), JOB_POLL_MS);
      })
      .catch(() => !controller.signal.aborted && setNote("Job unavailable"));
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [id, tick, c.revision]);
  useEffect(() => {
    if (tail.current) tail.current.scrollTop = tail.current.scrollHeight;
  }, [log]);
  return (
    <>
      <Tags>
        <Pill tone={job ? runTone(job.status) : ""}>
          {job ? job.status : note || "Loading…"}
        </Pill>
      </Tags>
      {job && (
        <Values
          rows={[
            ["Kind", words(job.kind)],
            ["Started (UTC)", stamp(job.started_utc)],
            [
              "Finished (UTC)",
              job.finished_utc ? stamp(job.finished_utc) : null,
            ],
            ["Exit code", job.exit_code],
            ["Working directory", job.cwd],
            ["Session", job.session_id],
            ["Command", job.command_preview],
          ]}
        />
      )}
      {job && jobLive(job) && (
        <div className="field">
          {c.e.session?.interactive ? (
            <button
              type="button"
              onClick={() =>
                postJson(`/api/jobs/${encodeURIComponent(id)}/cancel`, {})
                  .then(() => setTick((n) => n + 1))
                  .catch(() => setNote("The cancel request was refused."))
              }
            >
              Cancel Job
            </button>
          ) : (
            <Hint>Cancel is disabled in this read-only console.</Hint>
          )}
        </div>
      )}
      {job?.resume_command && (job.session_id || job.cwd) && (
        <>
          <H3>Resume in a terminal</H3>
          <Command text={job.resume_command} />
        </>
      )}
      <H3>Log tail · last 8 KiB, redacted</H3>
      <pre className="log" ref={tail}>
        {log || "No output yet."}
      </pre>
      {note && job && (
        <p className="hint bad" role="status">
          {note}
        </p>
      )}
      <button type="button" onClick={() => openJobs(c)}>
        All jobs and receipts
      </button>
    </>
  );
}

export function openJob(c: Console, id: string) {
  c.open("Detached job", id, (c) => <JobBody key={id} c={c} id={id} />);
}
