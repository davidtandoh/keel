// Workspace 4: rule projection fan, hook gate conveyor, skill heatmap and coordinator hygiene.
import { useState, type ReactNode } from "react";
import { plural, words } from "../format";
import { harnessName, projectionLabels } from "../vocab";
import { grouped, type Api } from "../console/model";
import { useConsole, type Console } from "../console/store";
import {
  Banner,
  Bullets,
  Command,
  GaugeRow,
  HintNode,
  Mount,
  Pill,
  Tags,
  Values,
} from "../components/kit";
import { conveyorDiagram, fanDiagram } from "../stage/stageEngine";
import { Impact, TrialList } from "./Impact";
import { ExperimentsSheet, ProposalsHousekeepSheet } from "./MethodEvidence";
import { Proposals, queueLabel } from "./Proposals";
import { BloatRow } from "./Flows";

// The backend reports hooks at these stages, in firing order.
const STAGES = [
  "SessionStart",
  "UserPromptSubmit",
  "PreToolUse",
  "PostToolUse",
  "Stop",
];
const healthStates: Record<string, [string, string]> = {
  active: ["Active", "good"],
  review_needed: ["Review Needed", "warn"],
  dormant: ["Dormant", ""],
  unobserved: ["Unobserved", ""],
  unused: ["Unused", ""],
};
// Missing collection is distinct from an observed zero.
const SHELVES: [string, string, string[]][] = [
  ["Active", "good", ["active"]],
  ["Review Needed", "warn", ["review_needed"]],
  ["Dormant", "", ["dormant"]],
  ["Unused", "", ["unused"]],
  ["Unobserved", "", ["unobserved"]],
];
const reviewAdvice: Record<string, string> = {
  review_needed:
    "Review backpass flags and recent friction before changing this skill.",
  active: "Continue observing recent invocations and friction.",
  dormant:
    "Check coverage across hosts and harnesses before considering removal.",
  unused:
    "No invocation in the sampled history. Check other hosts and rare workflows before retiring a skill.",
  unobserved:
    "Collect local history or backpass receipts before assessing this skill.",
};
const AGENTS_BUDGET_BYTES = 12288;

function Outline({ outline, label }: { outline?: Api; label: string }) {
  if (!outline) return null;
  const headings: string[] = outline.headings ?? [];
  return (
    <>
      <h3>{label}</h3>
      <Values
        rows={[
          ["Lines", outline.lines],
          ["Bytes", outline.bytes?.toLocaleString()],
        ]}
      />
      {headings.length ? (
        <Bullets items={headings} />
      ) : (
        <p className="hint">No level-two headings.</p>
      )}
    </>
  );
}

function openProjection(c: Console, row: Api | null) {
  if (!row) {
    c.open("Rule projection", "core.md", (c) => {
      const { core, invariants, rules = [] } = c.e.method ?? {};
      return (
        <>
          {!core && (
            <p className="hint">
              Set method.path in fleet.yaml to compare projections.
            </p>
          )}
          <Outline outline={core} label="Shared source" />
          {invariants && (
            <Values
              rows={[
                [
                  "invariants.json",
                  `${invariants.lines} lines · ${invariants.bytes.toLocaleString()} B`,
                ],
              ]}
            />
          )}
          <p className="hint">
            {plural(rules.length, "path-scoped rule")} project alongside the
            core.
          </p>
          <Command text="keel method --json" />
        </>
      );
    });
    return;
  }
  const tones: Record<string, string> = { synced: "good", drifted: "warn" };
  c.open(
    "Rule projection",
    `${harnessName(row.harness)} · ${row.template}`,
    () => (
      <>
        <Tags>
          <Pill tone={tones[row.sync_status] ?? ""}>
            {projectionLabels[row.sync_status] ?? row.sync_status}
          </Pill>
          <Pill>
            {row.has_managed_markers
              ? "Managed markers found"
              : "Managed markers absent"}
          </Pill>
        </Tags>
        <Values
          rows={[
            ["Installed path", row.path],
            ["Present", String(row.present)],
          ]}
        />
        {row.present && <Outline outline={row} label="Installed outline" />}
        <Outline outline={row.source} label="Template" />
        <h3>Check from the CLI</h3>
        <Command text="keel method --json" />
      </>
    ),
  );
}

