// Workspace 3: sign-in health, the tool dot matrix, hygiene, the factory stack and schedules.
import { Freshness } from "./Freshness";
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
  declaredHosts,
  driftCells,
  stackEntries,
  statusCommand,
  toolLabel,
  toolMatrix,
  windowSummary,
  type Api,
} from "../console/model";
import { openGuidedAuth, openHost } from "../console/inspectors";
import { useConsole, type Console, type SetupHubTab } from "../console/store";
import { BrandMark, hasBrandMark } from "../components/BrandMark";
import {
  actionIcon,
  DomainIcon,
  type DomainIconName,
} from "../components/icons";
import { AddMachineModal } from "../components/AddMachineModal";
import {
  HostConnectionCue,
  HostMark,
  PeerHealthPills,
  connectionMode,
  hostHealth,
  hostOs,
  machineTints,
} from "../components/PeerHealth";
import { groupClass } from "../lib/groupTint";
import { RunAction } from "../components/RunAction";
import {
  Bullets,
  Command,
  CommandDisclosure,
  HarnessNames,
  InfoTip,
  Mount,
  Pill,
  SegBar,
  StatusIcon,
  Tags,
  Values,
} from "../components/kit";
import {
  escapementDiagram,
  stackDiagram,
  type EscapementModel,
} from "../stage/stageEngine";

/** Sign-in state in plain words. The raw state stays in the tooltip. */
const signInWords: Record<string, [word: string, tone: string]> = {
  signed_in: ["Signed in", "good"],
  keychain_locked: ["Keychain locked", "bad"],
  refresh_required: ["Sign-in expired", "warn"],
  sign_in_required: ["Not signed in", "bad"],
  stale: ["Quota out of date", "warn"],
  missing_profile: ["Not set up", ""],
  unavailable: ["Could not check", ""],
};
const signIn = (profile: Api) =>
  signInWords[profile.auth_state] ?? signInWords.unavailable;

const authAdvice: Record<string, string> = {
  signed_in: "This account is signed in. Nothing to do.",
  keychain_locked:
    "The system keychain is locked, so Keel could not read the sign-in. Unlock it once on that machine.",
  refresh_required:
    "The short-lived sign-in token ran out. Refreshing it does not need a new login.",
  sign_in_required: "There is no working sign-in here. Sign in again.",
  stale:
    "The last quota reading is too old to trust. Refresh it before starting more work on this account.",
  missing_profile: "The settings folder for this account does not exist yet.",
  unavailable:
    "The sign-in check did not answer on that machine, so Keel cannot tell if this account is signed in.",
};
const profileFlags = (profile: Api, tracingConfigured: boolean): string[] =>
  [
    profile.pak_drifted ? "Method kit out of date" : null,
    profile.path_drift ? "Settings folder moved" : null,
    tracingConfigured && profile.trace_aligned === false
      ? "Not sending traces"
      : null,
  ].filter((flag): flag is string => Boolean(flag));

function accountRemediation(profile: Api): {
  action_id: string;
  label: string;
  run_host: string;
  action_params: Record<string, unknown>;
  command_hint?: string;
} | null {
  if (profile.remediation?.action_id) {
    return profile.remediation;
  }
  if (!profile.needs_attention) return null;
  if (profile.auth_state === "refresh_required") {
    return {
      action_id: "account.refresh_token",
      label: "Refresh Token",
      run_host: profile.host,
      action_params: {
        host: profile.host,
        provider: profile.harness,
        profile_id: profile.id,
        ...(profile.config_dir ? { config_dir: profile.config_dir } : {}),
      },
      command_hint: profile.recovery_command,
    };
  }
  if (
    profile.auth_state === "sign_in_required" ||
    profile.auth_state === "keychain_locked"
  ) {
    return {
      action_id: "account.guided_auth",
      label: "Guided Sign-In",
      run_host: profile.host,
      action_params: {
        host: profile.host,
        profile_id: profile.id,
        provider: profile.harness,
        auth_state: profile.auth_state,
        ...(profile.config_dir ? { config_dir: profile.config_dir } : {}),
      },
      command_hint: profile.recovery_command,
    };
  }
  return null;
}

