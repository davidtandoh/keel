// Workspace 3: sign-in health, the tool dot matrix, hygiene, the factory stack and schedules.
import { useEffect, useMemo, useRef, useState } from "react";
import {
  cronFirings,
  plural,
  shellWord,
  short,
  storage,
  words,
} from "../format";
import { componentNames, harnessName, layerNames } from "../vocab";
import {
  adapterCommand,
  authStates,
  declaredHosts,
  driftCells,
  stackEntries,
  statusCommand,
  toolLabel,
  toolMatrix,
  windowSummary,
  type Api,
} from "../console/model";
import { useConsole, type Console } from "../console/store";
import {
  Bullets,
  Command,
  copyText,
  Mount,
  Pill,
  SegBar,
  Tags,
  Values,
} from "../components/kit";
import {
  escapementDiagram,
  Motion,
  stackDiagram,
  type EscapementModel,
} from "../stage/stageEngine";

const authAdvice: Record<string, string> = {
  signed_in: "Fresh sign-in evidence. Nothing to do.",
  keychain_locked:
    "The credential store refused a silent read. Unlock it once from a terminal on that host.",
  refresh_required:
    "Signed in, but the short-lived OAuth access token expired. Run the CLI once on that host to refresh it without re-logging in.",
  sign_in_required:
    "The profile has no valid credentials. Sign in again on that host.",
  stale:
    "Quota evidence is stale, so the quota floor cannot be trusted until it refreshes.",
  missing_profile:
    "The declared profile directory does not exist on that host.",
  unavailable: "The quota probe did not answer on that host.",
};
const profileFlags = (profile: Api): string[] =>
  [
    profile.pak_drifted ? "PAK drift" : null,
    profile.path_drift ? "Path drift" : null,
    profile.trace_aligned ? null : "Trace unaligned",
  ].filter((flag): flag is string => Boolean(flag));

function openAccount(c: Console, profile: Api) {
  const [label, tone] =
    authStates[profile.auth_state] ?? authStates.unavailable;
  c.open(`Account · ${profile.host}`, profile.label, () => (
    <>
      <Tags>
        <Pill tone={tone}>{label}</Pill>
        <Pill>{harnessName(profile.harness)}</Pill>
        {profileFlags(profile).map((flag) => (
          <Pill key={flag} tone="warn">
            {flag}
          </Pill>
        ))}
      </Tags>
      <p className="hint">
        {authAdvice[profile.auth_state] ?? authAdvice.unavailable}
      </p>
      <Values
        rows={[
          ["Host", profile.host],
          ["Profile", profile.id],
          ["Config directory", profile.config_dir ?? "Harness default"],
          [
            "Quota remaining",
            profile.remaining_percent == null
              ? "Not reported"
              : `${profile.remaining_percent}%`,
          ],
          ["Windows", windowSummary(profile.windows)],
          ["Profile directory", profile.exists ? "Present" : "Missing"],
          ["Rule files", profile.rules_md_count],
          ["Instruction bytes", profile.instruction_bytes?.toLocaleString()],
          ["Trace export", profile.trace_aligned ? "Aligned" : "Not aligned"],
          ["Alternate directories", (profile.alternate_dirs ?? []).join(", ")],
        ]}
      />
      {profile.recovery_command && (
        <>
          <h3>Recovery command</h3>
          <Command text={profile.recovery_command} />
        </>
      )}
      <h3>Check from the CLI</h3>
      <Command text="keel accounts --config fleet.yaml --json" />
    </>
  ));
}

// Copy a recovery command. Without a clipboard the drawer shows it for a manual copy.
function CopyCommand({ c, text }: { c: Console; text: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      title={text}
      aria-label={`Copy ${text}`}
      onClick={async () => {
        if (await copyText(text)) setCopied(true);
        else
          c.open("Recovery command", "Copy by hand", () => (
            <Command text={text} />
          ));
      }}
    >
      {copied ? "Copied" : "Copy command"}
    </button>
  );
}

