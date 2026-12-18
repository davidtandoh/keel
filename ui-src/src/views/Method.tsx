// Workspace 4: rule projection fan, hook gate conveyor, skill heatmap and coordinator hygiene.
import { useState, type ReactNode } from "react";
import { plural, words } from "../format";
import { harnessName, projectionLabels } from "../vocab";
import { grouped, type Api } from "../console/model";
import { useConsole, type Console } from "../console/store";
import { BrandMark } from "../components/BrandMark";
import { ChipGroup } from "../components/ChipGroup";
import { DomainIcon } from "../components/icons";
import {
  Banner,
  Bullets,
  GaugeRow,
  HarnessNames,
  InfoTip,
  Mount,
  Pill,
  Tags,
  Values,
} from "../components/kit";
import { RunAction } from "../components/RunAction";
import { conveyorDiagram, fanDiagram } from "../stage/stageEngine";
import { Impact, TrialList } from "./Impact";
import {
  CommandDetails,
  DIGEST_ONLY_HINT,
  ExperimentsSheet,
  ProposalsHousekeepSheet,
  RetroLedgerSheet,
  tierLabel,
  traceResolvable,
} from "./MethodEvidence";
import { MethodHealth } from "./MethodHealth";
import { Proposals, queueLabel } from "./Proposals";
import { BloatRow, MethodMemory, openBloatGuidance } from "./MethodMemory";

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
  not_seen_in_sample: ["Not seen in sample", ""],
  unobserved: ["Unobserved", ""],
  unused: ["Unused", ""],
};
// Missing collection is distinct from an observed zero.
const SHELVES: [string, string, string[]][] = [
  ["Active", "good", ["active"]],
  ["Review Needed", "warn", ["review_needed"]],
  ["Dormant", "", ["dormant"]],
  ["Not seen in sample", "", ["not_seen_in_sample"]],
  ["Unused", "", ["unused"]],
  ["Unobserved", "", ["unobserved"]],
];
const reviewAdvice: Record<string, string> = {
  review_needed:
    "Review retro flags and recent friction before changing this skill.",
  active: "Continue observing recent invocations and friction.",
  dormant:
    "Check coverage across hosts and harnesses before considering removal.",
  not_seen_in_sample:
    "Not observed within the sampled telemetry window. Broaden host/session sampling before retiring.",
  unused:
    "No invocation in the sampled history. Check other hosts and rare workflows before retiring a skill.",
  unobserved:
    "Collect local history or retro receipts before assessing this skill.",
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
        <span className="hint">No level-two headings.</span>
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
            <span className="hint">
              Set method.path in fleet.yaml to compare projections.
            </span>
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
          <span className="hint">
            {plural(rules.length, "path-scoped rule")} alongside core.
          </span>
          <RunAction
            label="Check again"
            source="method"
            command="keel method --json"
          />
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
        <RunAction
          label="Check again"
          source="method"
          command="keel method --json"
        />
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
            {rule.summary && <span className="hint">{rule.summary}</span>}
            <Values
              rows={[
                [
                  "Paths",
                  rule.globs?.length ? rule.globs.join(", ") : "All paths",
                ],
                [
                  "Harnesses",
                  rule.harnesses?.length ? (
                    <HarnessNames ids={rule.harnesses} />
                  ) : (
                    "—"
                  ),
                ],
              ]}
            />
          </article>
        ))}
      </>
    ) : (
      <span className="hint">No path-scoped rules found.</span>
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
      if (!hooks.length)
        return <span className="hint">No hooks at this stage.</span>;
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
                <span className="hint">
                  Wired for{" "}
                  {hook.wired_harnesses?.length ? (
                    <HarnessNames ids={hook.wired_harnesses} />
                  ) : (
                    "no harness"
                  )}
                </span>
              </article>
            );
          })}
        </>
      );
    },
  );
}

/** Jump to Tracing with one trace selected; older consoles just switch view. */
function inspectTrace(c: Console, traceId: string) {
  if (c.openTrace) c.openTrace(traceId);
  else c.show("flows");
}

