// Workspace 5: the workshop bench, one dense card per repository.
import { useEffect, useRef, useState } from "react";
import { plural, runTone, shellWord, stamp, words } from "../format";
import { harnessName } from "../vocab";
import {
  catalogCoverage,
  projectHealth,
  projectKinds,
  repoPath,
  scoreTone,
  stageRows,
  type Api,
} from "../console/model";
import { useConsole, type Console } from "../console/store";
import { BrandMark } from "../components/BrandMark";
import { ChipGroup } from "../components/ChipGroup";
import { ContextHubPanel } from "../components/ContextHubPanel";
import { PatchLoopsPanel } from "../components/PatchLoopsPanel";
import { OnDemandContextPanel } from "../components/OnDemandContextPanel";
import { DomainIcon } from "../components/icons";
import {
  Banner,
  Checks,
  Command,
  GaugeRow,
  InfoTip,
  MarkRow,
  Pill,
  Tags,
  Values,
} from "../components/kit";
import { RunAction } from "../components/RunAction";
import { StatusIcon } from "../components/TraceStatus";
import { persist, stored } from "../model";
import { worktreeScan } from "../lib/worktrees";
import { WorktreesPanel } from "./Worktrees";

/** The Projects tab: repos (the bench) or worktrees & changes (P3-2). */
export type ProjectsTab = "repos" | "worktrees";
export const PROJECTS_TAB_KEY = "keel.projects.tab";
const TAB_EVENT = "keel:projects-tab";
const asTab = (value: unknown): ProjectsTab =>
  value === "worktrees" ? "worktrees" : "repos";
// The last tab asked for in this page, so navigation works even when
// storage is denied and Projects mounts after the request.
let requestedTab: ProjectsTab | null = null;
const readTab = (): ProjectsTab =>
  requestedTab ?? asTab(stored(PROJECTS_TAB_KEY, "repos"));

/** Open Projects on its Worktrees tab (from a worker's details). */
export function showWorktrees(c: Console) {
  requestedTab = "worktrees";
  // Persisting is optional; the event carries the destination itself.
  persist(PROJECTS_TAB_KEY, "worktrees");
  window.dispatchEvent(
    new CustomEvent<ProjectsTab>(TAB_EVENT, { detail: "worktrees" }),
  );
  c.close();
  c.show("projects");
}

function catalogInitCommand(repo: unknown, apply: boolean): string {
  const target = shellWord(String(repo || "."));
  return `keel catalog init --repo ${target} ${apply ? "--apply" : "--dry-run"}`;
}
const projectsCommand = "keel projects --json";
const FILTERS: [string, string][] = [
  ["all", "All"],
  ["attention", "Needs attention"],
  ["context_hub", "Context hubs"],
  ["member_repo", "Linked repos"],
  ["unlinked", "No context hub"],
];
const needsAttention = (project: Api) => projectHealth(project)[1] !== "good";
const INACTIVE = ["scratch", "archived"];
const hasCatalog = (project: Api) => catalogCoverage(project)[0] !== "Unlinked";
const lifecycleOf = (project: Api): string =>
  project.catalog?.lifecycle ?? project.lifecycle ?? "unspecified";

const BranchPills = ({
  delivery,
  showWorktrees = true,
}: {
  delivery: Api;
  showWorktrees?: boolean;
}) => (
  <>
    <Pill icon={<DomainIcon name="branch" />}>
      {delivery.branch || "detached"}
    </Pill>
    {delivery.dirty && <Pill tone="warn">Dirty</Pill>}
    {showWorktrees && delivery.worktree_count > 1 && (
      <Pill icon={<DomainIcon name="worktree" />}>
        {plural(delivery.worktree_count, "worktree")}
      </Pill>
    )}
  </>
);

function uniqueStack(delivery: Api): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of delivery.stack ?? []) {
    const text = String(item ?? "").trim();
    if (!text) continue;
    if (delivery.worktree_count > 1 && /^\d+\s+worktrees?$/i.test(text))
      continue;
    if (!seen.has(text)) {
      seen.add(text);
      out.push(text);
    }
  }
  return out;
}

/** What a server proposal means, in plain words. Its codes stay in the tooltip. */
function proposalWords(project: Api, proposal: Api): [string, string] {
  if (proposal.kind === "context_hub")
    return project.kind === "context_hub"
      ? [
          "Finish the context hub",
          `${proposal.detail}. The checklist below shows which ones.`,
        ]
      : [
          "Link this repo to a context hub",
          "Add a line that starts with Context hub: to AGENTS.md or CLAUDE.md.",
        ];
  if (proposal.kind === "stage_0")
    return ["Set up the project basics", `${proposal.detail}.`];
  if (proposal.kind === "docs")
    return ["Fix the project docs", `Found ${proposal.detail}.`];
  return [proposal.title, proposal.detail];
}
const urgency: Record<string, string> = {
  1: "Do first",
  2: "Do next",
  3: "When you can",
};

