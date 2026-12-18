// Method's Memory tab: the L0/L1/L2 memory tiers, the recent and large sessions,
// and the drawers they open.
import { useState } from "react";
import { fuzzyMatch } from "../model";
import { mib, plural, stamp } from "../format";
import { harnessName, projectionLabels } from "../vocab";
import { L0_BUDGET_LINES, type Api } from "../console/model";
import { openSession } from "../console/inspectors";
import { useConsole, type Console } from "../console/store";
import { BrandMark } from "../components/BrandMark";
import { DomainIcon } from "../components/icons";
import {
  Bullets,
  GaugeRow,
  InfoTip,
  ListRow,
  Mount,
  Pill,
  SegBar,
  Tags,
  Values,
} from "../components/kit";
import { RunAction } from "../components/RunAction";
import { SecretsHidden } from "../components/TraceStatus";
import { pyramidDiagram } from "../stage/stageEngine";

export function BloatRow({
  session,
  host,
  onGuidance,
}: {
  session: Api;
  host?: string;
  onGuidance?: () => void;
}) {
  return (
    <div className="slug" title={session.project_slug}>
      <Pill tone={session.bloat_level === "red" ? "bad" : "warn"}>
        {mib(session.size_bytes)}
      </Pill>
      {session.is_coordinator && <Pill>Coordinator</Pill>}
      <span>
        {host ? `${host} · ` : ""}
        {String(session.project_slug).replace(/^-(Users|home)-[^-]+-+/, "")}
      </span>
      {onGuidance && (
        <button type="button" className="slug-action" onClick={onGuidance}>
          <DomainIcon name="cleanup" />
          Rotate / Clean
        </button>
      )}
    </div>
  );
}

export function openBloatGuidance(c: Console, session: Api, host?: string) {
  const targetHost = host ?? "local";
  const slug = String(session.project_slug ?? "session");
  c.open("Session bloat", shortSlug(slug), () => (
    <>
      <Tags>
        <Pill tone={session.bloat_level === "red" ? "bad" : "warn"}>
          {mib(session.size_bytes)}
        </Pill>
        <Pill>{targetHost}</Pill>
        {session.is_coordinator && <Pill>Coordinator</Pill>}
      </Tags>
      <Values
        rows={[
          ["Session slug", slug],
          ["Size", mib(session.size_bytes)],
          ["Host", targetHost],
        ]}
      />
      <div className="subhead-row">
        <h3>Recommended actions</h3>
        <InfoTip
          label="Session bloat"
          text={`Oversized logs slow probes. Run safe cleanup on ${targetHost} or rotate old JSONL transcripts.`}
        />
      </div>
      <RunAction
        label="Preview cleanup"
        action="housekeep.safe_reclaim"
        params={{ host: targetHost }}
        command={`keel housekeep --host ${targetHost} --dry-run --json`}
      />
    </>
  ));
}

function shortSlug(slug: string): string {
  return slug.replace(/^-(Users|home)-[^-]+-+/, "") || slug;
}

function instructionRows(method: Api | null) {
  if (!method) return [];
  const rows: { key: string; name: string; lines: number; row: Api }[] = (
    method.instructions ?? []
  )
    .filter((row: Api) => row.present)
    .map((row: Api) => ({
      key: `${row.harness}:${row.template}`,
      name: `${harnessName(row.harness)} · ${row.template}`,
      lines: row.lines,
      row,
    }));
  if (method.core)
    rows.unshift({
      key: "core",
      name: "Shared source · core.md",
      lines: method.core.lines,
      row: { ...method.core, path: "core.md" },
    });
  return rows;
}

function sessionCoverage(sessions: Api | null) {
  return ["claude", "codex", "antigravity"].map((name) => ({
    name,
    label: harnessName(name),
    count: (sessions?.by_harness?.[name]?.count ?? null) as number | null,
    newest: (sessions?.by_harness?.[name]?.newest_utc ?? null) as string | null,
  }));
}

const instructionCheck = {
  label: "Check instruction sizes",
  command: "keel retro hygiene --config fleet.yaml",
};

