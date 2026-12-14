// Inspector drawers shared across workspaces. Each open* function names the
// drawer and hands the console a render function, so the body follows fresh evidence.
import { useEffect, useRef, useState, type ReactNode } from "react";
import { getJson, postJson } from "../api";
import type { Row } from "../model";
import {
  gib,
  plural,
  runTone,
  shellWord,
  short,
  stamp,
  storage,
  words,
} from "../format";
import { harnessName, roleNames } from "../vocab";
import {
  Banner,
  Bullets,
  Command,
  GaugeRow,
  HintNode,
  ListRow,
  Pill,
  Tags,
  Values,
} from "../components/kit";
import {
  authStates,
  conduitModel,
  grouped,
  hardware,
  inFactory,
  priorities,
  providers,
  recommendationTargets,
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

// --- Floor ------------------------------------------------------------------

export function openHost(c: Console, id: string) {
  c.open("Host engine bay", id, (c) => {
    const meta = c.e.shell?.hosts_meta[id];
    const view = c.floor?.hosts.find((entry) => entry.id === id);
    if (!meta || !view)
      return <Hint>Host evidence is no longer reported.</Hint>;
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
        <Hint>{subtitle}</Hint>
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
            <H3>Chassis gauges</H3>
            {hardware(host, meta).map((gauge) => (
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
                <Hint tone={gauge.tone === "good" ? "" : gauge.tone}>
                  {gauge.word} · {gauge.reference}
                </Hint>
              </div>
            ))}
            <Hint>Each bar fills towards its RED limit.</Hint>
          </>
        ) : (
          <Hint>
            {!host.error && c.e.probing
              ? "Waiting for host metrics…"
              : "Host probe unavailable."}
          </Hint>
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
                  : "Held · Dispatch paused",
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
          <Hint>None declared</Hint>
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
          <button
            type="button"
            onClick={() => {
              c.stage.current?.focus(focused ? null : id);
              openHost(c, id);
            }}
          >
            {focused ? "Back to fleet" : "Fly into engine bay"}
          </button>
        </Tags>
        <H3>Check from the CLI</H3>
        <Command text={statusCommand} />
        {meta.connection_kind === "local" && (
          <Command text="keel governor status --config fleet.yaml" />
        )}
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
    trace: "Trace stream conduit",
  };
  c.open("Conduit", titles[link.type], (c) => (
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
            Open the trace conduit
          </button>
          <Command text="keel tracing status --config fleet.yaml" />
        </>
      ) : (
        <Command text={statusCommand} />
      )}
    </>
  ));
}