function Accounts({ c }: { c: Console }) {
  const accounts = c.e.accounts;
  const profiles: Api[] = accounts?.profiles ?? [];
  const hosts: Api[] = accounts?.hosts ?? [];
  const waiting = profiles.filter((profile) => profile.needs_attention).length;
  return (
    <article className="sheet acct-sheet" aria-labelledby="acct-title">
      <header className="sheet-head">
        <h2 id="acct-title">Fleet accounts and sign-in health</h2>
        <p className="hint mono" role="status">
          {accounts
            ? `${accounts.summary.signed_in} / ${accounts.summary.total_checks} signed in · ${waiting} need attention · ${plural(hosts.length, "host")}`
            : "Probing profiles…"}
        </p>
      </header>
      <div className="scroll">
        <table className="acct" aria-label="Sign-in health by host and profile">
          {accounts && (
            <>
              <thead>
                <tr>
                  <th>Profile</th>
                  {hosts.map(({ host, reachable }) => (
                    <th key={host} scope="col">
                      {short(host, 22)}{" "}
                      {!reachable && <Pill tone="bad">Unreachable</Pill>}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {[...new Set(profiles.map((profile) => profile.id))].map(
                  (id) => (
                    <tr key={id}>
                      <th scope="row">{id}</th>
                      {hosts.map(({ host }) => {
                        const profile = profiles.find(
                          (entry) => entry.host === host && entry.id === id,
                        );
                        if (!profile)
                          return (
                            <td key={host}>
                              <span className="hint">–</span>
                            </td>
                          );
                        const [label, tone] =
                          authStates[profile.auth_state] ??
                          authStates.unavailable;
                        return (
                          <td key={host}>
                            <div className="acct-cell">
                              <button
                                type="button"
                                className={`pill ${tone}`}
                                onClick={() => openAccount(c, profile)}
                              >
                                {label}
                                {profile.remaining_percent == null
                                  ? ""
                                  : ` · ${profile.remaining_percent}%`}
                              </button>
                              {profile.windows?.length > 1 && (
                                <span className="hint acct-windows">
                                  {windowSummary(profile.windows)}
                                </span>
                              )}
                              {profileFlags(profile).map((flag) => (
                                <Pill key={flag} tone="warn">
                                  {flag}
                                </Pill>
                              ))}
                              {profile.recovery_command && (
                                <CopyCommand
                                  c={c}
                                  text={profile.recovery_command}
                                />
                              )}
                            </div>
                          </td>
                        );
                      })}
                    </tr>
                  ),
                )}
              </tbody>
            </>
          )}
        </table>
      </div>
    </article>
  );
}

function openTool(c: Console, name: string) {
  c.open("Drift matrix", name, (c) => {
    const tool = toolMatrix(c.e)[name];
    if (!tool) return <p className="hint">Tool evidence is not reported.</p>;
    const fixes: Api[] = (c.e.advise?.drift?.tools.remediation ?? []).filter(
      (fix: Api) => fix.tool === name,
    );
    return (
      <>
        <Tags>
          <Pill tone={tool.drift ? "warn" : "good"}>
            {tool.drift ? "Version drift" : "Aligned"}
          </Pill>
        </Tags>
        <Values
          rows={Object.entries<Api>(tool.hosts).map(([host, entry]) => [
            host,
            `${toolLabel(entry)}${entry?.commit && entry.commit !== entry.version ? ` · ${entry.commit.slice(0, 10)}` : ""}`,
          ])}
        />
        {fixes.length > 0 && <h3>Remediation</h3>}
        {fixes.map((fix, index) => (
          <div key={index} className="field">
            <p className="hint">
              {fix.host ?? "Fleet rollout"}
              {fix.requires_owner_approval ? " · owner approval required" : ""}
            </p>
            <Command text={fix.argv.map(shellWord).join(" ")} />
          </div>
        ))}
        {!fixes.length && tool.drift && (
          <>
            <h3>Remediation</h3>
            <Command text="keel component sync --config fleet.yaml" />
          </>
        )}
        <h3>Check from the CLI</h3>
        <Command text={statusCommand} />
      </>
    );
  });
}

function Drift({ c }: { c: Console }) {
  const [cell, setCell] = useState("");
  const hosts = declaredHosts(c.e.shell?.hosts_meta);
  const tools = useMemo(() => Object.entries(toolMatrix(c.e)), [c.e]);
  const cells = tools.map(([, tool]) => driftCells(tool, hosts));
  const drifted = cells.filter((states) => states.includes("drift")).length;
  const missing = cells.flat().filter((state) => state === "missing").length;
  return (
    <article className="sheet drift-sheet" aria-labelledby="drift-title">
      <header className="sheet-head">
        <h2 id="drift-title">Drift matrix</h2>
        <button type="button" onClick={() => c.plan("fleet.sync")}>
          Sync Fleet (Plan → Confirm)
        </button>
        <p className="hint mono" role="status">
          {c.e.toolMatrix
            ? `${plural(drifted, "tool")} drifted · ${missing} missing · ${tools.length} tools × ${plural(hosts.length, "host")}`
            : c.e.probing
              ? "Waiting for tool versions…"
              : "Tool versions unavailable"}
        </p>
      </header>
      <div className="scroll">
        <table className="dots" aria-label="Tool versions by host">
          <thead>
            <tr>
              <td />
              {tools.map(([name], column) => (
                <th key={name} scope="col">
                  <span
                    className={
                      cells[column].some(
                        (s) => s === "drift" || s === "missing",
                      )
                        ? "is-drift"
                        : ""
                    }
                  >
                    {name}
                  </span>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {hosts.map((host, row) => (
              <tr key={host}>
                <th scope="row">{short(host, 22)}</th>
                {tools.map(([name, tool], column) => (
                  <td key={name}>
                    <button
                      type="button"
                      className={`dot is-${cells[column][row]}`}
                      aria-label={`${name} on ${host}: ${cells[column][row]}, ${toolLabel(tool.hosts[host])}`}
                      aria-pressed={cell === `${name}:${host}`}
                      onClick={() => {
                        setCell(`${name}:${host}`);
                        openTool(c, name);
                      }}
                    />
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="legend-row sheet-foot">
        <span>
          <i className="mark is-present" />
          Aligned
        </span>
        <span>
          <i className="mark is-drift" />
          Version drift
        </span>
        <span>
          <i className="mark is-missing" />
          Missing
        </span>
        <span>
          <i className="mark is-offline" />
          Host offline
        </span>
      </p>
    </article>
  );
}

const hygieneTones: Record<string, string> = {
  dev_cache: "brass",
  broken_git_worktree: "warn",
  stale_git_worktree: "warn",
  dead_codex_project: "cool",
};
interface Finding {
  host: string;
  kind: string;
  group: Api;
  tone: string;
  weight: number;
  label: string;
}

function openFinding(c: Console, { host, kind, group }: Finding) {
  const paths: string[] = group.sample_paths ?? [];
  c.open("Hygiene finding", words(kind), (c) => (
    <>
      <Values
        rows={[
          ["Host", host],
          ["Findings", group.count],
          ["Estimated reclaimable", storage(group.estimated_reclaimable_bytes)],
        ]}
      />
      <h3>Sample paths</h3>
      <Bullets items={paths} className="paths" />
      {group.count > paths.length && (
        <p className="hint">
          Showing {paths.length} of {group.count} paths.
        </p>
      )}
      <h3>Preview the cleanup</h3>
      <Command text="keel inspect --clean --dry-run" />
      <Tags>
        <button type="button" onClick={() => c.plan("inspect.clean_preview")}>
          Preview cleanup (Plan → Confirm)
        </button>
        <button type="button" onClick={() => c.plan("inspect.clean")}>
          Clean managed findings (Plan → Confirm)
        </button>
      </Tags>
    </>
  ));
}

function Hygiene({ c }: { c: Console }) {
  const inspect = c.e.inspect;
  const reports: Api[] = inspect?.hosts ?? [];
  const groups = reports.flatMap((report) =>
    Object.entries<Api>(report.finding_groups ?? {}).map(([kind, group]) => ({
      host: report.id as string,
      kind,
      group,
      tone: hygieneTones[kind] ?? "quiet",
    })),
  );
  const sized = groups.some(
    ({ group }) => group.estimated_reclaimable_bytes > 0,
  );
  const segments: Finding[] = groups.map((entry) => ({
    ...entry,
    weight: sized ? entry.group.estimated_reclaimable_bytes : entry.group.count,
    label: `${entry.host} · ${words(entry.kind)} · ${entry.group.count} · ${storage(entry.group.estimated_reclaimable_bytes)}`,
  }));
  const faults = reports.filter((r) => r.unavailable || r.error_count);
  return (
    <article className="sheet hygiene-sheet" aria-labelledby="hygiene-title">
      <header className="sheet-head">
        <h2 id="hygiene-title">Worktree and storage hygiene</h2>
        <p className="hint mono" role="status">
          {inspect
            ? `${plural(groups.length, "finding group")} · ${plural(reports.length, "host")}`
            : "Scanning caches and worktrees…"}
        </p>
      </header>
      <div className="hygiene">
        {inspect && (
          <>
            <p>
              <strong className="figure">
                {storage(inspect.estimated_reclaimable_bytes)}
              </strong>{" "}
              estimated reclaimable · bar by {sized ? "bytes" : "finding count"}
            </p>
            {segments.some(({ weight }) => weight) && (
              <SegBar
                segments={segments}
                label="Reclaimable storage by host and finding"
                onPick={(segment) => openFinding(c, segment)}
              />
            )}
            {segments.length || faults.length ? (
              <div className="chips">
                {segments.map((entry, index) => (
                  <button
                    key={index}
                    type="button"
                    onClick={() => openFinding(c, entry)}
                  >
                    <i className={`swatch ${entry.tone}`} />
                    {short(entry.host, 14)} · {words(entry.kind)}{" "}
                    {entry.group.count}
                  </button>
                ))}
                {faults.map((report) =>
                  report.unavailable ? (
                    <Pill key={report.id} tone="bad">
                      {report.id} · inspection unavailable
                    </Pill>
                  ) : (
                    <Pill key={report.id} tone="warn">
                      {report.id} · {plural(report.error_count, "probe error")}
                    </Pill>
                  ),
                )}
              </div>
            ) : (
              <p className="hint">No findings.</p>
            )}
            <Tags>
              <button
                type="button"
                onClick={() => c.plan("inspect.clean_preview")}
              >
                Preview cleanup (Plan → Confirm)
              </button>
            </Tags>
          </>
        )}
      </div>
    </article>
  );
}

function openComponent(c: Console, slot: string) {
  c.open("Factory stack", componentNames[slot] ?? slot, (c) => {
    const entry = stackEntries(c.e).find((item) => item.slot === slot);
    if (!entry) return null;
    const states: Record<string, [string, string]> = {
      configured: ["Configured", "good"],
      "contract-only": ["Contract", "warn"],
    };
    const [label, tone] = states[entry.status] ?? ["Disabled", ""];
    return (
      <>
        <Tags>
          <Pill tone={`layer-tag layer-${entry.layer}`}>
            {layerNames[entry.layer] ?? entry.layer}
          </Pill>
          <Pill tone={tone}>{label}</Pill>
          {entry.choice && <Pill>{entry.choice}</Pill>}
          {entry.provider && <Pill>{entry.provider}</Pill>}
        </Tags>
        <p>{entry.description}</p>
        {entry.detail && <p className="hint">{entry.detail}</p>}
        {entry.reasons?.length > 0 && <Bullets items={entry.reasons} />}
        <h3>Seam · safety invariant</h3>
        <p className="hint">{entry.safety_invariant}</p>
        {entry.insertion_policy && (
          <p className="hint">Insertion policy · {entry.insertion_policy}</p>
        )}
        <h3>Check from the CLI</h3>
        <Command text={entry.command ?? adapterCommand} />
      </>
    );
  });
}

function Stack({ c }: { c: Console }) {
  const frame = useRef<HTMLDivElement>(null);
  const latest = useRef(c);
  latest.current = c;
  const diagram = useRef<ReturnType<typeof stackDiagram> | null>(null);
  // The stack opens exploded, because that state names every component.
  const [open, setOpen] = useState(true);
  const entries = useMemo(() => stackEntries(c.e), [c.e]);
  const signature = JSON.stringify(
    entries.map(({ slot, layer, status }) => [slot, layer, status]),
  );
  useEffect(() => {
    const built = stackDiagram((slot) => {
      built.select(slot);
      openComponent(latest.current, slot);
    });
    diagram.current = built;
    frame.current?.replaceChildren(built.root);
    return () => built.root.remove();
  }, []);
  useEffect(() => {
    diagram.current?.update(entries);
    // Entries are compared by slot, layer and status.
  }, [signature]);
  useEffect(() => {
    // The plates take their exploded transform one frame after mounting, so they travel.
    const frameId = requestAnimationFrame(() => diagram.current?.setOpen(open));
    return () => cancelAnimationFrame(frameId);
  }, [open]);
  return (
    <article className="sheet stack-sheet" aria-labelledby="stack-title">
      <header className="sheet-head">
        <h2 id="stack-title">Factory stack</h2>
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          {open ? "Collapse stack" : "Explode stack"}
        </button>
      </header>
      <div ref={frame} className="dia-frame stack" />
    </article>
  );
}

function scheduleModel(schedules: Api[], hours: number): EscapementModel {
  const now = Date.now();
  const start = Math.floor(now / 3600000) * 3600000;
  const ticks: EscapementModel["ticks"] = [];
  // Ticks sit on whole UTC hours, so the week view can label each midnight.
  const step = hours > 24 ? 6 : 1;
  for (
    let hour = (step - (new Date(start).getUTCHours() % step)) % step;
    hour <= hours;
    hour += step
  ) {
    const at = new Date(start + hour * 3600000);
    const label =
      hours > 24
        ? at.getUTCHours() === 0
          ? at.toLocaleDateString("en-GB", {
              weekday: "short",
              day: "2-digit",
              timeZone: "UTC",
            })
          : null
        : at.getUTCHours() % 3 === 0
          ? `${String(at.getUTCHours()).padStart(2, "0")}:00`
          : null;
    ticks.push({ at: hour / hours, label });
  }
  const lanes = ["launchd", "systemd"].map((platform) => {
    const jobs = schedules.filter((timer) =>
      Object.values(timer.platforms_by_host ?? {}).includes(platform),
    );
    const hosts = new Set(
      jobs.flatMap((timer) =>
        Object.entries(timer.platforms_by_host)
          .filter(([, kind]) => kind === platform)
          .map(([host]) => host),
      ),
    );
    return {
      name: platform,
      note: hosts.size
        ? `${plural(hosts.size, "host")} · ${plural(jobs.length, "job")}`
        : "no jobs",
      jobs: jobs.map((timer) => {
        const marks = cronFirings(timer.cron, start, hours) ?? [];
        const due = timer.next_due_utc
          ? (Date.parse(timer.next_due_utc) - start) / (hours * 3600000)
          : null;
        return {
          id: timer.id as string,
          marks,
          band: marks.length > 160,
          next: due != null && due >= 0 && due <= 1 ? due : null,
          tone: timer.dry_run === false ? "warn" : "",
          label: `${timer.id}, ${timer.kind}, cron ${timer.cron}, ${plural(marks.length, "firing")} in view`,
        };
      }),
    };
  });
  return { ticks, lanes, now: (now - start) / (hours * 3600000) };
}

function openSchedule(c: Console, id: string) {
  c.open("Schedule escapement", id, (c) => {
    const timer = (c.e.shell?.schedules ?? []).find(
      (entry: Api) => entry.id === id,
    );
    if (!timer) return null;
    const firings = cronFirings(timer.cron, Date.now(), 24);
    return (
      <>
        <Tags>
          <Pill>{timer.kind}</Pill>
          {timer.dry_run != null && (
            <Pill tone={timer.dry_run ? "good" : "warn"}>
              {timer.dry_run ? "Dry run" : "Dry run off"}
            </Pill>
          )}
        </Tags>
        <Values
          rows={[
            ["Cron (UTC)", timer.cron],
            [
              "Next due (UTC)",
              timer.next_due_utc?.replace("T", " ").replace("Z", "") ??
                "Unavailable",
            ],
            [
              "Firings in the next 24 h",
              firings ? firings.length : "Cron not parsed",
            ],
            ["Target", timer.host === "all" ? "All hosts" : timer.host],
          ]}
        />
        <h3>Timer platform by host</h3>
        <Values rows={Object.entries<string>(timer.platforms_by_host ?? {})} />
        <h3>Check from the CLI</h3>
        <Command text="keel schedule next --config fleet.yaml" />
      </>
    );
  });
}

function Schedules({ c }: { c: Console }) {
  const [span, setSpan] = useState(24);
  const schedules: Api[] = c.e.shell?.schedules ?? [];
  return (
    <article
      className="sheet sheet-wide schedule-sheet"
      aria-labelledby="schedule-title"
    >
      <header className="sheet-head">
        <h2 id="schedule-title">Schedule escapement</h2>
        <div className="chips" role="group" aria-label="Timeline span">
          {[
            [24, "24 h"],
            [168, "Week"],
          ].map(([hours, label]) => (
            <button
              key={hours}
              type="button"
              aria-pressed={span === hours}
              onClick={() => setSpan(Number(hours))}
            >
              {label}
            </button>
          ))}
        </div>
      </header>
      {schedules.length ? (
        <Mount
          build={() => {
            Motion.kick();
            return escapementDiagram(scheduleModel(schedules, span), (id) =>
              openSchedule(c, id),
            );
          }}
          deps={[JSON.stringify(schedules), span]}
        />
      ) : (
        <div className="dia-frame">
          <p className="empty">
            {c.e.shell
              ? "No schedules declared in the fleet manifest."
              : "Loading schedules…"}
          </p>
        </div>
      )}
    </article>
  );
}

export function MatrixView() {
  const c = useConsole();
  return (
    <section
      id="machines"
      className="view view-matrix"
      aria-label="Machines"
      hidden={c.view !== "machines"}
    >
      <header className="mx-head">
        <div>
          <h1>Machines</h1>
          <p className="mx-sub">
            Accounts, tool drift, factory stack, hygiene and schedules
          </p>
        </div>
      </header>
      <div className="matrix-grid">
        <Accounts c={c} />
        <Drift c={c} />
        <Stack c={c} />
        <Hygiene c={c} />
        <Schedules c={c} />
      </div>
    </section>
  );
}