function SkillAttribution({ c, name }: { c: Console; name: string }) {
  const rows: Api[] = Array.isArray(c.e.retro?.skill_attributions)
    ? c.e.retro.skill_attributions
    : [];
  const hit = rows.find((row) => row.skill === name);
  if (!hit) return null;
  const traces: string[] = Array.isArray(hit.attributed_trace_ids)
    ? hit.attributed_trace_ids.map(String)
    : [];
  // Prefer explicit resolvable IDs from the row, then the retro payload.
  const resolvable = Array.isArray(hit.resolvable_trace_ids)
    ? hit.resolvable_trace_ids
    : c.e.retro?.resolvable_trace_ids;
  const digestOnly = traces.some((id) => !traceResolvable(id, resolvable));
  const tools: string[] = Array.isArray(hit.top_loop_tools)
    ? hit.top_loop_tools.map(String)
    : [];
  const ratio = Number(hit.friction_ratio);
  return (
    <section aria-label="Attributed traces">
      <div className="subhead-row">
        <h3>Attributed traces &amp; loop tools</h3>
        <InfoTip
          label="Skill attribution"
          text="Traces where this skill was active and the agent looped or failed. Friction ratio compares its loop rate to the skill cohort."
        />
      </div>
      <div className="chip-groups">
        {Number.isFinite(ratio) && (
          <div className="chip-group" role="group" aria-label="Metric">
            <span className="chip-group-label">Metric</span>
            <Tags>
              <Pill tone={ratio > 1 ? "warn" : ""}>
                {ratio.toFixed(1)}× cohort
              </Pill>
            </Tags>
          </div>
        )}
        {hit.remediation_tier && (
          <div className="chip-group" role="group" aria-label="Tier">
            <span className="chip-group-label">Tier</span>
            <Tags>
              <Pill
                tone={hit.remediation_tier === "code_guard" ? "bad" : "warn"}
              >
                {tierLabel(hit.remediation_tier)}
              </Pill>
            </Tags>
          </div>
        )}
        {tools.length > 0 && (
          <div className="chip-group" role="group" aria-label="Loop tools">
            <span className="chip-group-label">Loop tools</span>
            <Tags>
              {tools.map((tool) => (
                <Pill key={tool}>{tool}</Pill>
              ))}
            </Tags>
          </div>
        )}
      </div>
      {traces.length > 0 ? (
        <div className="chips">
          {traces.slice(0, 8).map((id) => {
            const short = id.length > 14 ? `${id.slice(0, 12)}…` : id;
            return traceResolvable(id, resolvable) ? (
              <button
                key={id}
                type="button"
                className="mono"
                aria-label={`Inspect ${id} in Tracing`}
                onClick={() => inspectTrace(c, id)}
              >
                {short} · Inspect in Tracing
              </button>
            ) : (
              <span key={id} className="mono pill" title={DIGEST_ONLY_HINT}>
                {short} · digest only
              </span>
            );
          })}
          {digestOnly && <span className="hint">{DIGEST_ONLY_HINT}</span>}
        </div>
      ) : (
        <span className="hint">No attributed traces in the sample.</span>
      )}
    </section>
  );
}