export function openProvider(c: Console, id: string) {
  const name = providers(c.e).find((entry) => entry.id === id)?.label ?? id;
  c.open("Provider quota", name, (c) => {
    const provider = providers(c.e).find((entry) => entry.id === id);
    if (!provider) return <Hint>Provider evidence is no longer reported.</Hint>;
    const windows: Api[] = provider.row.windows ?? [];
    const profiles: Api[] = (c.e.accounts?.profiles ?? []).filter(
      (profile: Api) => profile.harness === id,
    );
    return (
      <>
        <Tags>
          <Pill tone={provider.tone}>{provider.reading}</Pill>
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
        {provider.optional && (
          <Hint>
            This provider is optional. Nothing is wrong until you choose to
            configure it.
          </Hint>
        )}
        {provider.row.detail && <Hint>{provider.row.detail}</Hint>}
        {provider.row.recovery_hint && (
          <>
            <H3>{provider.optional ? "Optional setup" : "Recovery"}</H3>
            <p>{provider.row.recovery_hint}</p>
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
        {!profiles.length && <Hint>No matching account evidence.</Hint>}
        <H3>Check from the CLI</H3>
        <Command text="quota-axi --json --no-credential-refresh" />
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
        <Hint>
          The gh CLI reaches the GitHub API outside the tailnet boundary.
        </Hint>
        <button type="button" onClick={() => openCi(c)}>
          Open CI allowance
        </button>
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
    if (!governor) return <Hint>Governor unavailable.</Hint>;
    const metrics = governor.metrics ?? {};
    return (
      <>
        <Tags>
          <Pill tone={governorTones[governor.state]}>{governor.state}</Pill>
          <Pill tone={governor.allow_background_spawns ? "good" : "bad"}>
            {governor.allow_background_spawns
              ? "Background spawns allowed"
              : "Dispatch paused"}
          </Pill>
        </Tags>
        {governor.reasons.length ? (
          <Bullets items={governor.reasons} />
        ) : (
          <Hint>No resource pressure reported.</Hint>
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
        <H3>Safety invariant</H3>
        <Hint>
          Background spawns are allowed only when the local governor is GREEN.
        </Hint>
        <H3>Check from the CLI</H3>
        <Command text="keel governor status --config fleet.yaml" />
        <Command text="keel inspect --clean --dry-run" />
      </>
    );
  });
}

// --- Trace conduit ------------------------------------------------------------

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
          <Hint>
            Every host reaches the control plane through this private tailnet
            service.
          </Hint>
          <Command text={statusCommand} />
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
  c.open("Trace conduit", title, (c) => {
    const { sources, hops, branches, report, topology } = conduitModel(c.e);
    const entry = [...sources, ...hops, ...branches].find(
      (hop) => hop.id === id,
    );
    if (!entry) return null;
    const serve = report?.tailscale_serve;
    let facts: ReactNode;
    if (id.startsWith("harness:")) {
      const state = report?.harnesses[id.slice(8)];
      facts = (
        <Values
          rows={[
            ["Config present", state ? String(state.present) : "Not probed"],
            [
              "Aligned with manifest",
              state ? String(state.aligned) : "Not probed",
            ],
            ["Tracking URI", state?.tracking_uri],
            ["Experiment", state?.experiment_id],
          ]}
        />
      );
    } else if (id === "valve") {
      facts = (
        <>
          <Hint>
            {topology?.redactor_port != null
              ? "Harness spans enter this loopback listener, are redacted, and only then leave the host."
              : "No redactor port is declared, so spans leave the host without a redacting ingress."}
          </Hint>
          <Values
            rows={[
              [
                "Loopback listener",
                topology?.redactor_port != null
                  ? `127.0.0.1:${topology.redactor_port}`
                  : "Not declared",
              ],
              ["Exporting hosts", topology?.export_from.join(", ")],
            ]}
          />
        </>
      );
    } else if (id === "manifold") {
      facts = (
        <Values
          rows={[
            ["Ingest URL", topology?.ingest_url],
            [
              "Ingest advertised",
              report ? String(serve.ingest_advertised ?? false) : "Not probed",
            ],
            [
              "Tailscale Serve",
              report
                ? serve.available
                  ? "Available"
                  : "Unavailable"
                : "Not probed",
            ],
          ]}
        />
      );
    } else if (id === "collector") {
      const { ready, health } = report?.collector ?? {};
      facts = (
        <Values
          rows={[
            ["Primary host", topology?.primary_host],
            ["Ready", ready?.http_status],
            ["Health", health?.http_status],
            ["Accepted batches", health?.accepted_batches],
            ["Delivered batches", health?.delivered_batches],
            ["Dropped batches", health?.dropped_batches],
          ]}
        />
      );
    } else if (id === "store") {
      const store = report?.storage_diagnostics;
      const declared = c.e.shell?.topology.tracing;
      facts = (
        <>
          <Values
            rows={[
              ["Engine", topology?.engine],
              ["Port", topology?.port],
              ["Experiment", topology?.experiment_id],
              ["Retention", declared ? traceStore(declared) : null],
              [
                "Database size",
                store?.db_bytes != null ? storage(store.db_bytes) : null,
              ],
            ]}
          />
          {store?.note && <Hint>{store.note}</Hint>}
        </>
      );
    } else {
      facts = (
        <Values
          rows={[
            ["UI URL", topology?.ui_url],
            [
              "UI advertised",
              report ? String(serve.ui_advertised ?? false) : "Not probed",
            ],
            ["Host header check", report?.ui_host_check?.http_status],
          ]}
        />
      );
    }
    return (
      <>
        <Tags>
          <Pill tone={entry.tone}>{entry.sub}</Pill>
          {(entry.badges ?? []).map(([text, tone]) => (
            <Pill key={text} tone={tone}>
              {text}
            </Pill>
          ))}
        </Tags>
        {facts}
        {report?.warnings.length > 0 && (
          <>
            <H3>Warnings</H3>
            <Bullets items={report.warnings} />
          </>
        )}
        <H3>Check from the CLI</H3>
        <Command text="keel tracing status --config fleet.yaml" />
        {!topology && (
          <Hint>
            Declare topology.tracing in the fleet manifest to light this
            pipeline.
          </Hint>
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
            <Hint>
              {fix.tool}
              {fix.host ? ` on ${fix.host}` : " across the fleet"}
              {fix.requires_owner_approval ? " · owner approval required" : ""}
            </Hint>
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
            <Hint>{proposal.title}</Hint>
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
            <Hint key={`${host.id}${i}`}>
              {host.id} · {warning.severity} · {warning.reason}
            </Hint>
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
  backpass_hygiene: "flows",
};

/** Jump to the node one severity is about and list its findings with evidence. */
export function openTriage(c: Console, priority: string, current = 0) {
  const all: Api[] = c.e.advise?.prioritized_recommendations ?? [];
  const recs = all.filter((rec) => rec.priority === priority);
  if (!recs.length) return;
  const [label, tone] = priorities[priority];
  const rec = recs[current];
  c.show(recViews[rec.category] ?? "method");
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
            <Hint>{rec.evidence}</Hint>
            {/* A suggested action is copyable only when it is a keel command. */}
            {String(rec.suggested_action).startsWith("keel ") ? (
              <Command text={rec.suggested_action} />
            ) : (
              <p>{rec.suggested_action}</p>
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
  keel_loop: "Loop",
};
// Account decisions arrive as "label: auth_state"; show the state in words.
export const decisionTitle = (item: Api): string =>
  item.source === "keel_account"
    ? item.title.replace(/: ([a-z_]+)$/, (whole: string, state: string) =>
        authStates[state] ? `: ${authStates[state][0]}` : whole,
      )
    : item.title;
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

export function openWaiting(c: Console) {
  const count = (severity: string) =>
    decisionItems(c).filter((item) => item.severity === severity).length;
  const title = c.e.decisions
    ? `${count("urgent")} urgent · ${plural(count("warning"), "warning")}`
    : "Decision queue";
  c.open("Waiting on you", title, (c) => {
    if (!c.e.decisions)
      return <Hint>The decision queue is still loading or unavailable.</Hint>;
    const groups = decisionGroups(c);
    if (!groups.length)
      return (
        <>
          <Hint>
            {c.factory
              ? "No factory-scoped decisions. Select All Factories for the fleet queue."
              : "Nothing is waiting on you."}
          </Hint>
          {!c.factory && <Command text="keel decisions --json" />}
        </>
      );
    return (
      <>
        {groups.map((item, index) => {
          const [label, tone] = severities[item.severity] ?? severities.info;
          return (
            <article key={index} className={`card ${tone}`}>
              <Tags>
                <Pill tone={tone}>{label}</Pill>
                <Pill>{sourceNames[item.source] ?? item.source}</Pill>
                <Pill>{item.host}</Pill>
                {item.count > 1 && <Pill>×{item.count}</Pill>}
              </Tags>
              <h4>{decisionTitle(item)}</h4>
              <Hint>{item.why}</Hint>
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
        })}
      </>
    );
  });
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
        {ci.note && <Hint>{ci.note}</Hint>}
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
  if (!result) return <Hint>Loading redacted turns…</Hint>;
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
          <p className="eyebrow">
            {turn.index} · {turn.role}
            {turn.timestamp_utc ? ` · ${stamp(turn.timestamp_utc)}` : ""}
          </p>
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

export const actionLabels: Record<string, string> = {
  "fleet.sync": "Sync Fleet",
  "tracing.canary": "Send OTLP Canary",
  "component.check_pins": "Verify Component Pins",
  "backpass.dataset": "Plan Dataset Export",
  "inspect.clean_preview": "Preview Managed Cleanup",
  "inspect.clean": "Clean Managed Findings",
  "project.evaluate": "Run Semantic Audit",
  "job.dispatch": "Dispatch Worker",
};

// Step 1 plans the action and shows its exact command. Step 2 runs it only
// after an explicit confirm from the interactive loopback console.
function PlanBody({ c, id, params }: { c: Console; id: string; params: Row }) {
  const [plan, setPlan] = useState<Api | null>(null);
  const [error, setError] = useState("");
  const [status, setStatus] = useState(
    "Nothing runs until you confirm. A plan is single-use and expires.",
  );
  const [busy, setBusy] = useState(false);
  const interactive = c.e.session?.interactive === true;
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
              : "The server could not plan this action with the current fleet config and parameters.",
          ),
      );
    return () => {
      live = false;
    };
    // One plan per opened drawer.
  }, []);
  if (!interactive)
    return (
      <>
        <Banner tone="warn" title={`${modeView(c)[0]} console`}>
          {modeView(c)[2]}
        </Banner>
        <Hint>
          Plan and confirm are disabled here, so nothing was sent to the fleet.
        </Hint>
        <button type="button" className="primary" disabled>
          Confirm &amp; Run
        </button>
      </>
    );
  if (error)
    return (
      <Banner tone="bad" title="The plan was refused">
        {error}
      </Banner>
    );
  if (!plan) return <Hint>Planning. Nothing runs yet…</Hint>;
  const paths: string[] = plan.affected_paths ?? [];
  return (
    <>
      <Tags>
        <Pill>{plan.action_id}</Pill>
        <Pill tone="warn">Awaiting confirm</Pill>
      </Tags>
      <h4>{plan.summary}</h4>
      <H3>Command preview</H3>
      <Command text={String(plan.command_preview ?? "")} />
      <H3>Blast radius</H3>
      <p>{plan.blast_radius}</p>
      {paths.length > 0 && <Bullets items={paths} className="paths" />}
      <Values
        rows={[
          ["Plan expires (UTC)", stamp(plan.expires_utc)],
          ["Plan", plan.plan_id],
        ]}
      />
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
                  ? "This plan was already used. Plan the action again."
                  : "Confirm failed. The plan may have expired. Plan the action again.",
              );
            }
          }}
        >
          Confirm &amp; Run
        </button>
        <button type="button" onClick={() => c.close()}>
          Discard plan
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
  c.open("Action plan · step 1 of 2", actionLabels[id] ?? id, (c) => (
    <PlanBody key={key} c={c} id={id} params={params} />
  ));
}

export function openReceipt(c: Console, receipt: Api) {
  c.open("Receipt · step 2 of 2", String(receipt.summary ?? "Receipt"), (c) => (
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
          <p className="hint mono">
            {short(String(job.command_preview ?? ""), 140)}
          </p>
          <button type="button" onClick={() => openJob(c, job.job_id)}>
            Open job
          </button>
        </article>
      ))}
      {!jobs.length && <Hint>No detached jobs recorded.</Hint>}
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
      {!receipts.length && <Hint>No action receipts recorded.</Hint>}
      <H3>Check from the CLI</H3>
      <Command text="keel jobs list --json" />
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