function openRules(c: Console) {
  const rules: Api[] = c.e.method?.rules ?? [];
  c.open("Path-scoped rules", plural(rules.length, "rule"), () =>
    rules.length ? (
      <>
        {rules.map((rule) => (
          <article key={rule.name} className="card">
            <h4>{rule.name}</h4>
            {rule.summary && <p className="hint">{rule.summary}</p>}
            <Values
              rows={[
                [
                  "Paths",
                  rule.globs?.length ? rule.globs.join(", ") : "All paths",
                ],
                [
                  "Harnesses",
                  (rule.harnesses ?? []).map(harnessName).join(", ") || "—",
                ],
              ]}
            />
          </article>
        ))}
      </>
    ) : (
      <p className="hint">No path-scoped rules found.</p>
    ),
  );
}

function openHooks(c: Console, stage: string) {
  c.open(
    "Hook gate conveyor",
    stage === "Unknown" ? "Unmapped stage" : stage,
    (c) => {
      const hooks: Api[] = (c.e.method?.hooks ?? []).filter(
        (hook: Api) => hook.stage === stage,
      );
      if (!hooks.length) return <p className="hint">No hooks at this stage.</p>;
      return (
        <>
          {hooks.map((hook) => {
            const guard = hook.role === "guard";
            return (
              <article key={hook.name} className={`card ${guard ? "bad" : ""}`}>
                <Tags>
                  <Pill tone={guard ? "bad" : ""}>
                    {guard
                      ? "Guard gate · blocks on exit 2"
                      : "Advisor tap · annotates only"}
                  </Pill>
                </Tags>
                <h4>{hook.name}</h4>
                <p className="hint">
                  Wired for{" "}
                  {(hook.wired_harnesses ?? []).map(harnessName).join(", ") ||
                    "no harness"}
                </p>
              </article>
            );
          })}
        </>
      );
    },
  );
}

function openSkill(c: Console, skill: Api) {
  const list = (items: string[] = []) =>
    items.length ? items.join(", ") : "—";
  c.open("Skill", skill.name, () => (
    <>
      <Tags>
        <Pill tone={(healthStates[skill.health_status] ?? ["", ""])[1]}>
          {(healthStates[skill.health_status] ?? [skill.health_status])[0]}
        </Pill>
        {(skill.review_flags ?? []).map((flag: string) => (
          <Pill key={flag} tone="warn">
            {words(flag)}
          </Pill>
        ))}
      </Tags>
      {skill.description && <p>{skill.description}</p>}
      <Values
        rows={[
          [
            "7d / 30d / Total",
            `${skill.invocations_7d} / ${skill.invocations_30d} / ${skill.invocations_total}`,
          ],
          ["Last invoked (UTC)", skill.last_invoked_utc ?? "—"],
          [
            "Friction count",
            Number(skill.friction_count ?? 0).toLocaleString(),
          ],
          [
            "Observed harnesses",
            list((skill.harnesses ?? []).map(harnessName)),
          ],
          ["Catalog sources", list(skill.sources)],
          ["Trigger phrases", list(skill.triggers)],
        ]}
      />
      <h3>Review recommendation</h3>
      <p className="hint">{reviewAdvice[skill.health_status]}</p>
      <h3>Marginal benefit</h3>
      <TrialList
        trials={c.e.method?.impact?.trials?.filter(
          (t: Api) => t.kind === "skill" && t.component === skill.name,
        )}
      />
      <details>
        <summary>Does this skill help this model?</summary>
        <p>
          Invocation counts show usage. To measure benefit, replay the same task
          with and without this skill in isolated sessions. Keep permissions and
          required checks fixed.
        </p>
        <ol>
          <li>
            Record the actual model, effort, skill version and whether it
            loaded.
          </li>
          <li>Run each variant three times on the same starting files.</li>
          <li>
            Score the results blind against the same acceptance checks. Compare
            failures, corrections, elapsed time and tokens.
          </li>
        </ol>
        <p>
          Missing model or activation evidence makes the comparison
          inconclusive.
        </p>
      </details>
    </>
  ));
}

