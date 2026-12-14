// Workspace 5: the workshop bench, one dense card per repository.
import { useRef, useState } from "react";
import { plural, runTone, stamp, words } from "../format";
import { harnessName } from "../vocab";
import {
  catalogCoverage,
  needsAttention,
  projectKinds,
  repoPath,
  scoreTone,
  stageRows,
  type Api,
} from "../console/model";
import { useConsole, type Console } from "../console/store";
import {
  Banner,
  Checks,
  Command,
  copyText,
  GaugeRow,
  Pill,
  Tags,
  Values,
} from "../components/kit";

const CATALOG_INIT = "keel catalog init";
const FILTERS: [string, string][] = [
  ["all", "All"],
  ["context_hub", "Context Hubs"],
  ["member_repo", "Member Repos"],
  ["unlinked", "Unlinked"],
  ["attention", "Needs Attention"],
];
const lifecycleOf = (project: Api): string =>
  project.catalog?.lifecycle ?? project.lifecycle ?? "unspecified";

const BranchPills = ({ delivery }: { delivery: Api }) => (
  <>
    <Pill>{delivery.branch || "detached"}</Pill>
    {delivery.dirty && <Pill tone="warn">Dirty</Pill>}
    {delivery.worktree_count > 1 && (
      <Pill>{plural(delivery.worktree_count, "worktree")}</Pill>
    )}
  </>
);

function DispatchField({ c, project }: { c: Console; project: Api }) {
  const prompt = useRef<HTMLTextAreaElement>(null);
  return (
    <div className="field">
      <textarea
        ref={prompt}
        maxLength={4000}
        name="worker-prompt"
        placeholder="Prompt for the headless worker"
        aria-label="Worker prompt"
      />
      <Tags>
        {["codex", "claude"].map((agent) => (
          <button
            key={agent}
            type="button"
            onClick={() => {
              const text = prompt.current?.value.trim();
              // A worker dispatch needs an agent, this checkout and a prompt.
              if (text)
                c.plan("job.dispatch", {
                  agent,
                  cwd: project.path,
                  prompt: text,
                });
              else prompt.current?.focus();
            }}
          >
            Dispatch {harnessName(agent)} Worker (Plan → Confirm)
          </button>
        ))}
      </Tags>
    </div>
  );
}