const CATALOG_SLUG = /^[A-Za-z0-9_-]{1,64}$/;
const canPlanCatalogInit = (c: Console, project: Api): boolean =>
  c.e.session?.interactive === true &&
  typeof project?.name === "string" &&
  CATALOG_SLUG.test(project.name);

function startCatalogInit(c: Console, project: Api) {
  if (canPlanCatalogInit(c, project)) {
    c.plan("catalog.init", { project: project.name });
  } else {
    openCatalogGuide(c, project);
  }
}

function openCatalogGuide(c: Console, project: Api) {
  c.open("Catalog entry", project.name, (current) => {
    const fresh =
      current.e.projects?.projects?.find(
        (entry: Api) => entry.path === project.path,
      ) ?? project;
    if (hasCatalog(fresh))
      return (
        <p className="proj-state">
          <StatusIcon tone="good" />
          {project.name} has a catalog entry.
        </p>
      );
    return (
      <>
        <p>
          A catalog entry is a small file that says who owns this repo and which
          system it belongs to.
        </p>
        <Values
          rows={[
            ["File", "catalog-info.yaml"],
            ["Folder", project.path],
          ]}
        />
        <p className="hint">
          Open Studio directly on loopback to create this file in-app, or run
          the two commands on this machine and check again.
        </p>
        <details className="proj-commands">
          <summary>Show commands</summary>
          <span className="hint">1. Preview the file</span>
          <Command text={catalogInitCommand(project.path, false)} />
          <span className="hint">2. Create it</span>
          <Command text={catalogInitCommand(project.path, true)} />
        </details>
        <RunAction
          label="Check again"
          source="projects"
          command={projectsCommand}
        />
      </>
    );
  });
}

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
            <BrandMark id={agent} size={14} />
            {`Start ${harnessName(agent)} worker`}
          </button>
        ))}
      </Tags>
    </div>
  );
}