function openCatalog(c: Console, label: string, items: Api[]) {
  c.open("Method catalog", label, () =>
    items.length ? (
      <>
        {items.map((item, index) => (
          <article key={index} className="card">
            <h4>{item.name ?? item.title}</h4>
            {item.description && <p className="hint">{item.description}</p>}
            {item.approve_command && (
              <>
                <Tags>
                  <Pill>
                    {item.id} · {item.kind}
                  </Pill>
                </Tags>
                <Command text={item.approve_command} />
              </>
            )}
          </article>
        ))}
      </>
    ) : (
      <p className="hint">No entries found.</p>
    ),
  );
}

function Conveyor({ c, method }: { c: Console; method: Api }) {
  const [filter, setFilter] = useState("all");
  const hooks: Api[] = method.hooks ?? [];
  const stages = STAGES.map((name) => {
    const here = hooks.filter((hook) => hook.stage === name);
    const guards = here.filter(({ role }) => role === "guard").length;
    const advisors = here.length - guards;
    return {
      name,
      guards,
      advisors,
      dim: filter === "guard" ? "advisor" : filter === "advisor" ? "guard" : "",
      guardWords: plural(guards, "guard gate"),
      guardNote: "blocks on exit 2",
      advisorWords: plural(advisors, "advisor tap"),
      emptyWords: "No hooks",
      label: `${name}: ${plural(guards, "guard gate")}, ${plural(advisors, "advisor tap")}`,
    };
  });
  const unmapped = hooks.filter((hook) => !STAGES.includes(hook.stage)).length;
  const triggers: number = method.trigger_count ?? 0;
  const mapped: string[] = method.mapped_skills ?? [];
  return (
    <article className="sheet" aria-labelledby="conveyor-title">
      <header className="sheet-head">
        <h2 id="conveyor-title">Hook gate conveyor</h2>
        <div className="chips" role="group" aria-label="Filter hooks">
          {[
            ["all", "All"],
            ["guard", "Guards"],
            ["advisor", "Advisors"],
          ].map(([value, label]) => (
            <button
              key={value}
              type="button"
              aria-pressed={filter === value}
              onClick={() => setFilter(value)}
            >
              {label}
            </button>
          ))}
          <button
            type="button"
            disabled={!unmapped}
            onClick={() => openHooks(c, "Unknown")}
          >
            Unmapped · {unmapped}
          </button>
          {
            <button
              type="button"
              disabled={!triggers}
              onClick={() =>
                c.open("Hook gate conveyor", "Skill routing", () => (
                  <>
                    <p className="hint">
                      {plural(triggers, "trigger entry")} route prompts to
                      skills.
                    </p>
                    <Tags>
                      {mapped.map((name) => (
                        <Pill key={name}>{name}</Pill>
                      ))}
                    </Tags>
                  </>
                ))
              }
            >
              Skill routing · {triggers}
            </button>
          }
        </div>
      </header>
      <Mount
        build={() => conveyorDiagram(stages, (stage) => openHooks(c, stage))}
        deps={[JSON.stringify(stages)]}
      />
    </article>
  );
}