function openInstruction(c: Console, name: string, key: string) {
  const selected = (method: Api | null) =>
    instructionRows(method).find((item) => item.key === key)?.row;
  c.open("L0 hot instructions", name, (current) => (
    <>
      <InstructionDetails row={selected(current.e.method)} />
      <RunAction
        {...instructionCheck}
        source="method"
        hasResult={(method) => Boolean(selected(method))}
      />
    </>
  ));
}

function InstructionDetails({ row }: { row?: Api }) {
  if (!row) return <p className="hint">Instruction file unavailable.</p>;
  const over = row.lines > L0_BUDGET_LINES;
  return (
    <>
      <Tags>
        <Pill tone={over ? "warn" : "good"}>
          {over
            ? `${row.lines - L0_BUDGET_LINES} lines over budget`
            : "Within budget"}
        </Pill>
        {row.sync_status && (
          <Pill tone={row.sync_status === "drifted" ? "warn" : ""}>
            {projectionLabels[row.sync_status] ?? row.sync_status}
          </Pill>
        )}
      </Tags>
      <Values
        rows={[
          ["Path", row.path],
          ["Lines", `${row.lines} of ${L0_BUDGET_LINES} budget`],
          ["Bytes", row.bytes?.toLocaleString()],
          [
            "Managed markers",
            row.has_managed_markers == null
              ? null
              : row.has_managed_markers
                ? "Found"
                : "Absent",
          ],
        ]}
      />
      {row.headings?.length > 0 && (
        <>
          <h3>Outline</h3>
          <Bullets items={row.headings} />
        </>
      )}
    </>
  );
}

function openVault(c: Console, name: string) {
  c.open("L2 session vault", harnessName(name), (c) => {
    const coverage = sessionCoverage(c.e.sessions).find(
      (entry) => entry.name === name,
    );
    const recent: Api[] = (c.e.sessions?.recent ?? []).filter(
      (session: Api) => session.harness === name,
    );
    return (
      <>
        <Tags>
          <SecretsHidden />
          <Pill>
            {coverage?.count == null
              ? "Count unavailable"
              : plural(coverage.count, "session")}
          </Pill>
        </Tags>
        <Values rows={[["Newest session (UTC)", coverage?.newest]]} />
        {!c.e.sessions && <span className="hint">{c.sessionsNote}</span>}
        <VaultSessions recent={recent} />
      </>
    );
  });
}

/** The ⌘K palette covers every session; the lists here cover recent ones. */
const SearchAllSessions = ({ c }: { c: Console }) => (
  <button
    type="button"
    className="link search-sessions"
    onClick={c.openPalette}
  >
    <span>Search all sessions</span> <kbd>⌘K</kbd>
  </button>
);

function VaultSessions({ recent }: { recent: Api[] }) {
  const c = useConsole();
  const [query, setQuery] = useState("");
  const matches = recent.filter((session) =>
    fuzzyMatch(`${session.session_id} ${session.preview ?? ""}`, query),
  );
  return (
    <>
      {recent.length > 0 && (
        <input
          type="search"
          aria-label="Filter these sessions"
          placeholder="Filter these sessions"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      )}
      <SearchAllSessions c={c} />
      {c.e.sessions && !matches.length && (
        <p role="status" className="hint">
          {recent.length
            ? "No matching sessions."
            : "No recent sessions for this harness."}
        </p>
      )}
      {matches.map((session) => (
        <article key={session.session_id} className="card">
          <h4>{session.session_id}</h4>
          <span className="hint">
            {plural(session.turn_count, "turn")} ·{" "}
            {session.updated_utc ?? "time unknown"}
          </span>
          <span className="hint">{session.preview}</span>
          <button
            type="button"
            onClick={() => openSession(c, session.session_id)}
          >
            Open redacted turns
          </button>
        </article>
      ))}
    </>
  );
}