export function openProject(c: Console, project: Api) {
  c.open("Project inspector", project.name, (c) => {
    const { stage_0: stage, delivery, hub_audit: hub, catalog } = project;
    const [label, tone] = projectKinds[project.kind] ?? [project.kind, ""];
    const [coverage, coverageTone] = catalogCoverage(project);
    const review = delivery.semantic_eval;
    const nested = String(project.name).includes("/");
    const proposals: Api[] = [...(project.proposals ?? [])].sort(
      (a, b) => a.priority - b.priority,
    );
    return (
      <>
        <Tags>
          <Pill tone={tone}>{label}</Pill>
          <Pill tone={scoreTone(project.health_score)}>
            Health {project.health_score}
          </Pill>
          {(delivery.stack ?? []).map((stack: string) => (
            <Pill key={stack}>{stack}</Pill>
          ))}
        </Tags>
        <Values
          rows={[
            ["Path", project.path],
            [
              "Instruction file",
              stage.instruction_file
                ? `${stage.instruction_file} · ${stage.instruction_lines} lines`
                : "None",
            ],
          ]}
        />
        <Tags>
          <BranchPills delivery={delivery} />
        </Tags>
        <h3>Catalog</h3>
        <Tags>
          <Pill tone={coverageTone}>{coverage}</Pill>
        </Tags>
        {catalog ? (
          <Values
            rows={[
              ["Kind", catalog.kind],
              ["System", catalog.system ?? "–"],
              ["Owner", catalog.owner ?? "–"],
              ["Lifecycle", catalog.lifecycle ?? "–"],
              ["Depends on", catalog.depends_on?.join(", ") || "None"],
            ]}
          />
        ) : (
          <>
            <p className="hint">
              No catalog entity describes this repository. Preview one with the
              command below.
            </p>
            <Command text={CATALOG_INIT} />
          </>
        )}
        {project.kind === "context_hub" ? (
          <>
            <h3>Context hub checklist · {hub.sections.length} sections</h3>
            <Checks
              className="col"
              rows={hub.sections.map(({ section, present }: Api) => [
                section,
                present,
              ])}
            />
            {hub.placeholder_count > 0 && (
              <p className="hint warn">
                {plural(hub.placeholder_count, "placeholder")} still to fill.
              </p>
            )}
          </>
        ) : (
          <>
            <h3>Context hub pointer</h3>
            {project.context_hub ? (
              <Values rows={[["Context hub:", project.context_hub]]} />
            ) : (
              <Banner tone="warn" title="No Context hub: pointer">
                Add a line that starts with Context hub: to AGENTS.md or
                CLAUDE.md, naming the product family's hub.
              </Banner>
            )}
          </>
        )}
        <h3>Stage 0 foundations</h3>
        <Checks
          className="col"
          rows={[
            ...stageRows(stage),
            ["no duplicate headings", !stage.duplicate_headings],
          ]}
        />
        <h3>Proposals · {proposals.length}</h3>
        {proposals.map((proposal, index) => (
          <article key={index} className="card">
            <Tags>
              <Pill>P{proposal.priority}</Pill>
              <Pill>{words(proposal.kind)}</Pill>
              <Pill tone="good">skill · {proposal.suggested_skill}</Pill>
            </Tags>
            <h4>{proposal.title}</h4>
            <p className="hint">{proposal.detail}</p>
          </article>
        ))}
        {!proposals.length && (
          <p className="hint">No deterministic proposals.</p>
        )}
        <h3>Semantic eval</h3>
        {review ? (
          <>
            <Tags>
              <Pill tone={runTone(review.status ?? "")}>
                {review.status ?? "cached"}
              </Pill>
              {review.agent && <Pill>{review.agent}</Pill>}
              <Pill>{stamp(review.created_utc)}</Pill>
            </Tags>
            <pre className="log">
              {typeof review.summary === "string"
                ? review.summary
                : JSON.stringify(review, null, 1)}
            </pre>
          </>
        ) : (
          <p className="hint">No cached semantic audit for this project.</p>
        )}
        <button
          type="button"
          className="primary"
          disabled={nested}
          onClick={() => c.plan("project.evaluate", { project: project.name })}
        >
          Run Semantic Audit (Plan → Confirm)
        </button>
        {nested && (
          <p className="hint">
            The audit action accepts top-level workspace projects only.
          </p>
        )}
        <h3>Dispatch worker</h3>
        <DispatchField c={c} project={project} />
        <h3>Check from the CLI</h3>
        <Command text="keel projects --json" />
      </>
    );
  });
}

function CopyInit() {
  const [state, setState] = useState("Copy");
  return (
    <span className="command catalog-init">
      <code>{CATALOG_INIT}</code>
      <button
        type="button"
        aria-label={`Copy ${CATALOG_INIT}`}
        onClick={async (event) => {
          event.stopPropagation();
          setState((await copyText(CATALOG_INIT)) ? "Copied" : "Select text");
        }}
      >
        {state}
      </button>
    </span>
  );
}

/** Projects inside the selected factory, or every project when none is selected. */
export function scopedProjects(c: Console): Api[] {
  const scope = c.e.factories.find((factory) => factory.id === c.factory);
  const paths: string[] = [
    ...(scope?.repos ?? []).map(repoPath),
    scope?.context_hub,
  ].filter(Boolean);
  return (c.e.projects?.projects ?? []).filter(
    (project: Api) =>
      !scope ||
      paths.some(
        (path) =>
          project.path === path ||
          String(project.path).endsWith(`/${path.replace(/^\.\//, "")}`) ||
          project.name === path,
      ),
  );
}