function Skills({ c, method }: { c: Console; method: Api }) {
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  // Legacy inventories report a sampled zero as dormant.
  const all: Api[] = (method.skills ?? []).map((skill: Api) =>
    skill.health_status === "dormant" && skill.invocations_total === 0
      ? { ...skill, health_status: "unused" }
      : skill,
  );
  const hit = (skill: Api) =>
    Boolean(needle) &&
    [skill.name, skill.description ?? "", ...(skill.triggers ?? [])].some(
      (text: string) => text.toLowerCase().includes(needle),
    );
  const matches = all.filter(hit).length;
  const catalog: [string, Api[]][] = [
    ["Playbooks", method.playbooks ?? []],
    ["Stack packs", method.packs ?? []],
    ["Subagents", method.subagents ?? []],
    ["Harness profiles", method.harness_profiles ?? []],
  ];
  return (
    <article className="sheet sheet-wide" aria-labelledby="skills-title">
      <header className="sheet-head">
        <h2 id="skills-title">Skill heatmap</h2>
        <label className="sr-only" htmlFor="method-search">
          Search skills
        </label>
        <input
          id="method-search"
          type="search"
          placeholder="Search skills or triggers"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
        <p className="hint mono" role="status">
          {!all.length
            ? "No installed skills found."
            : needle
              ? `${matches} of ${plural(all.length, "skill")} match`
              : plural(all.length, "skill")}
        </p>
        <div className="chips">
          {catalog.map(([label, items]) => (
            <button
              key={label}
              type="button"
              onClick={() => openCatalog(c, label, items)}
            >
              {label} · {items.length}
            </button>
          ))}
          <button
            type="button"
            onClick={() =>
              c.open("Method", "PAK proposals", (current) => (
                <Proposals report={current.e.method?.proposals} />
              ))
            }
          >
            PAK proposals · {queueLabel(method.proposals)}
          </button>
          {method.kb && (
            <button
              type="button"
              onClick={() =>
                openCatalog(
                  c,
                  `KB queue · ${method.kb.decisions} decisions · ${method.kb.lessons} lessons`,
                  method.kb.pending ?? [],
                )
              }
            >
              KB queue · {(method.kb.pending ?? []).length}
            </button>
          )}
        </div>
      </header>
      <div className="shelves scroll">
        {SHELVES.map(([label, tone, states]) => {
          const rows = all
            .filter((skill) => states.includes(skill.health_status))
            .sort((a, b) => b.invocations_30d - a.invocations_30d);
          return (
            <section key={label} className={`shelf ${tone}`}>
              <h3>
                {label}
                <span className="mono">{rows.length}</span>
              </h3>
              <div className="shelf-tiles">
                {rows.map((skill) => {
                  const uses: number = skill.invocations_30d ?? 0;
                  const heat =
                    uses >= 30
                      ? 4
                      : uses >= 10
                        ? 3
                        : uses >= 3
                          ? 2
                          : uses >= 1
                            ? 1
                            : 0;
                  return (
                    <button
                      key={skill.name}
                      type="button"
                      className={`skill heat-${heat} ${hit(skill) ? "is-match" : needle ? "is-dim" : ""}`}
                      title={`${skill.name} · ${uses} uses in 30 days`}
                      onClick={() => openSkill(c, skill)}
                    >
                      {skill.name}
                    </button>
                  );
                })}
                {!rows.length && <span className="hint">None</span>}
              </div>
            </section>
          );
        })}
      </div>
    </article>
  );
}

const severities: Record<string, [string, string]> = {
  urgent: ["Urgent", "bad"],
  warning: ["Warning", "warn"],
  info: ["Info", ""],
};