function openSkill(c: Console, skill: Api, isPartial = false) {
  const list = (items: string[] = []) =>
    items.length ? items.join(", ") : "—";
  const effectiveStatus =
    typeof skill.coverage_status === "string" && skill.coverage_status
      ? skill.coverage_status
      : skill.health_status === "dormant" && skill.invocations_total === 0
        ? isPartial
          ? "not_seen_in_sample"
          : "unused"
        : skill.health_status;
  c.open("Skill", skill.name, (current) => (
    <>
      <Tags>
        <Pill tone={(healthStates[effectiveStatus] ?? ["", ""])[1]}>
          {(healthStates[effectiveStatus] ?? [effectiveStatus])[0]}
        </Pill>
        {skill.scope && <Pill>Scope · {skill.scope}</Pill>}
        {skill.origin && <Pill>Origin · {skill.origin}</Pill>}
        {skill.project && <Pill>Project · {skill.project}</Pill>}
        {(skill.review_flags ?? []).map((flag: string) => (
          <Pill key={flag} tone="warn">
            {words(flag)}
          </Pill>
        ))}
      </Tags>
      {skill.description && <span className="hint">{skill.description}</span>}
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
          ["Scope", skill.scope],
          ["Origin", skill.origin],
          ["Project", skill.project],
          [
            "Observed harnesses",
            skill.harnesses?.length ? (
              <HarnessNames ids={skill.harnesses} />
            ) : (
              "—"
            ),
          ],
          ["Catalog sources", list(skill.sources)],
          ["Trigger phrases", list(skill.triggers)],
        ]}
      />
      <h3>Review recommendation</h3>
      <span className="hint">{reviewAdvice[effectiveStatus]}</span>
      <SkillAttribution c={current} name={skill.name} />
      <div className="subhead-row">
        <h3>Marginal benefit</h3>
        <InfoTip
          label="Does this skill help this model?"
          text="Invocation counts show usage only. Replay the same task 3× with and without this skill under fixed model, permissions, and checks. Missing model or activation evidence is inconclusive."
        />
      </div>
      <TrialList
        trials={current.e.method?.impact?.trials?.filter(
          (t: Api) => t.kind === "skill" && t.component === skill.name,
        )}
      />
    </>
  ));
}

function openCatalog(c: Console, label: string, items: Api[]) {
  c.open("Method catalog", label, () =>
    items.length ? (
      <>
        {items.map((item, index) => (
          <article key={index} className="card">
            <h4>
              {label === "Harness profiles" && item.name && (
                <BrandMark id={String(item.name)} className="inline-icon" />
              )}
              {item.name ?? item.title}
            </h4>
            {item.description && (
              <span className="hint">{item.description}</span>
            )}
            {item.approve_command && (
              <>
                <Tags>
                  <Pill>
                    {item.id} · {item.kind}
                  </Pill>
                </Tags>
                <span className="hint">
                  Ask an agent to approve it, or run the command yourself.
                </span>
                <CommandDetails text={item.approve_command} />
              </>
            )}
          </article>
        ))}
      </>
    ) : (
      <span className="hint">No entries found.</span>
    ),
  );
}

/** One line in place of a diagram that has nothing to draw. */
const DiagramEmpty = ({ children }: { children: ReactNode }) => (
  <p className="hint diagram-empty">{children}</p>
);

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
        <span className="title-with-tip">
          <DomainIcon name="hook" size={16} />
          <h2 id="conveyor-title">Hook gate conveyor</h2>
          <InfoTip
            label="Hook gate conveyor"
            text="Lifecycle hooks per stage. Guards block on exit 2; advisors annotate only."
          />
        </span>
        <div className="chips" role="group" aria-label="Filter hooks">
          {hooks.length > 0 &&
            [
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
                    <span className="hint">
                      {plural(triggers, "trigger entry")} route prompts to
                      skills.
                    </span>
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
      {hooks.length > 0 ? (
        <Mount
          build={() => conveyorDiagram(stages, (stage) => openHooks(c, stage))}
          deps={[JSON.stringify(stages)]}
        />
      ) : (
        <DiagramEmpty>
          No hooks yet. Hooks check an agent's work at each step and can stop a
          risky one.
        </DiagramEmpty>
      )}
    </article>
  );
}

const SHELF_COLLAPSE_LIMIT = 20;