export function ProjectsView() {
  const c = useConsole();
  const [kind, setKind] = useState("all");
  const [lifecycle, setLifecycle] = useState("all");
  const [inactive, setInactive] = useState(false);
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  const all = scopedProjects(c);
  const matches = (filter: string) => (project: Api) =>
    filter === "all" ||
    (filter === "attention"
      ? needsAttention(project)
      : project.kind === filter);
  const lifecycles = [...new Set(all.map(lifecycleOf))].sort();
  const shown = all
    .filter(matches(kind))
    .filter(
      (project) =>
        // Scratch and archived work stays off the bench until it is asked for.
        (inactive ||
          ["scratch", "archived"].includes(lifecycle) ||
          !["scratch", "archived"].includes(lifecycleOf(project))) &&
        (lifecycle === "all" || lifecycleOf(project) === lifecycle),
    )
    .filter(
      (project) =>
        !needle ||
        `${project.name} ${(project.delivery.stack ?? []).join(" ")} ${project.delivery.branch ?? ""}`
          .toLowerCase()
          .includes(needle),
    )
    .sort(
      (a, b) =>
        Number(b.kind === "context_hub") - Number(a.kind === "context_hub") ||
        String(a.name).localeCompare(b.name),
    );
  return (
    <section
      id="projects"
      className="view view-projects"
      aria-label="Projects"
      hidden={c.view !== "projects"}
    >
      <article className="sheet" aria-labelledby="bench-title">
        <header className="sheet-head">
          <h2 id="bench-title">Workshop bench</h2>
          <div className="chips" role="group" aria-label="Filter projects">
            {FILTERS.map(([value, label]) => (
              <button
                key={value}
                type="button"
                aria-pressed={kind === value}
                onClick={() => setKind(value)}
              >
                {label} · {all.filter(matches(value)).length}
              </button>
            ))}
          </div>
          <select
            aria-label="Lifecycle"
            value={lifecycle}
            onChange={(event) => setLifecycle(event.target.value)}
          >
            <option value="all">All lifecycles</option>
            {lifecycles.map((value) => (
              <option key={value}>{value}</option>
            ))}
          </select>
          <button
            type="button"
            aria-pressed={inactive}
            onClick={() => setInactive(!inactive)}
          >
            Show scratch and archived
          </button>
          <label className="sr-only" htmlFor="bench-search">
            Filter projects
          </label>
          <input
            id="bench-search"
            type="search"
            placeholder="Filter projects"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
          <p className="hint mono" role="status">
            {c.e.projects
              ? `${shown.length} of ${plural(all.length, "repo")} · ${plural(c.e.projects.hubs ?? 0, "context hub")}`
              : c.e.probing
                ? "Auditing workspace…"
                : "No workspace audit"}
          </p>
        </header>
        <div className="bench scroll">
          {shown.map((project) => {
            const [label, tone] = projectKinds[project.kind] ?? [
              project.kind,
              "",
            ];
            const [leaf, group] = String(project.name).split("/").reverse();
            const { system } = project.catalog ?? {};
            const [coverage, coverageTone] = catalogCoverage(project);
            const open = () => openProject(c, project);
            return (
              <article
                key={project.path ?? project.name}
                className={`proj edge-${scoreTone(project.health_score)}`}
                onClick={open}
              >
                <span className="row-top">
                  <button
                    type="button"
                    className="proj-name"
                    onClick={(event) => {
                      event.stopPropagation();
                      open();
                    }}
                  >
                    {group && <span className="hint">{group}/</span>}
                    {leaf}
                  </button>
                  <Tags>
                    <Pill tone={tone}>{label}</Pill>
                    {system && <Pill>{system}</Pill>}
                    {lifecycleOf(project) !== "unspecified" && (
                      <Pill>{lifecycleOf(project)}</Pill>
                    )}
                  </Tags>
                </span>
                <GaugeRow
                  label="Health"
                  value={`${project.health_score} / 100`}
                  gauge={{
                    ratio: project.health_score / 100,
                    tone: scoreTone(project.health_score),
                  }}
                />
                <Tags>
                  {(project.delivery.stack ?? []).map((stack: string) => (
                    <Pill key={stack}>{stack}</Pill>
                  ))}
                  <BranchPills delivery={project.delivery} />
                </Tags>
                <Checks className="leds" rows={stageRows(project.stage_0)} />
                <Tags className="coverage">
                  {coverage !== label && (
                    <Pill tone={coverageTone}>{coverage}</Pill>
                  )}
                  {coverage === "Unlinked" && <CopyInit />}
                </Tags>
              </article>
            );
          })}
          {!shown.length && (
            <p className="empty">
              {c.e.projects
                ? "No project matches this filter."
                : c.e.probing
                  ? "Auditing workspace…"
                  : "Workspace audit unavailable."}
            </p>
          )}
        </div>
      </article>
    </section>
  );
}