/** The button names the outcome. The server's own label can name a CLI step. */
function fixLabel(
  profile: Api,
  rem: NonNullable<ReturnType<typeof accountRemediation>>,
): string {
  if (profile.auth_state === "missing_profile") return "Set up account";
  if (rem.action_id === "account.guided_auth") return "Fix sign-in";
  if (rem.action_id === "account.refresh_token")
    return profile.auth_state === "refresh_required"
      ? "Fix sign-in"
      : "Refresh quota";
  return rem.label;
}

function triggerAccountRemediation(
  c: Console,
  profile: Api,
  rem: NonNullable<ReturnType<typeof accountRemediation>>,
) {
  if (rem.action_id === "account.guided_auth") {
    openGuidedAuth(c, {
      id: `account:${profile.host}:${profile.id}`,
      source: "keel_account",
      host: rem.run_host || profile.host,
      title: `${profile.label}: ${profile.auth_state}`,
      command_hint: rem.command_hint ?? profile.recovery_command,
      action_id: rem.action_id,
      action_params: rem.action_params,
    });
    return;
  }
  c.plan(rem.action_id, rem.action_params);
}

function openAccount(c: Console, opened: Api) {
  c.open(`Account on ${opened.host}`, opened.label, (c) => {
    // The open drawer follows a refreshed account check.
    const profile: Api =
      c.e.accounts?.profiles?.find(
        (entry: Api) => entry.host === opened.host && entry.id === opened.id,
      ) ?? opened;
    const [word, tone] = signIn(profile);
    const tracingConfigured =
      Boolean(c.e.shell?.topology?.tracing) &&
      c.e.tracing?.status !== "unconfigured";
    const rem = accountRemediation(profile);
    const flags = profileFlags(profile, tracingConfigured);
    const command = rem?.command_hint ?? profile.recovery_command;
    return (
      <>
        <p className="acct-state" title={profile.auth_state}>
          <StatusIcon tone={tone} />
          {word}
        </p>
        <span className="hint">
          {authAdvice[profile.auth_state] ?? authAdvice.unavailable}
        </span>
        {flags.length > 0 && (
          <Tags>
            {flags.map((flag) => (
              <Pill key={flag} tone="warn">
                {flag}
              </Pill>
            ))}
          </Tags>
        )}
        {rem ? (
          command ? (
            <RunAction
              label={fixLabel(profile, rem)}
              icon={actionIcon(rem.action_id)}
              onOpen={() => triggerAccountRemediation(c, profile, rem)}
              command={command}
            />
          ) : (
            <button
              type="button"
              className="primary"
              onClick={() => triggerAccountRemediation(c, profile, rem)}
            >
              {fixLabel(profile, rem)}
            </button>
          )
        ) : (
          command && (
            <details>
              <summary>Show command</summary>
              <span className="hint">Run on {profile.host}</span>
              <Command text={command} />
            </details>
          )
        )}
        <h3>Details</h3>
        <Values
          rows={[
            ["Agent", <HarnessNames ids={[profile.harness]} />],
            ["Host", profile.host],
            ["Profile", profile.id],
            ["Settings folder", profile.config_dir ?? "Default for this agent"],
            [
              "Quota remaining",
              profile.remaining_percent == null
                ? "Not reported"
                : `${profile.remaining_percent}%`,
            ],
            ["Quota windows", windowSummary(profile.windows)],
            ["Profile folder", profile.exists ? "Present" : "Missing"],
            ["Rule files", profile.rules_md_count],
            ["Instruction bytes", profile.instruction_bytes?.toLocaleString()],
            [
              "Traces",
              tracingConfigured
                ? profile.trace_aligned
                  ? "Sending"
                  : "Not sending"
                : "Tracing not set up",
            ],
            ["Other folders found", (profile.alternate_dirs ?? []).join(", ")],
          ]}
        />
        <RunAction
          label="Check again"
          source="accounts"
          command="keel accounts --config fleet.yaml --json"
        />
      </>
    );
  });
}