function Skills({
  c,
  method,
  pakConfigured,
}: {
  c: Console;
  method: Api;
  pakConfigured: boolean;
}) {
  const [query, setQuery] = useState("");
  const [scopeFilter, setScopeFilter] = useState("all");
  const [originFilter, setOriginFilter] = useState("all");
  const [expandedShelves, setExpandedShelves] = useState<
    Record<string, boolean>
  >({});
  const needle = query.trim().toLowerCase();
  const coverage = method.telemetry_coverage;
  const isPartial = Boolean(coverage?.is_partial);
  const all: Api[] = (method.skills ?? []).map((skill: Api) => {
    const resolved =
      typeof skill.coverage_status === "string" && skill.coverage_status
        ? skill.coverage_status
        : skill.health_status === "dormant" && skill.invocations_total === 0
          ? isPartial
            ? "not_seen_in_sample"
            : "unused"
          : skill.health_status;
    return { ...skill, coverage_status: resolved };
  });
  const scopes = [
    ...new Set(
      all
        .map((s) => s.scope)
        .filter((v): v is string => typeof v === "string" && Boolean(v)),
    ),
  ];
  const origins = [
    ...new Set(
      all
        .map((s) => s.origin)
        .filter((v): v is string => typeof v === "string" && Boolean(v)),
    ),
  ];
  const visible = all.filter(
    (skill) =>
      (scopeFilter === "all" || skill.scope === scopeFilter) &&
      (originFilter === "all" || skill.origin === originFilter),
  );
  const hit = (skill: Api) =>
    Boolean(needle) &&
    [
      skill.name,
      skill.description ?? "",
      skill.project ?? "",
      ...(skill.triggers ?? []),
    ].some((text: string) => text.toLowerCase().includes(needle));
  const matches = visible.filter(hit).length;
  const catalog: [string, Api[]][] = [
    ["Playbooks", method.playbooks ?? []],
    ["Stack packs", method.packs ?? []],
    ["Subagents", method.subagents ?? []],
    ["Harness profiles", method.harness_profiles ?? []],
  ];
  const visibleCatalog = pakConfigured
    ? catalog
    : catalog.filter(([, items]) => items.length > 0);
  const hasNotSeen = visible.some(
    (s) => s.coverage_status === "not_seen_in_sample",
  );
  const hasUnused = visible.some((s) => s.coverage_status === "unused");
  const hasUnobserved = visible.some((s) => s.coverage_status === "unobserved");
  const activeShelves = SHELVES.filter(([label]) => {
    if (label === "Not seen in sample") return isPartial || hasNotSeen;
    if (label === "Unused") return !isPartial || hasUnused;
    if (label === "Unobserved")
      return hasUnobserved || (!isPartial && !hasNotSeen);
    return true;
  });
  return (
    <article className="sheet sheet-wide" aria-labelledby="skills-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="l1" size={16} />
          <h2 id="skills-title">Skill heatmap</h2>
          <InfoTip
            label="Skill heatmap"
            text="Tiles shade by 30-day invocations across active, review-needed, dormant, and unobserved shelves."
          />
        </span>
        {coverage?.summary && (
          <Pill tone={isPartial ? "warn" : "good"}>{coverage.summary}</Pill>
        )}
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
        <span className="hint mono" role="status">
          {needle
            ? `${matches} of ${plural(visible.length, "skill")} match`
            : plural(visible.length, "skill")}
        </span>
        {scopes.length > 0 && (
          <div className="chips" role="group" aria-label="Filter by scope">
            {["all", ...scopes].map((value) => (
              <button
                key={value}
                type="button"
                aria-pressed={scopeFilter === value}
                onClick={() => setScopeFilter(value)}
              >
                {value === "all" ? "All scopes" : words(value)}
              </button>
            ))}
          </div>
        )}
        {origins.length > 0 && (
          <div className="chips" role="group" aria-label="Filter by origin">
            {["all", ...origins].map((value) => (
              <button
                key={value}
                type="button"
                aria-pressed={originFilter === value}
                onClick={() => setOriginFilter(value)}
              >
                {value === "all" ? "All origins" : words(value)}
              </button>
            ))}
          </div>
        )}
        <div className="chips">
          {visibleCatalog.map(([label, items]) => (
            <button
              key={label}
              type="button"
              onClick={() => openCatalog(c, label, items)}
            >
              {label} · {items.length}
            </button>
          ))}
          {pakConfigured ? (
            <button
              type="button"
              onClick={() =>
                c.open("Method", "Method proposals", (current) => (
                  <Proposals report={current.e.method?.proposals} />
                ))
              }
            >
              Method proposals · {queueLabel(method.proposals)}
            </button>
          ) : (
            c.openSetupHub && (
              <button type="button" onClick={() => c.openSetupHub?.("method")}>
                Connect Method Kit
              </button>
            )
          )}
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
      {visible.length ? (
        <div className="shelves scroll">
          {activeShelves.map(([label, tone, states]) => {
            const rows = visible
              .filter((skill) => states.includes(skill.coverage_status))
              .sort((a, b) => b.invocations_30d - a.invocations_30d);
            const expanded = Boolean(expandedShelves[label]);
            const shownRows =
              expanded || rows.length <= SHELF_COLLAPSE_LIMIT
                ? rows
                : rows.slice(0, SHELF_COLLAPSE_LIMIT);
            return (
              <section key={label} className={`shelf ${tone}`}>
                <h3>
                  {label}
                  <span className="mono">{rows.length}</span>
                </h3>
                <div className="shelf-tiles">
                  {shownRows.map((skill) => {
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
                    const meta = [skill.scope, skill.origin, skill.project]
                      .filter(Boolean)
                      .join(" · ");
                    return (
                      <button
                        key={`${skill.name}:${skill.project ?? ""}:${skill.scope ?? ""}`}
                        type="button"
                        className={`skill heat-${heat} ${hit(skill) ? "is-match" : needle ? "is-dim" : ""}`}
                        title={`${skill.name} · ${uses} uses in 30 days${meta ? ` · ${meta}` : ""}`}
                        onClick={() => openSkill(c, skill, isPartial)}
                      >
                        {skill.name}
                      </button>
                    );
                  })}
                  {!rows.length && <span className="hint">None</span>}
                </div>
                {rows.length > SHELF_COLLAPSE_LIMIT && (
                  <button
                    type="button"
                    className="shelf-toggle"
                    onClick={() =>
                      setExpandedShelves((prev) => ({
                        ...prev,
                        [label]: !prev[label],
                      }))
                    }
                  >
                    {expanded
                      ? "Show fewer"
                      : `Show all ${rows.length} (${rows.length - SHELF_COLLAPSE_LIMIT} more)`}
                  </button>
                )}
              </section>
            );
          })}
        </div>
      ) : (
        <DiagramEmpty>
          {all.length
            ? "No skills match these filters."
            : "No skills yet. Skills teach your agents a task once, and this map shows which ones get used."}
        </DiagramEmpty>
      )}
    </article>
  );
}