function openTier(c: Console, tier: string) {
  if (tier === "l2") return openVault(c, "claude");
  const title = tier === "l0" ? "L0 hot instructions" : "L1 skills and retro";
  c.open("Memory funnel", title, (c) => {
    const hygiene = c.e.advise?.backpass_hygiene;
    const method = c.e.advise?.method_and_skills;
    const check = (
      <RunAction
        {...instructionCheck}
        source={tier === "l0" ? ["method", "advise"] : "advise"}
      />
    );
    if (tier === "l0")
      return (
        <>
          <div className="subhead-row">
            <h3>Hot instruction files</h3>
            <InfoTip
              label="L0 budget"
              text={`Instruction files load into every session (${L0_BUDGET_LINES}-line budget).`}
            />
          </div>
          <Values
            rows={instructionRows(c.e.method).map(({ name, lines }) => [
              name,
              `${lines} lines`,
            ])}
          />
          {hygiene && (
            <Values
              rows={[
                ["Oversized instructions", hygiene.oversized_instructions],
              ]}
            />
          )}
          {check}
        </>
      );
    const review: string[] = method?.review_needed_skills ?? [];
    return (
      <>
        <div className="subhead-row">
          <h3>Skill telemetry</h3>
          <InfoTip
            label="L1 skills"
            text="Skills load on demand. Retro telemetry flags high-friction or unused skills."
          />
        </div>
        {(method || hygiene) && (
          <Values
            rows={[
              ["Active", method?.active_skill_count],
              [
                "Review needed",
                method?.review_needed_skill_count ??
                  hygiene?.high_friction_skills,
              ],
              [
                "Dormant",
                method?.dormant_skill_count ?? hygiene?.dormant_skills,
              ],
              [
                "Not seen in sample",
                method?.not_seen_in_sample_count ?? hygiene?.not_seen_in_sample,
              ],
              ["Unused", method?.unused_skill_count ?? hygiene?.unused_skills],
              [
                "Instruction files over budget",
                hygiene?.oversized_instructions,
              ],
            ]}
          />
        )}
        {review.length > 0 && (
          <Tags>
            {review.map((name) => (
              <Pill key={name} tone="warn">
                {name}
              </Pill>
            ))}
          </Tags>
        )}
        {method && hygiene && (
          <details>
            <summary>Details</summary>
            <p className="hint">Counts from the last retro check.</p>
            <Values
              rows={[
                ["L1 skills needing review", hygiene.high_friction_skills],
                ["Dormant skills", hygiene.dormant_skills],
                ["Not seen in sample", hygiene.not_seen_in_sample],
                ["Unused skills", hygiene.unused_skills],
              ]}
            />
          </details>
        )}
        {check}
        <Tags>
          <button
            type="button"
            onClick={() => c.plan("backpass.run", { dry_run: false })}
          >
            Run Retro analysis
          </button>
          <button type="button" onClick={() => c.showPane("skills")}>
            Open the skill heatmap
          </button>
        </Tags>
      </>
    );
  });
}

function skillCoverageKey(skill: Api, isPartial: boolean): string {
  if (typeof skill.coverage_status === "string" && skill.coverage_status) {
    return skill.coverage_status;
  }
  if (skill.health_status === "dormant" && skill.invocations_total === 0) {
    return isPartial ? "not_seen_in_sample" : "unused";
  }
  return String(skill.health_status ?? "unobserved");
}