function MateCard({ mate, mates }: { mate: Api; mates: Api }) {
  const recs = grouped(
    (mates.recommendations as Api[]).filter((rec) => rec.host === mate.host),
    (rec) => rec.kind + rec.severity,
  ).sort(
    (a, b) => Number(b.severity === "urgent") - Number(a.severity === "urgent"),
  );
  const sessions: Api[] = mate.bloated_sessions ?? [];
  return (
    <article className="sheet">
      <header className="sheet-head">
        <h2>{mate.host}</h2>
        <Pill>{mate.role}</Pill>
        <Pill>
          {mate.active_process
            ? `Active${mate.active_model ? ` · ${mate.active_model}` : ""}`
            : "Idle"}
        </Pill>
      </header>
      <div className="mate-body">
        {(!mate.reachable || !mate.checkout_present) && (
          <Banner
            tone="warn"
            title={
              mate.reachable
                ? "Coordinator checkout not found"
                : "Host unreachable"
            }
          >
            The hygiene probe could not read this coordinator.
          </Banner>
        )}
        {mate.floor_bypassed ? (
          <Banner tone="bad" title="Quota Floor Bypassed">
            <p>
              The {mate.floor_min_percent}% floor has no fresh sign-in evidence,
              so dispatch can overrun it.
            </p>
            <HintNode
              hint={
                recs.find((rec) => rec.kind === "floor_bypassed")
                  ?.command_hint ?? "quota-axi --allow-keychain-prompt"
              }
            />
          </Banner>
        ) : (
          mate.floor_min_percent != null && (
            <Tags>
              <Pill tone="good">
                Quota floor {mate.floor_min_percent}% enforced
              </Pill>
            </Tags>
          )
        )}
        <GaugeRow
          label="AGENTS.md"
          value={`${Math.round(mate.agents_md_bytes / 1024)} KiB / 12 KiB · ${mate.agents_md_lines} ln`}
          gauge={{
            ratio: mate.agents_md_bytes / (AGENTS_BUDGET_BYTES * 2),
            tone: mate.oversized_agents_md ? "bad" : "",
            mark: 0.5,
          }}
        />
        <p className={`hint ${mate.oversized_agents_md ? "bad" : ""}`}>
          {mate.oversized_agents_md
            ? "Over the 12 KiB or 150 line budget. Every coordinator turn pays for it."
            : "Within the 12 KiB and 150 line budget."}
        </p>
        <h3>Bloated sessions · {sessions.length}</h3>
        {sessions.slice(0, 5).map((session, index) => (
          <BloatRow key={index} session={session} />
        ))}
        {sessions.length > 5 && (
          <details>
            <summary>{sessions.length - 5} more</summary>
            {sessions.slice(5).map((session, index) => (
              <BloatRow key={index} session={session} />
            ))}
          </details>
        )}
        <p className="hint">
          {sessions.length
            ? "Amber from 1 MiB, red from 2 MiB."
            : "No session is over 1 MiB."}
        </p>
        <h3>Recommendations · {recs.length}</h3>
        {recs.map((rec, index) => {
          const [label, tone] = severities[rec.severity] ?? severities.info;
          return (
            <article key={index} className={`card ${tone}`}>
              <Tags>
                <Pill tone={tone}>
                  {index + 1} · {label}
                </Pill>
                {rec.count > 1 && <Pill>×{rec.count}</Pill>}
              </Tags>
              <h4>{rec.title}</h4>
              <p className="hint">{rec.detail}</p>
              {rec.command_hint && <HintNode hint={rec.command_hint} />}
            </article>
          );
        })}
        {!recs.length && <p className="hint">No hygiene recommendations.</p>}
      </div>
    </article>
  );
}

function SloSummary({ slo }: { slo: Api | null }): ReactNode {
  if (!slo?.budget_state) return null;
  const state = slo.budget_state;
  const low = slo.sample_sufficiency === "low";
  return (
    <div className="tags" role="status">
      <Pill
        tone={
          state === "exhausted"
            ? "bad"
            : state === "burning" || low
              ? "warn"
              : "good"
        }
      >
        SLO: {state}
        {low ? " · low sample" : ""}
      </Pill>
      <Pill tone={slo.tier_2?.violations ? "bad" : low ? "warn" : ""}>
        Tier-2 safety: {slo.tier_2?.violations ?? "–"} violations
        {low ? " · low evidence" : ""}
      </Pill>
      <Pill>Autonomy: {slo.recommended_autonomy ?? "–"}</Pill>
    </div>
  );
}