const severities: Record<string, [string, string]> = {
  urgent: ["Urgent", "bad"],
  warning: ["Warning", "warn"],
  info: ["Info", ""],
};

/** Advice that reads as a sentence stays prose; a command waits behind a click. */
const NextStep = ({ hint }: { hint: string }) =>
  /^[A-Z][a-z]+ /.test(hint) ? (
    <p className="hint">{hint}</p>
  ) : (
    <CommandDetails text={hint} />
  );

function MateCard({ c, mate, mates }: { c: Console; mate: Api; mates: Api }) {
  const recs = grouped(
    ((mates.recommendations ?? []) as Api[]).filter(
      (rec) => rec.host === mate.host,
    ),
    (rec) => rec.kind + rec.severity,
  ).sort(
    (a, b) => Number(b.severity === "urgent") - Number(a.severity === "urgent"),
  );
  const sessions: Api[] = mate.bloated_sessions ?? [];
  return (
    <article className="sheet">
      <header className="sheet-head">
        <h2>
          <BrandMark id="firstmate" className="inline-icon" />
          {mate.host}
        </h2>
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
            <span>
              The {mate.floor_min_percent}% floor lacks fresh sign-in evidence.
            </span>
            <RunAction
              label="Check again"
              source="mates"
              command={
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
        <div className="subhead-row">
          <GaugeRow
            label="AGENTS.md"
            value={`${Math.round(mate.agents_md_bytes / 1024)} KiB / 12 KiB · ${mate.agents_md_lines} ln`}
            gauge={{
              ratio: mate.agents_md_bytes / (AGENTS_BUDGET_BYTES * 2),
              tone: mate.oversized_agents_md ? "bad" : "",
              mark: 0.5,
            }}
          />
          <InfoTip
            label="AGENTS.md budget"
            text="Target ≤ 12 KiB and ≤ 150 lines; loaded on every coordinator turn."
          />
        </div>
        {mate.oversized_agents_md && (
          <span className="hint bad">Over 12 KiB or 150 line budget.</span>
        )}
        <div className="subhead-row">
          <h3>Bloated sessions · {sessions.length}</h3>
          <InfoTip
            label="Session bloat thresholds"
            text="Amber from 1 MiB, red from 2 MiB."
          />
        </div>
        {sessions.slice(0, 5).map((session, index) => (
          <BloatRow
            key={index}
            session={session}
            host={mate.host}
            onGuidance={() => openBloatGuidance(c, session, mate.host)}
          />
        ))}
        {sessions.length > 5 && (
          <details>
            <summary>{sessions.length - 5} more</summary>
            {sessions.slice(5).map((session, index) => (
              <BloatRow
                key={index}
                session={session}
                onGuidance={() => openBloatGuidance(c, session, mate.host)}
              />
            ))}
          </details>
        )}
        {!sessions.length && (
          <span className="hint">No session over 1 MiB.</span>
        )}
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
              <span className="hint">{rec.detail}</span>
              {rec.command_hint && <NextStep hint={rec.command_hint} />}
            </article>
          );
        })}
        {!recs.length && <span className="hint">None</span>}
      </div>
    </article>
  );
}

