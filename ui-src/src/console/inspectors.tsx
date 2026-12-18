// Inspector drawers shared across workspaces. Each open* function names the
// drawer and hands the console a render function, so the body follows fresh evidence.
import { useEffect, useRef, useState, type ReactNode } from "react";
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
import { actionIcon, DomainIcon } from "../components/icons";
import {
  Banner,
  Bullets,
  Command,
  CommandDisclosure,
  GaugeRow,
  HintNode,
  InfoTip,
  ListRow,
  Pill,
  StatusIcon,
  Tags,
  Values,
} from "../components/kit";
import { RunAction } from "../components/RunAction";
import {
  authStates,
  backendLabel,
  conduitModel,
  extraDecisionMcpProposals,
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

      <div className="subhead-row">
        <H3>2 · Tune pressure thresholds</H3>
        <InfoTip
          label="Threshold tuning"
          text={`Updates cold_swap_ceiling_mb and yellow_max_background_workers for ${id} in fleet.yaml.`}
        />
      </div>
      <div className="field">
        <label className="field">
          Cold swap ceiling (MiB)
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
  firstmate: "Firstmate",
  omnigent: "Omnigent",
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
      return <span className="hint">Host evidence unavailable.</span>;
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
        </Tags>
        <span className="hint">{subtitle}</span>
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
              c.show("workers");
              c.close();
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
        <CommandDisclosure commands="quota-axi --json --no-credential-refresh" />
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
  if (!c.e.governor) return;
  c.open("Governor", `Local governor ${c.e.governor.state}`, (c) => {
    const governor = c.e.governor;
    if (!governor) return <span className="hint">Governor unavailable.</span>;
    const metrics = governor.metrics ?? {};
    return (
      <>
        <Tags>
          <Pill tone={governorTones[governor.state]}>{governor.state}</Pill>
          <Pill tone={governor.allow_background_spawns ? "good" : "bad"}>
            {spawnWords(governor)}
          </Pill>
        </Tags>
        {governor.reasons.length > 0 && <Bullets items={governor.reasons} />}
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
  });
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
              ["Omnigent host", plane?.omnigent_host],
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

const severities: Record<string, [string, string]> = {
  urgent: ["Urgent", "bad"],
  warning: ["Warning", "warn"],
  info: ["Info", ""],
};
const sourceNames: Record<string, string> = {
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
export const decisionItems = (c: Console): Api[] =>
  (c.e.decisions?.items ?? []).filter((item: Api) =>
    inFactory(c.e, c.factory, item),
  );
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

function DecisionCard({ c, item }: { c: Console; item: Api }) {
  const [label, tone] = severities[item.severity] ?? severities.info;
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
  const proposalId = String(
    actionParams.proposal_id ??
      (typeof item.id === "string" && item.id.startsWith("mcp_proposal:")
        ? item.id.slice("mcp_proposal:".length)
        : ""),
  );
  return (
    <article className={`card ${tone}`}>
      <Tags>
        <Pill tone={tone}>{label}</Pill>
        <Pill>{sourceNames[item.source] ?? item.source}</Pill>
        <Pill>{item.host}</Pill>
        {item.project && <Pill>{String(item.project)}</Pill>}
        {targetHost && targetHost !== "local" && (
          <Pill>Target · {targetHost}</Pill>
        )}
        {item.count > 1 && <Pill>×{item.count}</Pill>}
      </Tags>
      <h4>
        {brand && <BrandMark id={brand} size={14} className="inline-icon" />}
        {cleanProse(decisionTitle(item))}
      </h4>
      <Hint>{cleanProse(item.why)}</Hint>
      {actionId && (
        <Tags>
          {actionId === "account.guided_auth" ? (
            <button
              type="button"
              className="primary"
              onClick={() => openGuidedAuth(c, item)}
            >
              {verbIcon && <DomainIcon name={verbIcon} />}
              Guided Sign-In
            </button>
          ) : actionId === "mcp.proposal_decide" && proposalId ? (
            <>
              <button
                type="button"
                className="primary"
                onClick={() =>
                  c.plan("mcp.proposal_decide", {
                    proposal_id: proposalId,
                    approve: true,
                  })
                }
              >
                <DomainIcon name="check" />
                Approve
              </button>
              <button
                type="button"
                onClick={() =>
                  c.plan("mcp.proposal_decide", {
                    proposal_id: proposalId,
                    approve: false,
                  })
                }
              >
                Dismiss
              </button>
            </>
          ) : (
            <button
              type="button"
              className="primary"
              onClick={() => c.plan(actionId, actionParams)}
            >
              {verbIcon && <DomainIcon name={verbIcon} />}
              {decisionActionLabel(actionId)}
            </button>
          )}
        </Tags>
      )}
      {item.command_hint && <HintNode hint={item.command_hint} />}
      {item.source === "keel_job" && (
        <button
          type="button"
          onClick={() => openJob(c, String(item.id).slice(4))}
        >
          Open job
        </button>
      )}
    </article>
  );
}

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
  const refs: string[] = Array.isArray(proposal.evidence_refs)
    ? proposal.evidence_refs.map(String)
    : [];
  return (
    <article className="card warn">
      <Tags>
        <Pill tone="warn">Pending review</Pill>
        <Pill>{isMethod ? "Method proposal" : "MCP proposal"}</Pill>
        {proposal.host && <Pill>{String(proposal.host)}</Pill>}
        {proposal.project && <Pill>{String(proposal.project)}</Pill>}
        {proposal.category && <Pill>{words(String(proposal.category))}</Pill>}
      </Tags>
      <h4>{cleanProse(title)}</h4>
      <Hint>{cleanProse(summary)}</Hint>
      {refs.length > 0 && (
        <Tags>
          {refs.slice(0, 4).map((ref) => (
            <Pill key={ref}>{ref}</Pill>
          ))}
        </Tags>
      )}
      <Tags>
        <button
          type="button"
          className="primary"
          onClick={() =>
            c.plan("mcp.proposal_decide", {
              proposal_id: proposalId,
              approve: true,
            })
          }
        >
          <DomainIcon name="check" />
          Approve
        </button>
        <button
          type="button"
          onClick={() =>
            c.plan("mcp.proposal_decide", {
              proposal_id: proposalId,
              approve: false,
            })
          }
        >
          Dismiss
        </button>
      </Tags>
      {proposal.action_hint && <HintNode hint={String(proposal.action_hint)} />}
    </article>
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
  return (
    <>
      {actionable.length > 0 ? (
        actionable.map((item, index) => (
          <DecisionCard key={`act-${index}`} c={c} item={item} />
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
            <DecisionCard key={`notice-${index}`} c={c} item={item} />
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

// Step 1 plans the action and shows its exact command. Step 2 runs it only
// after an explicit confirm from the interactive loopback console.
function PlanBody({
  c,
  id,
  params,
  fallbackCommand,
  fallbackHost,
}: {
  c: Console;
  id: string;
  params: Row;
  fallbackCommand?: string;
  fallbackHost?: string;
}) {
  const [plan, setPlan] = useState<Api | null>(null);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("Nothing changes until you continue.");
  const [busy, setBusy] = useState(false);
  const interactive = c.e.session?.interactive === true;
  const tier = actionTier(id, plan);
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
          className="primary"
          disabled={busy}
          onClick={async () => {
            setBusy(true);
            setStatus("Running…");
            try {
              const receipt = await postJson("/api/actions/confirm", {
                plan_id: plan.plan_id,
              });
              c.refresh();
              if (receipt.job_id) openJob(c, String(receipt.job_id));
              else openReceipt(c, receipt);
            } catch (reason) {
              setStatus(
                reason instanceof Error && reason.message.includes("409")
                  ? "This preview was already used. Open the action again."
                  : "Could not finish the action. The preview may have expired — try again.",
              );
              setBusy(false);
            }
          }}
        >
          {confirmLabel}
        </button>
        <button type="button" onClick={() => c.close()}>
          Cancel
        </button>
      </Tags>
      <p className="hint" role="status">
        {status}
      </p>
    </>
  );
}

export function openPlan(c: Console, id: string, params: Row = {}) {
  const key = `${id}:${JSON.stringify(params)}:${Date.now()}`;
  const body = (c: Console) => (
    <PlanBody key={key} c={c} id={id} params={params} />
  );
  // A read-only console cannot start anything, so it keeps the action's name.
  if (id === "job.dispatch" && c.e.session?.interactive === true)
    c.open(
      "Start a worker",
      `Ready to start: ${harnessName(String(params.agent))} in ${params.cwd}`,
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
        // A receipt for a detached job records "running" forever; show the job's own status.
        const status =
          jobs.find((job) => job.job_id === receipt.job_id)?.status ??
          receipt.status;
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