export function openProject(c: Console, project: Api) {
  c.open("Project", project.name, (c) => {
    // The open drawer follows a refreshed report.
    project =
      c.e.projects?.projects?.find(
        (entry: Api) => entry.path === project.path,
      ) ?? project;
    const { stage_0: stage, delivery, hub_audit: hub, catalog } = project;
    // An older or partial hub audit may omit either list.
    const hubSections: Api[] = Array.isArray(hub?.sections) ? hub.sections : [];
    const hubMissing: unknown[] = Array.isArray(hub?.missing_sections)
      ? hub.missing_sections.filter(
          (name: unknown) =>
            !hubSections.some((entry: Api) => entry?.section === name),
        )
      : [];
    const [label, tone] = projectKinds[project.kind] ?? [project.kind, ""];
    const [coverage, coverageTone] = catalogCoverage(project);
    const [reason, healthTone] = projectHealth(project);
    const review = delivery.semantic_eval;
    const nested = String(project.name).includes("/");
    const proposals: Api[] = [...(project.proposals ?? [])].sort(
      (a, b) => a.priority - b.priority,
    );
    return (
      <>
        <p className="proj-state">
          <StatusIcon tone={healthTone} />
          {reason}
        </p>
        <Tags>
          {project.kind !== "unlinked" && <Pill tone={tone}>{label}</Pill>}
          {uniqueStack(delivery).map((stack: string) => (
            <Pill key={stack}>{stack}</Pill>
          ))}
        </Tags>
        <Values
          rows={[
            ["Folder", project.path],
            ["Health score", `${project.health_score} of 100`],
            [
              "Worktrees",
              delivery.worktree_count > 1 ? delivery.worktree_count : null,
            ],
            [
              "Instruction file",
              stage.instruction_file
                ? `${stage.instruction_file}, ${stage.instruction_lines} lines`
                : "None",
            ],
          ]}
        />
        <Tags>
          <BranchPills delivery={delivery} showWorktrees={false} />
        </Tags>
        {proposals.length > 0 && <h3>What to improve</h3>}
        {proposals.map((proposal, index) => {
          const [title, detail] = proposalWords(project, proposal);
          return (
            <article key={index} className="card">
              <div className="proj-proposal">
                <h4>{title}</h4>
                <InfoTip
                  label={`About: ${title}`}
                  text={`${proposal.title}. Priority P${proposal.priority}, ${words(proposal.kind)}.${proposal.suggested_skill ? ` Suggested skill: ${proposal.suggested_skill}.` : ""}`}
                />
                <span className="hint">
                  {urgency[proposal.priority] ?? "When you can"}
                </span>
              </div>
              <span className="hint">{detail}</span>
            </article>
          );
        })}
        <h3>
          <DomainIcon name="catalog" className="inline-icon" />
          Catalog entry
        </h3>
        {catalog && (
          <Values
            rows={[
              ["Kind", catalog.kind],
              ["System", catalog.system ?? "–"],
              ["Owner", catalog.owner ?? "–"],
              ["Lifecycle", catalog.lifecycle ?? "–"],
              ["Depends on", catalog.depends_on?.join(", ") || "None"],
            ]}
          />
        )}
        {hasCatalog(project) ? (
          <Tags>
            <Pill tone={coverageTone}>{coverage}</Pill>
          </Tags>
        ) : (
          <>
            <span className="hint">
              No catalog entry yet, so this repo has no listed owner or system.
            </span>
            <RunAction
              label="Create catalog entry"
              icon="catalog"
              onOpen={() => startCatalogInit(c, project)}
              command={catalogInitCommand(project.path, false)}
            />
          </>
        )}
        {project.kind === "context_hub" ? (
          <>
            <h3>
              <DomainIcon name="hub" className="inline-icon" />
              Context hub checklist · {hubSections.length} sections
            </h3>
            <Checks
              className="col"
              rows={hubSections.map(({ section, present }: Api) => [
                section,
                present,
              ])}
            />
            {hubMissing.length > 0 && (
              <span className="hint warn">
                Missing: {hubMissing.map(String).join(", ")}
              </span>
            )}
            {Number(hub?.placeholder_count) > 0 && (
              <span className="hint warn">
                {plural(Number(hub.placeholder_count), "placeholder")}{" "}
                remaining.
              </span>
            )}
          </>
        ) : (
          <>
            <h3>
              <DomainIcon name="hub" className="inline-icon" />
              Context hub
            </h3>
            {project.context_hub ? (
              <Values rows={[["Linked to", project.context_hub]]} />
            ) : (
              <Banner tone="warn" title="Not linked yet">
                A context hub is the shared home for a product family's docs and
                decisions. Agents read it first.
              </Banner>
            )}
          </>
        )}
        <div className="subhead-row">
          <DomainIcon name="check" />
          <h3>Project basics</h3>
          <InfoTip
            label="Project basics"
            text="The Stage 0 foundations: what a repo needs before agents can work in it safely."
          />
        </div>
        <Checks
          className="col"
          rows={[
            ...stageRows(stage),
            ["No duplicate headings", !stage.duplicate_headings],
          ]}
        />
        <div className="subhead-row">
          <DomainIcon name="eval" />
          <h3>Semantic eval</h3>
          <InfoTip
            label="Semantic audit scope"
            text="Evaluates top-level workspace projects after you review what will run."
          />
        </div>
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
          <span className="hint">No cached semantic audit.</span>
        )}
        <button
          type="button"
          className="primary"
          disabled={nested}
          onClick={() => c.plan("project.evaluate", { project: project.name })}
        >
          <DomainIcon name="eval" />
          Run semantic audit
        </button>
        <h3>
          <DomainIcon name="worker" className="inline-icon" />
          Dispatch worker
        </h3>
        <DispatchField c={c} project={project} />
        <h3>Refresh this report</h3>
        <RunAction
          label="Check again"
          source="projects"
          command={projectsCommand}
        />
      </>
    );
  });
}