function Accounts({ c }: { c: Console }) {
  const accounts = c.e.accounts;
  const profiles: Api[] = accounts?.profiles ?? [];
  const hosts: Api[] = accounts?.hosts ?? [];
  const tints = machineTints(
    c.e,
    hosts.map(({ host }) => String(host)),
  );
  const waiting = profiles.filter((profile) => profile.needs_attention).length;
  const tracingConfigured =
    Boolean(c.e.shell?.topology?.tracing) &&
    c.e.tracing?.status !== "unconfigured";
  return (
    <article className="sheet acct-sheet" aria-labelledby="acct-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="lock" size={16} />
          <h2 id="acct-title">Accounts</h2>
          <InfoTip
            label="Accounts"
            text="Whether each agent is signed in on each machine, and how much quota it has left."
          />
        </span>
        <span className="hint" role="status">
          {accounts
            ? `${accounts.summary.signed_in} of ${accounts.summary.total_checks} signed in${waiting ? ` · ${waiting} need attention` : ""}`
            : c.e.overviewChecking
              ? "Checking accounts…"
              : "Could not check accounts"}
        </span>
      </header>
      <div className="scroll">
        {accounts && !profiles.length && (
          <p className="empty">
            No accounts to check. Accounts listed in the fleet file show up
            here.
          </p>
        )}
        {profiles.length > 0 && (
          <table
            className="acct"
            aria-label="Sign-in health by host and profile"
          >
            <thead>
              <tr>
                <th>Account</th>
                {hosts.map(({ host, reachable }) => (
                  <th
                    key={host}
                    scope="col"
                    className={`mx-host ${groupClass(tints, host)}`}
                  >
                    <span className="group-swatch" aria-hidden="true" />
                    <HostLink c={c} host={host} />{" "}
                    <HostConnectionCue mode={connectionMode(c.e, host)} />
                    {!reachable && <Pill tone="bad">Unreachable</Pill>}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {[...new Set(profiles.map((profile) => profile.id))].map((id) => (
                <tr key={id}>
                  <th scope="row">
                    <BrandMark
                      id={String(
                        profiles.find((profile) => profile.id === id)
                          ?.harness ?? id,
                      )}
                      size={14}
                      tone="ink"
                      className="inline-icon"
                    />
                    {id}
                  </th>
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
                    const [word, tone] = signIn(profile);
                    const rem = accountRemediation(profile);
                    const flags = profileFlags(profile, tracingConfigured);
                    return (
                      <td key={host}>
                        <div className="acct-cell">
                          <StatusIcon tone={tone} />
                          <div className="acct-words">
                            <span title={profile.auth_state}>{word}</span>
                            <span className="hint">
                              {[
                                profile.windows?.length > 1
                                  ? windowSummary(profile.windows)
                                  : profile.remaining_percent != null &&
                                    `${profile.remaining_percent}% quota left`,
                                ...flags,
                              ]
                                .filter(Boolean)
                                .join(" · ")}
                            </span>
                          </div>
                          {rem && (
                            <button
                              type="button"
                              className="acct-fix"
                              aria-label={`${fixLabel(profile, rem)} for ${id} on ${host}`}
                              onClick={() =>
                                triggerAccountRemediation(c, profile, rem)
                              }
                            >
                              {actionIcon(rem.action_id) && (
                                <DomainIcon name={actionIcon(rem.action_id)!} />
                              )}
                              {fixLabel(profile, rem)}
                            </button>
                          )}
                          <button
                            type="button"
                            className="acct-more"
                            aria-label={`Details for ${id} on ${host}`}
                            onClick={() => openAccount(c, profile)}
                          >
                            Details
                          </button>
                        </div>
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </article>
  );
}

function openTool(c: Console, name: string) {
  c.open("Tool versions", name, (c) => {
    const tool = toolMatrix(c.e)[name];
    if (!tool) return <span className="hint">Tool evidence unavailable.</span>;
    const absent = driftCells(
      tool,
      declaredHosts(c.e.shell?.hosts_meta),
    ).includes("missing");
    const fixes: Api[] = (c.e.advise?.drift?.tools.remediation ?? []).filter(
      (fix: Api) => fix.tool === name,
    );
    return (
      <>
        <Tags>
          <Pill tone={tool.drift ? "warn" : absent ? "bad" : "good"}>
            {tool.drift
              ? "Versions differ"
              : absent
                ? "Missing on some machines"
                : "Same version everywhere"}
          </Pill>
        </Tags>
        <Values
          rows={Object.entries<Api>(tool.hosts).map(([host, entry]) => [
            host,
            `${toolLabel(entry)}${entry?.commit && entry.commit !== entry.version ? ` · ${entry.commit.slice(0, 10)}` : ""}`,
          ])}
        />
        {(tool.drift || absent || fixes.length > 0) && (
          <>
            <h3>Fix it</h3>
            <span className="hint">
              Studio cannot install or upgrade tools yet. Preview what differs,
              then run the command for this tool.
            </span>
            <button
              type="button"
              className="primary"
              onClick={() => c.plan("fleet.sync_preview")}
            >
              <DomainIcon name="preview" />
              Preview fleet sync
            </button>
            <details className="tool-commands">
              <summary>Show command</summary>
              {fixes.map((fix, index) => (
                <div key={index} className="field">
                  <span className="hint">
                    {fix.host ?? "Fleet rollout"}
                    {fix.requires_owner_approval
                      ? " · owner approval required"
                      : ""}
                  </span>
                  <Command text={fix.argv.map(shellWord).join(" ")} />
                </div>
              ))}
              {!fixes.length && (
                <Command text="keel component sync --config fleet.yaml" />
              )}
            </details>
          </>
        )}
        <RunAction
          label="Check again"
          source="status"
          command={statusCommand}
        />
      </>
    );
  });
}

/** One line per problem: a missing tool, versions that differ, a silent host. */
function DriftList({ c, hosts }: { c: Console; hosts: string[] }) {
  const tools = Object.entries(toolMatrix(c.e));
  const silent = hosts.filter((host) =>
    tools.every(([, tool]) => !tool.hosts[host]),
  );
  const problems = tools.flatMap(([name, tool]) => {
    const cells = driftCells(tool, hosts);
    const on = (state: string) =>
      hosts.filter((_, index) => cells[index] === state);
    const missing = on("missing");
    return [
      ...(missing.length
        ? [{ name, tone: "bad", text: `missing on ${missing.join(", ")}` }]
        : []),
      ...(cells.includes("drift")
        ? [
            {
              name,
              tone: "warn",
              text: `versions differ (${hosts
                .filter((host) => tool.hosts[host]?.present)
                .map((host) => `${host} ${toolLabel(tool.hosts[host])}`)
                .join(", ")})`,
            },
          ]
        : []),
    ];
  });
  if (!c.e.toolMatrix)
    return (
      <p className="empty">
        {c.e.probing
          ? "Checking tool versions…"
          : "Could not read tool versions. Use Refresh to try again."}
      </p>
    );
  const peerWarnings = hosts.flatMap((host) => {
    const h = hostHealth(c.e, host);
    if (!h) return [];
    const items: { key: string; host: string; tone: string; text: string }[] =
      [];
    if (h.key_expiring_soon === true) {
      items.push({
        key: `peer:${host}:expiry`,
        host,
        tone: "warn",
        text: h.key_expiry
          ? `Tailscale key expires soon (${h.key_expiry})`
          : "Tailscale key expires within 7 days",
      });
    }
    if (h.online === false) {
      items.push({
        key: `peer:${host}:offline`,
        host,
        tone: "bad",
        text: "Tailscale peer offline",
      });
    }
    return items;
  });
  return (
    <ul className="drift-list" aria-label="Tool problems">
      {problems
        .sort((a, b) => Number(b.tone === "bad") - Number(a.tone === "bad"))
        .map(({ name, tone, text }) => (
          <li key={`${name}:${tone}`}>
            <button type="button" onClick={() => openTool(c, name)}>
              <StatusIcon tone={tone} />
              <span>
                {hasBrandMark(name) && (
                  <BrandMark id={name} size={14} className="inline-icon" />
                )}
                <strong>{name}</strong>: {text}
              </span>
            </button>
          </li>
        ))}
      {peerWarnings.map(({ key, host, tone, text }) => (
        <li key={key}>
          <button type="button" onClick={() => openHost(c, host)}>
            <StatusIcon tone={tone} />
            <span>
              <BrandMark id="tailscale" size={14} className="inline-icon" />
              <strong>{host}</strong>: {text}
            </span>
          </button>
        </li>
      ))}
      {silent.map((host) => (
        <li key={host} className="drift-note">
          <StatusIcon />
          {host} did not answer, so its tools are not checked.
        </li>
      ))}
      {!problems.length &&
        !peerWarnings.length &&
        silent.length < hosts.length && (
          <li className="drift-note">
            <StatusIcon tone="good" />
            {hosts.length - silent.length > 1
              ? `All ${plural(tools.length, "tool")} match on every machine that answered.`
              : `No problems with ${plural(tools.length, "tool")} on this machine.`}
          </li>
        )}
    </ul>
  );
}

function Drift({ c }: { c: Console }) {
  const [cell, setCell] = useState("");
  const [grid, setGrid] = useState(false);
  const hosts = declaredHosts(c.e.shell?.hosts_meta);
  const tints = machineTints(c.e, hosts);
  const tools = useMemo(() => Object.entries(toolMatrix(c.e)), [c.e]);
  const cells = tools.map(([, tool]) => driftCells(tool, hosts));
  return (
    <article className="sheet drift-sheet" aria-labelledby="drift-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="diff" size={16} />
          <h2 id="drift-title">Tool versions</h2>
          <InfoTip
            label="Tool versions"
            text="Drift matrix: compares the tools installed on each machine. Select a problem to see versions and fix it."
          />
        </span>
        <button type="button" onClick={() => c.plan("fleet.sync")}>
          <DomainIcon name="sync" />
          Sync fleet
        </button>
        {tools.length > 0 && (
          <button type="button" onClick={() => setGrid(!grid)}>
            {grid ? "Show problems" : "Show full grid"}
          </button>
        )}
      </header>
      {grid ? (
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
                  <th scope="row" className={groupClass(tints, host)}>
                    <span className="drift-host">
                      <span className="group-swatch" aria-hidden="true" />
                      <HostLink c={c} host={host} />
                    </span>
                    <HostConnectionCue mode={connectionMode(c.e, host)} />
                    <PeerHealthPills health={hostHealth(c.e, host)} />
                  </th>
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
      ) : (
        <div className="scroll drift-scroll">
          <DriftList c={c} hosts={hosts} />
        </div>
      )}
      {grid && (
        <div className="legend-row sheet-foot">
          <span>
            <i className="mark is-present" />
            Same version
          </span>
          <span>
            <i className="mark is-drift" />
            Version differs
          </span>
          <span>
            <i className="mark is-missing" />
            Missing
          </span>
          <span>
            <i className="mark is-offline" />
            No answer
          </span>
        </div>
      )}
    </article>
  );
}

const hygieneTones: Record<string, string> = {
  dev_cache: "brass",
  broken_git_worktree: "warn",
  stale_git_worktree: "warn",
  dead_codex_project: "cool",
};
const hygieneIcons: Record<string, DomainIconName> = {
  dev_cache: "disk",
  broken_git_worktree: "worktree",
  stale_git_worktree: "worktree",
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
        <span className="hint">
          Showing {paths.length} of {group.count} paths.
        </span>
      )}
      <Tags>
        <button type="button" onClick={() => c.plan("inspect.clean_preview")}>
          <DomainIcon name="preview" />
          Preview cleanup
        </button>
        <button type="button" onClick={() => c.plan("inspect.clean")}>
          <DomainIcon name="cleanup" />
          Clean managed findings
        </button>
      </Tags>
      <CommandDisclosure commands="keel inspect --clean --dry-run" />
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
  const isMissingKeel = (r: Api) =>
    r.keel_installed === false ||
    r.unavailable_reason === "keel_not_installed" ||
    r.reason === "keel_not_installed";
  const faults = reports.filter(
    (r) =>
      r.unavailable ||
      r.error_count ||
      r.unavailable_reason ||
      r.keel_installed === false,
  );
  const needsKeelHosts = reports.filter(isMissingKeel).map((r) => String(r.id));
  const unavailableErrors = reports.filter(
    (r) => r.unavailable && typeof r.error === "string" && r.error.trim(),
  );
  return (
    <article className="sheet hygiene-sheet" aria-labelledby="hygiene-title">
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="disk" size={16} />
          <h2 id="hygiene-title">Worktree &amp; storage hygiene</h2>
          <InfoTip
            label="Storage hygiene"
            text="Summarizes reclaimable caches and stale worktrees per host. Review reclaimable targets before deleting."
          />
        </span>
        <span className="hint mono" role="status">
          {inspect
            ? `${plural(groups.length, "finding group")} · ${plural(reports.length, "host")}`
            : "Scanning caches and worktrees…"}
        </span>
      </header>
      <div className="hygiene">
        {inspect && (
          <>
            <div>
              <strong className="figure">
                {storage(inspect.estimated_reclaimable_bytes)}
              </strong>{" "}
              reclaimable · by {sized ? "bytes" : "count"}
            </div>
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
                    {hygieneIcons[entry.kind] && (
                      <DomainIcon name={hygieneIcons[entry.kind]} />
                    )}
                    <span>
                      {short(entry.host, 14)} · {words(entry.kind)}{" "}
                      {entry.group.count}
                    </span>
                  </button>
                ))}
                {faults.map((report) => {
                  const reason = String(
                    report.unavailable_reason ?? report.reason ?? "",
                  );
                  if (isMissingKeel(report)) {
                    return (
                      <Pill key={report.id} tone="warn">
                        {report.id} · Keel not installed
                      </Pill>
                    );
                  }
                  if (reason === "ssh_unreachable") {
                    return (
                      <Pill key={report.id} tone="bad">
                        {report.id} · SSH unreachable
                      </Pill>
                    );
                  }
                  return report.unavailable ? (
                    <Pill key={report.id} tone="bad">
                      {report.id} · inspection unavailable
                    </Pill>
                  ) : (
                    <Pill key={report.id} tone="warn">
                      {report.id} · {plural(report.error_count, "probe error")}
                    </Pill>
                  );
                })}
              </div>
            ) : (
              <span className="hint">No findings.</span>
            )}
            {unavailableErrors.length > 0 && (
              <div className="hygiene-errors">
                {unavailableErrors.map((report) => (
                  <p key={report.id} className="hint bad">
                    <strong>{report.id}</strong>: {report.error}
                  </p>
                ))}
              </div>
            )}
            <Tags>
              <button
                type="button"
                className="primary"
                onClick={() => c.plan("housekeep.safe_reclaim", {})}
              >
                <DomainIcon name="cleanup" />
                Free up space
              </button>
              <button
                type="button"
                onClick={() => c.plan("inspect.clean_preview")}
              >
                <DomainIcon name="preview" />
                Preview cleanup
              </button>
              {needsKeelHosts.map((hostId) => (
                <button
                  key={hostId}
                  type="button"
                  onClick={() =>
                    c.plan("fleet.deploy_self_release", { host: hostId })
                  }
                >
                  Deploy Keel ({hostId})
                </button>
              ))}
            </Tags>
          </>
        )}
      </div>
    </article>
  );
}

const LIVE_STATUS_META: Record<string, [string, string]> = {
  ready: ["Ready", "good"],
  configured: ["Configured", "good"],
  missing_prereq: ["Missing prereq", "warn"],
  disabled: ["Disabled", ""],
  "contract-only": ["Contract", "warn"],
};

const SLOT_SETUP_TAB: Partial<Record<string, SetupHubTab>> = {
  tracing: "tracing",
  schedules: "schedules",
  knowledge: "method",
};

function openComponent(c: Console, slot: string) {
  c.open("Factory stack", componentNames[slot] ?? slot, (c) => {
    const entry = stackEntries(c.e).find((item) => item.slot === slot);
    if (!entry) return null;
    const rawStatus = entry.live_status ?? entry.status;
    const [label, tone] = LIVE_STATUS_META[rawStatus] ?? ["Disabled", ""];
    const setupTab = SLOT_SETUP_TAB[slot];
    return (
      <>
        <Tags>
          <Pill tone={`layer-tag layer-${entry.layer}`}>
            {layerNames[entry.layer] ?? entry.layer}
          </Pill>
          <Pill tone={tone}>{label}</Pill>
          {entry.choice && (
            <Pill
              icon={
                hasBrandMark(entry.choice) && (
                  <BrandMark id={entry.choice} size={14} />
                )
              }
            >
              {entry.choice}
            </Pill>
          )}
          {entry.provider && <Pill>{entry.provider}</Pill>}
        </Tags>
        {entry.description && <span className="hint">{entry.description}</span>}
        {entry.detail && <span className="hint">{entry.detail}</span>}
        {entry.reasons?.length > 0 && <Bullets items={entry.reasons} />}
        {setupTab && c.openSetupHub && (
          <div className="field">
            <button
              type="button"
              className="primary"
              onClick={() => c.openSetupHub?.(setupTab)}
            >
              Configure in Setup Hub
            </button>
          </div>
        )}
        <div className="subhead-row">
          <h3>Seam · safety invariant</h3>
          {entry.safety_invariant && (
            <InfoTip
              label="Safety invariant"
              text={String(entry.safety_invariant)}
            />
          )}
        </div>
        {entry.insertion_policy && (
          <span className="hint">
            Insertion policy · {entry.insertion_policy}
          </span>
        )}
        <CommandDisclosure commands={entry.command ?? adapterCommand} />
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
    const target = frame.current;
    target?.replaceChildren(built.root);
    // The stack's viewBox shrinks with its column, so its labels are set in
    // user units that render at no less than the 12px type floor.
    const fit = () => {
      const scale = (
        built.root as unknown as SVGGraphicsElement
      ).getScreenCTM?.()?.a;
      if (target && scale && scale > 0)
        target.style.setProperty(
          "--stack-text",
          `${Math.max(12, Math.ceil((12 / scale) * 10) / 10)}px`,
        );
    };
    fit();
    const observer =
      typeof ResizeObserver === "function" && target
        ? new ResizeObserver(fit)
        : null;
    if (target) observer?.observe(target);
    return () => {
      observer?.disconnect();
      built.root.remove();
    };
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
        {c.openSetupHub && (
          <button type="button" onClick={() => c.openSetupHub?.("tracing")}>
            Configure
          </button>
        )}
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          {open ? "Collapse stack" : "Explode stack"}
        </button>
      </header>
      <div ref={frame} className="dia-frame stack" />
      {entries.length > 0 && (
        <div className="chips sheet-foot">
          {entries.map((entry) => {
            const rawStatus = entry.live_status ?? entry.status;
            const [statusLabel, tone] = LIVE_STATUS_META[rawStatus] ?? [
              "Disabled",
              "",
            ];
            return (
              <button
                key={entry.slot}
                type="button"
                onClick={() => openComponent(c, entry.slot)}
                title={entry.detail ?? entry.description}
              >
                {hasBrandMark(entry.choice) && (
                  <BrandMark id={entry.choice} size={14} />
                )}
                <span>
                  {componentNames[entry.slot] ?? entry.slot} ·{" "}
                  <span className={tone}>{statusLabel}</span>
                </span>
              </button>
            );
          })}
        </div>
      )}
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
  c.open("Scheduled job", id, (c) => {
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
        <details>
          <summary>Show command</summary>
          <Command text="keel schedule next --config fleet.yaml" />
        </details>
      </>
    );
  });
}

function Schedules({ c }: { c: Console }) {
  const [span, setSpan] = useState(24);
  const schedules: Api[] = c.e.shell?.schedules ?? [];
  return (
    <article
      className={`sheet sheet-wide schedule-sheet ${schedules.length ? "" : "is-empty"}`}
      aria-labelledby="schedule-title"
    >
      <header className="sheet-head">
        <span className="title-with-tip">
          <DomainIcon name="watchdog" size={16} />
          <h2 id="schedule-title">Scheduled jobs</h2>
          <InfoTip
            label="Scheduled jobs"
            text="Schedule escapement: when each launchd or systemd timer runs next, over 24 hours or a week."
          />
        </span>
        {!schedules.length && (
          <span className="hint" role="status">
            {c.e.shell
              ? "None yet. Keel can run checks and cleanups for you on a timer."
              : "Loading scheduled jobs…"}
          </span>
        )}
        {c.openSetupHub && (
          <button type="button" onClick={() => c.openSetupHub?.("schedules")}>
            Configure schedules
          </button>
        )}
        {schedules.length > 0 && (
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
        )}
      </header>
      {schedules.length > 0 && (
        <Mount
          build={() =>
            escapementDiagram(scheduleModel(schedules, span), (id) =>
              openSchedule(c, id),
            )
          }
          deps={[JSON.stringify(schedules), span]}
        />
      )}
    </article>
  );
}

/**
 * A machine name that opens the shared host inspector, where live updates
 * can be retried or the helper removed, healthy or not.
 */
function HostLink({ c, host }: { c: Console; host: string }) {
  return (
    <button
      type="button"
      className="host-link"
      title={`${host}: open machine details`}
      onClick={() => openHost(c, host)}
    >
      <HostMark os={hostOs(c.e, host)} className="inline-icon" />
      {short(host, 22)}
      <span className="sr-only"> details</span>
    </button>
  );
}

export function MatrixView() {
  const c = useConsole();
  const [freshness, setFreshness] = useState(false);
  const [addMachineOpen, setAddMachineOpen] = useState(false);
  if (freshness && c.view === "machines")
    return (
      <section id="machines" className="view view-matrix" aria-label="Machines">
        <Freshness revision={c.revision} onClose={() => setFreshness(false)} />
      </section>
    );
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
          <span className="mx-sub">
            Sign-ins, tool versions, storage and scheduled jobs
          </span>
        </div>
        <Tags>
          <button
            type="button"
            className="primary"
            onClick={() => setAddMachineOpen(true)}
          >
            <DomainIcon name="create" />
            Add machine
          </button>
          <button type="button" onClick={() => setFreshness(true)}>
            <DomainIcon name="sync" />
            Fleet freshness
          </button>
        </Tags>
      </header>
      <div className="matrix-grid">
        <Accounts c={c} />
        <Drift c={c} />
        <Stack c={c} />
        <Hygiene c={c} />
        <Schedules c={c} />
      </div>
      <AddMachineModal
        open={addMachineOpen}
        onOpenChange={setAddMachineOpen}
        interactive={c.e.session?.interactive === true}
        onAdded={() => c.refresh(true)}
      />
    </section>
  );
}