function MemoryFunnel({ c }: { c: Console }) {
  const method = c.e.method;
  const hygiene = c.e.advise?.backpass_hygiene;
  const rows = instructionRows(method);
  const over = rows.filter(({ lines }) => lines > L0_BUDGET_LINES).length;
  const skills: Api[] = method?.skills ?? [];
  const isPartial = Boolean(method?.telemetry_coverage?.is_partial);
  const tally = (state: string) =>
    skills.filter((skill) => skillCoverageKey(skill, isPartial) === state)
      .length;
  const coverage = sessionCoverage(c.e.sessions);
  const total: number | undefined = c.e.sessions?.total_sessions;
  const scale = L0_BUDGET_LINES * 2;
  const parts = (
    [
      ["active", "Active", "good"],
      ["dormant", "Dormant", "quiet"],
      ["review_needed", "High-friction", "warn"],
      ["not_seen_in_sample", "Not seen in sample", "cool"],
      ["unused", "Unused", "quiet"],
      ["unobserved", "Unobserved", "cool"],
    ] as const
  )
    .map(([state, label, tone]) => ({
      state,
      tone,
      weight: tally(state),
      label: `${label} · ${tally(state)}`,
    }))
    .filter(
      (part) =>
        part.weight > 0 ||
        ["active", "dormant", "review_needed"].includes(part.state),
    );
  const friction = skills.reduce((sum, s) => sum + s.friction_count, 0);
  const calls = skills.reduce((sum, s) => sum + s.invocations_total, 0);
  const most = Math.max(1, ...coverage.map(({ count }) => count ?? 0));
  const tiers = [
    {
      id: "l0",
      name: "L0",
      note: method ? String(rows.length) : "…",
      tone: over ? "warn" : "",
      label: `L0 hot instructions, ${plural(over, "file")} over budget`,
    },
    {
      id: "l1",
      name: "L1",
      note: method ? String(skills.length) : "…",
      label: `L1 skills, ${skills.length} installed`,
    },
    {
      id: "l2",
      name: "L2",
      note: total != null ? total.toLocaleString() : "–",
      label: "L2 verbatim session vault",
    },
  ];
  return (
    <article className="sheet memory-sheet" aria-labelledby="memory-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <h2 id="memory-title">What agents remember</h2>
          <InfoTip
            label="What agents remember"
            text={`L0 instructions load into every session (${L0_BUDGET_LINES}-line budget). L1 skills load on demand. L2 is the redacted session vault. Previously called the memory and retro funnel.`}
          />
        </span>
        <button
          type="button"
          onClick={() => c.plan("backpass.run", { dry_run: false })}
        >
          <DomainIcon name="eval" />
          Run Retro analysis
        </button>
        <span className="hint mono" role="status">
          {!method
            ? "Collecting evidence…"
            : `${plural(rows.length, "instruction file")} · ${plural(skills.length, "skill")} · ${total != null ? plural(total, "session") : "vault unreported"}`}
        </span>
      </header>
      <div className="memory">
        <Mount
          build={() => pyramidDiagram(tiers, (id) => openTier(c, id))}
          deps={[JSON.stringify(tiers)]}
        />
        <section className="tier-col" aria-labelledby="l0-title">
          <h3 id="l0-title">
            <DomainIcon name="l0" className="inline-icon" />
            <span className="tier-tag">L0</span> Hot instructions
          </h3>
          <div className="tier-body">
            {rows.map(({ key, name, lines, row }) => (
              <GaugeRow
                key={key}
                label={name}
                icon={
                  row.harness ? (
                    <BrandMark
                      id={row.harness}
                      size={14}
                      className="inline-icon"
                    />
                  ) : (
                    <DomainIcon name="l0" className="inline-icon" />
                  )
                }
                value={`${lines} / ${L0_BUDGET_LINES} ln`}
                gauge={{
                  ratio: lines / scale,
                  tone:
                    lines >= scale
                      ? "bad"
                      : lines > L0_BUDGET_LINES
                        ? "warn"
                        : "",
                  mark: 0.5,
                }}
                onClick={() => openInstruction(c, name, key)}
              />
            ))}
            {rows.length > 0 && hygiene && (
              <span className="hint mono">
                {plural(hygiene.oversized_instructions, "oversized file")}
              </span>
            )}
            {!rows.length && (
              <span className="hint">
                {method
                  ? "No instruction files found."
                  : "Loading method metadata…"}
              </span>
            )}
          </div>
        </section>
        <section className="tier-col" aria-labelledby="l1-title">
          <h3 id="l1-title">
            <DomainIcon name="l1" className="inline-icon" />
            <span className="tier-tag">L1</span> Skills and retro
          </h3>
          <div className="tier-body">
            {skills.length ? (
              <>
                <SegBar
                  segments={parts}
                  label="Skills by health"
                  onPick={() => c.showPane("skills")}
                />
                <div className="legend-row">
                  {parts.map(({ tone, label }) => (
                    <span key={label}>
                      <i className={`swatch ${tone}`} />
                      {label}
                    </span>
                  ))}
                </div>
                <GaugeRow
                  label="Tool-loop friction"
                  icon={<DomainIcon name="loop" className="inline-icon" />}
                  value={
                    calls
                      ? `${friction} per ${calls.toLocaleString()} calls`
                      : "No sampled invocations"
                  }
                  gauge={{
                    ratio: calls ? friction / calls : 0,
                    tone: friction ? "warn" : "",
                  }}
                  onClick={() => openTier(c, "l1")}
                />
                {hygiene && (
                  <span className="hint mono">
                    Retro · {hygiene.high_friction_skills} L1{" "}
                    {hygiene.high_friction_skills === 1 ? "skill" : "skills"}{" "}
                    needing review ·{" "}
                    {plural(hygiene.dormant_skills, "dormant skill")}
                    {hygiene.not_seen_in_sample > 0
                      ? ` · ${hygiene.not_seen_in_sample} not seen in sample`
                      : hygiene.unused_skills > 0
                        ? ` · ${hygiene.unused_skills} unused`
                        : ""}
                  </span>
                )}
              </>
            ) : (
              <span className="hint">
                {method
                  ? "No installed skills found."
                  : "Loading method metadata…"}
              </span>
            )}
          </div>
        </section>
        <section className="tier-col" aria-labelledby="l2-title">
          <h3 id="l2-title">
            <DomainIcon name="l2" className="inline-icon" />
            <span className="tier-tag">L2</span> Verbatim session vault
          </h3>
          <div className="tier-body">
            {coverage.map(({ name, label, count, newest }) => (
              <GaugeRow
                key={name}
                label={label}
                icon={<BrandMark id={name} size={14} className="inline-icon" />}
                value={
                  count == null
                    ? "–"
                    : `${plural(count, "session")}${newest ? ` · ${newest.slice(0, 10)}` : ""}`
                }
                gauge={{
                  ratio: (count ?? 0) / most,
                  tone: count ? "good" : "",
                }}
                onClick={() => openVault(c, name)}
              />
            ))}
            <Tags>
              <SecretsHidden />
              <span className="hint">
                {c.e.sessions ? "Short previews only" : c.sessionsNote}
              </span>
            </Tags>
          </div>
        </section>
      </div>
    </article>
  );
}