function ProjectCard({ c, project }: { c: Console; project: Api }) {
  const [details, setDetails] = useState(false);
  const [reason, tone] = projectHealth(project);
  const [label] = projectKinds[project.kind] ?? [project.kind];
  const [leaf, group] = String(project.name).split("/").reverse();
  const { system } = project.catalog ?? {};
  const lifecycle = lifecycleOf(project);
  const stack = uniqueStack(project.delivery);
  const open = () => openProject(c, project);
  return (
    <article className={`proj edge-${tone}`} onClick={open}>
      <StatusIcon tone={tone} />
      <div className="proj-main">
        <button
          type="button"
          className="proj-name"
          onClick={(event) => {
            event.stopPropagation();
            open();
          }}
        >
          <DomainIcon
            name={project.kind === "context_hub" ? "hub" : "repo"}
            className="inline-icon"
          />
          {group && <span className="hint">{group}/</span>}
          {leaf}
        </button>
        <p className={`proj-reason ${tone === "good" ? "" : tone}`}>{reason}</p>
      </div>
      <MarkRow ids={stack} label={`Stack: ${stack.join(", ")}`} />
      {/* Controls on the card act on their own; only the card opens the drawer. */}
      <div className="proj-foot" onClick={(event) => event.stopPropagation()}>
        <button
          type="button"
          className="proj-toggle"
          aria-expanded={details}
          aria-label={`Details for ${project.name}`}
          onClick={() => setDetails(!details)}
        >
          Details
        </button>
        {!hasCatalog(project) && (
          <button
            type="button"
            aria-label={`Create catalog entry for ${project.name}`}
            onClick={() => startCatalogInit(c, project)}
          >
            <DomainIcon name="catalog" />
            Create catalog entry
          </button>
        )}
      </div>
      {details && (
        <div className="proj-details">
          <GaugeRow
            label="Health score"
            value={`${project.health_score} of 100`}
            gauge={{
              ratio: project.health_score / 100,
              tone: scoreTone(project.health_score),
            }}
          />
          <Checks className="col" rows={stageRows(project.stage_0)} />
          <Tags>
            {project.kind !== "unlinked" && <Pill>{label}</Pill>}
            {system && <Pill>{system}</Pill>}
            {lifecycle !== "unspecified" && <Pill>{lifecycle}</Pill>}
            {stack.map((name) => (
              <Pill key={name}>{name}</Pill>
            ))}
            <BranchPills delivery={project.delivery} />
          </Tags>
        </div>
      )}
    </article>
  );
}

/** Three folders, one with a health mark: what Keel looks for. */
const FoldersSketch = () => (
  <svg className="folders-sketch" viewBox="0 0 264 72" aria-hidden="true">
    {[8, 96, 184].map((x) => (
      <path
        key={x}
        className={x === 96 ? "is-found" : undefined}
        d={`M${x} 22a6 6 0 0 1 6-6h18l7 8h27a6 6 0 0 1 6 6v24a6 6 0 0 1-6 6h-52a6 6 0 0 1-6-6z`}
      />
    ))}
    <path className="sketch-accent" d="M121 43L127 49L138 37" />
  </svg>
);

// The server audits this folder unless its report names another one.
const DEFAULT_WORKSPACE = "~/workspace";

function NoProjects({ c }: { c: Console }) {
  const report = c.e.projects;
  if (!report && (c.e.probing || c.e.overviewChecking))
    return <p className="empty">Looking for projects…</p>;
  const folder = String(report?.workspace_root ?? DEFAULT_WORKSPACE).replace(
    /^\/(Users|home)\/[^/]+(?=\/|$)/,
    "~",
  );
  const scoped = Boolean(c.factory && report?.projects?.length);
  return (
    <div className="roster-empty bench-empty">
      <FoldersSketch />
      <h3>
        {scoped
          ? "No projects in this factory"
          : `No projects found in ${folder}`}
      </h3>
      <p>
        Projects shows which repos are ready for agents and what each one needs
        next.
      </p>
      <p>
        {scoped
          ? "None of the repos this factory lists are in the workspace folder."
          : report
            ? "Keel looks for Git repositories in that folder and one level below it. Clone one there, then look again."
            : "Keel could not read that folder. Create it, clone a Git repository into it, then look again."}
      </p>
      <RunAction
        label="Look again"
        source="projects"
        command={projectsCommand}
      />
    </div>
  );
}

/**
 * Projects inside the selected factory, or every project when none is selected.
 * The API reports linked worktrees too; the Worktrees tab covers those.
 */
export function scopedProjects(c: Console): Api[] {
  const scope = c.e.factories.find((factory) => factory.id === c.factory);
  const paths: string[] = [
    ...(scope?.repos ?? []).map(repoPath),
    scope?.context_hub,
  ].filter(Boolean);
  return (c.e.projects?.projects ?? []).filter((project: Api) => {
    const pathStr = String(project.path ?? "");
    if (project.is_linked_worktree === true) return false;
    return (
      !scope ||
      paths.some(
        (path) =>
          project.path === path ||
          pathStr.endsWith(`/${path.replace(/^\.\//, "")}`) ||
          project.name === path,
      )
    );
  });
}