/** One lead agent, three it hands work to. */
const CoordinatorSketch = () => (
  <svg className="method-sketch" viewBox="0 0 260 112" aria-hidden="true">
    <path
      className="sketch-wire"
      d="M130 42V74M45 74V66Q45 58 53 58H207Q215 58 215 66V74"
    />
    <rect
      className="sketch-card is-lead"
      x="90"
      y="6"
      width="80"
      height="36"
      rx="9"
    />
    <circle className="sketch-lead" cx="106" cy="24" r="4.5" />
    <rect className="sketch-fill" x="118" y="21" width="38" height="6" rx="3" />
    {[10, 95, 180].map((x) => (
      <g key={x} transform={`translate(${x} 74)`}>
        <rect className="sketch-card" width="70" height="32" rx="9" />
        <circle className="sketch-dot" cx="15" cy="16" r="4" />
        <rect
          className="sketch-track"
          x="26"
          y="13.5"
          width="30"
          height="5"
          rx="2.5"
        />
      </g>
    ))}
  </svg>
);

function NoCoordinator({ c }: { c: Console }) {
  return (
    <div className="method-empty">
      <CoordinatorSketch />
      <h3>No coordinator yet</h3>
      <p>
        A coordinator is one lead agent that hands out work to your other agents
        and keeps them on track.
      </p>
      <button
        type="button"
        className="primary"
        onClick={() => c.show("machines")}
      >
        <DomainIcon name="host" />
        Choose a machine
      </button>
      <details>
        <summary>Show details</summary>
        <p>
          Pick the machine that will run it, then add <code>firstmate</code>{" "}
          (lead) or <code>second-mate</code> (helper) to that machine's{" "}
          <code>capabilities</code> in <code>fleet.yaml</code>.
        </p>
      </details>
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
  const pakConfigured = Boolean(
    method?.pak_configured === true ||
    (method &&
      method.pak_configured !== false &&
      (Boolean(method.core) ||
        (method.playbooks?.length ?? 0) > 0 ||
        (method.packs?.length ?? 0) > 0 ||
        Boolean(method.proposals?.snapshot))),
  );
  const tracingConfigured =
    Boolean(c.e.shell?.topology?.tracing) &&
    c.e.tracing?.status !== "unconfigured";
  return (
    <section
      id="method"
      className="view view-method"
      aria-label="Method"
      hidden={c.view !== "method"}
    >
      <div className="subbar">
        <ChipGroup role="group" aria-label="Method views">
          <button
            type="button"
            aria-pressed={c.pane === "skills"}
            onClick={() => c.showPane("skills")}
          >
            <DomainIcon name="l1" />
            Method &amp; Skills
          </button>
          <button
            type="button"
            aria-pressed={c.pane === "memory"}
            onClick={() => c.showPane("memory")}
          >
            <DomainIcon name="l2" />
            Memory
          </button>
          <button
            type="button"
            aria-pressed={c.pane === "mates"}
            onClick={() => c.showPane("mates")}
          >
            <BrandMark id="firstmate" size={14} />
            Coordinator
          </button>
        </ChipGroup>
        <MethodHealth slo={c.e.slo} />
        <button
          type="button"
          className="chip"
          onClick={() =>
            c.open("Method", "Method impact", (current) => (
              <Impact impact={current.e.method?.impact} />
            ))
          }
        >
          Method impact ·{" "}
          {method?.impact?.metrics_ms?.first_message
            ? (method.impact.metrics_ms.first_message.p95 / 1000).toFixed(1) +
              " s p95"
            : plural(method?.impact?.trials?.length ?? 0, "trial")}
        </button>
        <div className="chips" role="group" aria-label="Guarded actions">
          {tracingConfigured ? (
            <button type="button" onClick={() => c.plan("tracing.canary")}>
              <DomainIcon name="trace" />
              Send test trace
            </button>
          ) : (
            c.openSetupHub && (
              <button type="button" onClick={() => c.openSetupHub?.("tracing")}>
                Setup Tracing
              </button>
            )
          )}
          <button type="button" onClick={() => c.plan("component.check_pins")}>
            <DomainIcon name="check" />
            Verify Component Pins
          </button>
        </div>
      </div>
      <div className="method-grid" hidden={c.pane !== "skills"}>
        <RetroLedgerSheet
          retro={c.e.retro ?? null}
          onPlan={c.plan}
          onInspect={(id) => inspectTrace(c, id)}
        />
        <ExperimentsSheet evidence={c.e.methodEvidence} />
        <ProposalsHousekeepSheet
          evidence={c.e.methodEvidence}
          housekeep={c.e.housekeep}
        />
        <article className="sheet" aria-labelledby="fan-title">
          <header className="sheet-head">
            <span className="title-with-tip">
              <DomainIcon name="rule" size={16} />
              <h2 id="fan-title">Rule projection fan</h2>
              <InfoTip
                label="Rule projection fan"
                text="Tracks how shared core.md instructions project to each harness file and highlights drift."
              />
            </span>
            <span className="hint mono" role="status">
              {method
                ? `${method.cached ? "Cached" : "Updated"} · ${(method.telemetry_sources ?? []).length ? "sampled local history" : "no local history"}`
                : "Loading method metadata…"}
            </span>
          </header>
          {method && !method.instructions?.length ? (
            <DiagramEmpty>
              No instruction files yet. Shared rules will fan out from here to
              each agent.
            </DiagramEmpty>
          ) : (
            <Mount
              build={() =>
                method
                  ? fanDiagram(
                      method.core,
                      (method.instructions ?? []) as Api[],
                      (row) => openProjection(c, row),
                      { optionalCore: !pakConfigured },
                    )
                  : null
              }
              deps={[
                JSON.stringify([method?.core, method?.instructions]),
                pakConfigured,
              ]}
            />
          )}
          <div className="chips sheet-foot">
            {method && (
              <button type="button" onClick={() => openRules(c)}>
                <DomainIcon name="rule" />
                Path-scoped rules · {(method.rules ?? []).length}
              </button>
            )}
            {!pakConfigured && !method?.core && c.openSetupHub && (
              <button type="button" onClick={() => c.openSetupHub?.("method")}>
                Connect Method Kit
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
            <Skills c={c} method={method} pakConfigured={pakConfigured} />
          </>
        ) : (
          <p className="empty">Method metadata unavailable.</p>
        )}
      </div>
      <MethodMemory c={c} />
      <div className="mates" hidden={c.pane !== "mates"}>
        {!mates ? (
          <p className="empty">Coordinator probe unavailable.</p>
        ) : hosts.length ? (
          hosts.map((mate) => (
            <MateCard key={mate.host} c={c} mate={mate} mates={mates} />
          ))
        ) : (
          <NoCoordinator c={c} />
        )}
      </div>
    </section>
  );
}