function Sessions({ c }: { c: Console }) {
  const recent: Api[] = c.e.sessions?.recent ?? [];
  const bloated: [Api, string][] = (c.e.mates?.hosts ?? [])
    .flatMap((mate: Api) =>
      (mate.bloated_sessions ?? []).map((session: Api) => [session, mate.host]),
    )
    .sort(
      (a: [Api, string], b: [Api, string]) => b[0].size_bytes - a[0].size_bytes,
    );
  return (
    <article className="sheet sess-sheet" aria-labelledby="sess-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <h2 id="sess-title">Recent and large sessions</h2>
          <InfoTip
            label="Recent and large sessions"
            text="Large session logs slow every check. Red starts at 2 MiB. Previously called L2 sessions."
          />
        </span>
        <SearchAllSessions c={c} />
      </header>
      <div className="sess scroll">
        <div>
          <h3>Recent</h3>
          {recent.map((session) => (
            <ListRow
              key={session.session_id}
              icon={
                <BrandMark
                  id={String(session.harness ?? "")}
                  size={14}
                  className="inline-icon"
                />
              }
              title={`${harnessName(session.harness)} · ${plural(session.turn_count, "turn")}`}
              tag={stamp(session.updated_utc)}
              sub={session.preview || session.session_id}
              onClick={() => openSession(c, session.session_id)}
            />
          ))}
          {!c.e.sessions && <ListRow title={c.sessionsNote} />}
        </div>
        <div>
          <h3>Large · {bloated.length}</h3>
          {bloated.slice(0, 12).map(([session, host], index) => (
            <BloatRow
              key={index}
              session={session}
              host={host}
              onGuidance={() => openBloatGuidance(c, session, host)}
            />
          ))}
          {!bloated.length && (
            <ListRow
              title={
                c.e.mates
                  ? "No session is over 1 MiB."
                  : "Waiting for the coordinator probe…"
              }
            />
          )}
        </div>
      </div>
    </article>
  );
}

export function MethodMemory({ c }: { c: Console }) {
  return (
    <div className="memory-pane" hidden={c.pane !== "memory"}>
      <MemoryFunnel c={c} />
      <Sessions c={c} />
    </div>
  );
}