export function ProjectsView() {
  const c = useConsole();
  const [tab, setTabState] = useState<ProjectsTab>(readTab);
  useEffect(() => {
    const sync = (event: Event) =>
      setTabState(
        event instanceof CustomEvent ? asTab(event.detail) : readTab(),
      );
    window.addEventListener(TAB_EVENT, sync);
    return () => window.removeEventListener(TAB_EVENT, sync);
  }, []);
  const setTab = (next: ProjectsTab) => {
    requestedTab = next;
    persist(PROJECTS_TAB_KEY, next);
    setTabState(next);
  };
  const [kind, setKind] = useState("all");
  const [lifecycle, setLifecycle] = useState("all");
  const [inactive, setInactive] = useState(false);
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  const all = scopedProjects(c);
  // Worktrees honour the factory filter exactly as Repos do.
  const worktreeScope = c.factory ? all : undefined;
  const worktreeCount = worktreeScan(c.e, worktreeScope).total;
  const matches = (filter: string) => (project: Api) =>
    filter === "all" ||
    (filter === "attention"
      ? needsAttention(project)
      : project.kind === filter);
  const inactiveCount = all.filter((project) =>
    INACTIVE.includes(lifecycleOf(project)),
  ).length;
  const lifecycles = [...new Set(all.map(lifecycleOf))].sort();
  const shown = all
    .filter(matches(kind))
    .filter(
      (project) =>
        // Scratch and archived work stays off the bench until it is asked for.
        (inactive ||
          INACTIVE.includes(lifecycle) ||
          !INACTIVE.includes(lifecycleOf(project))) &&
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
          <span className="title-with-tip">
            <h2 id="bench-title">Projects</h2>
            <InfoTip
              label="About projects"
              text="The workshop bench: every repo in your workspace, how ready it is for agents, and what to fix first."
            />
          </span>
          <ChipGroup
            role="tablist"
            aria-label="Projects view"
            className="proj-tabs"
          >
            {(
              [
                ["repos", "Repos", all.length],
                ["worktrees", "Worktrees", worktreeCount],
              ] as const
            ).map(([value, label, count]) => (
              <button
                key={value}
                type="button"
                role="tab"
                id={`proj-tab-${value}`}
                aria-controls={`proj-panel-${value}`}
                aria-selected={tab === value}
                tabIndex={tab === value ? 0 : -1}
                onClick={() => setTab(value)}
                onKeyDown={(event) => {
                  if (event.key !== "ArrowRight" && event.key !== "ArrowLeft")
                    return;
                  event.preventDefault();
                  const next = value === "repos" ? "worktrees" : "repos";
                  setTab(next);
                  document.getElementById(`proj-tab-${next}`)?.focus();
                }}
              >
                {label} · {count}
              </button>
            ))}
          </ChipGroup>
          {tab === "repos" && all.length > 0 && (
            <>
              <ChipGroup role="group" aria-label="Filter projects">
                {FILTERS.map(([value, label]) => {
                  const count = all.filter(matches(value)).length;
                  return (
                    (count > 0 || kind === value) && (
                      <button
                        key={value}
                        type="button"
                        aria-pressed={kind === value}
                        onClick={() => setKind(value)}
                      >
                        {label} · {count}
                      </button>
                    )
                  );
                })}
              </ChipGroup>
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
              {inactiveCount > 0 && (
                <button
                  type="button"
                  aria-pressed={inactive}
                  onClick={() => setInactive(!inactive)}
                >
                  Show scratch and archived
                </button>
              )}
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
              <span className="hint" role="status">
                {shown.length === all.length
                  ? plural(all.length, "project")
                  : `${shown.length} of ${plural(all.length, "project")}`}
              </span>
            </>
          )}
        </header>
        {tab === "worktrees" && (
          <div
            className="bench-worktrees scroll"
            role="tabpanel"
            id="proj-panel-worktrees"
            aria-labelledby="proj-tab-worktrees"
          >
            <WorktreesPanel c={c} scope={worktreeScope} />
          </div>
        )}
        <div
          className="bench scroll"
          role="tabpanel"
          id="proj-panel-repos"
          aria-labelledby="proj-tab-repos"
          hidden={tab !== "repos"}
        >
          {shown.map((project) => (
            <ProjectCard
              key={project.path ?? project.name}
              c={c}
              project={project}
            />
          ))}
          {!all.length && <NoProjects c={c} />}
          {all.length > 0 && !shown.length && (
            <p className="empty">No project matches this filter.</p>
          )}
        </div>
      </article>
      <ContextHubPanel active={c.view === "projects"} />
      <PatchLoopsPanel active={c.view === "projects"} />
      <OnDemandContextPanel active={c.view === "projects"} />
    </section>
  );
}