export function MethodView() {
  const c = useConsole();
  const method = c.e.method;
  const mates = c.e.mates;
  const hosts: Api[] = mates?.hosts ?? [];
  const recommendations: Api[] = mates?.recommendations ?? [];
  const urgent = recommendations.filter((r) => r.severity === "urgent").length;
  return (
    <section
      id="method"
      className="view view-method"
      aria-label="Method"
      hidden={c.view !== "method"}
    >
      <div className="subbar">
        <div className="chips" role="group" aria-label="Method views">
          <button
            type="button"
            aria-pressed={c.pane === "skills"}
            onClick={() => c.showPane("skills")}
          >
            Method &amp; Skills
          </button>
          <button
            type="button"
            aria-pressed={c.pane === "mates"}
            onClick={() => c.showPane("mates")}
          >
            Coordinator &amp; Mate Hygiene
          </button>
        </div>
        <p className="hint mono" role="status">
          {mates
            ? `${plural(hosts.length, "coordinator host")} · ${urgent} urgent · ${plural(recommendations.length - urgent, "warning")}`
            : "Coordinator probe unavailable."}
        </p>
        <button
          type="button"
          className="chip"
          onClick={() =>
            c.open("Method", "Method impact", () => (
              <Impact impact={method?.impact} />
            ))
          }
        >
          Method impact ·{" "}
          {method?.impact?.metrics_ms?.first_message
            ? (method.impact.metrics_ms.first_message.p95 / 1000).toFixed(1) +
              " s p95"
            : plural(method?.impact?.trials?.length ?? 0, "trial")}
        </button>
        <SloSummary slo={c.e.slo} />
        <div className="chips" role="group" aria-label="Guarded actions">
          <button type="button" onClick={() => c.plan("tracing.canary")}>
            Send OTLP Canary
          </button>
          <button type="button" onClick={() => c.plan("component.check_pins")}>
            Verify Component Pins
          </button>
          <button type="button" onClick={() => c.plan("backpass.dataset")}>
            Plan Dataset Export
          </button>
        </div>
      </div>
      <div className="method-grid" hidden={c.pane !== "skills"}>
        <ExperimentsSheet evidence={c.e.methodEvidence} />
        <ProposalsHousekeepSheet
          evidence={c.e.methodEvidence}
          housekeep={c.e.housekeep}
        />
        <article className="sheet" aria-labelledby="fan-title">
          <header className="sheet-head">
            <h2 id="fan-title">Rule projection fan</h2>
            <p className="hint mono" role="status">
              {method
                ? `${method.cached ? "Cached" : "Updated"} · ${(method.telemetry_sources ?? []).length ? "counts reflect sampled local history" : "no local history observed"}`
                : "Waiting to load method metadata…"}
            </p>
          </header>
          <Mount
            build={() =>
              method
                ? fanDiagram(
                    method.core,
                    (method.instructions ?? []) as Api[],
                    (row) => openProjection(c, row),
                  )
                : null
            }
            deps={[JSON.stringify([method?.core, method?.instructions])]}
          />
          <div className="chips sheet-foot">
            {method && (
              <button type="button" onClick={() => openRules(c)}>
                Path-scoped rules · {(method.rules ?? []).length}
              </button>
            )}
            {method?.invariants && (
              <Pill>invariants.json · {method.invariants.lines} ln</Pill>
            )}
          </div>
        </article>
        {method ? (
          <>
            <Conveyor c={c} method={method} />
            <Skills c={c} method={method} />
          </>
        ) : (
          <p className="empty">Method metadata unavailable.</p>
        )}
      </div>
      <div className="mates" hidden={c.pane !== "mates"}>
        {!mates ? (
          <p className="empty">Coordinator probe unavailable.</p>
        ) : hosts.length ? (
          hosts.map((mate) => (
            <MateCard key={mate.host} mate={mate} mates={mates} />
          ))
        ) : (
          <p className="empty">
            No coordinator or mate is declared. Give a host the firstmate or
            second-mate capability in fleet.yaml.
          </p>
        )}
      </div>
    </section>
  );
}
