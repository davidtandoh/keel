// The v6 navigation shell: a tinted monochrome sidebar rail and a whisper
// 42px top bar. Counts and alert dots appear only when something is active.
import { useEffect, type ReactNode } from "react";
import { plural } from "../format";
import { workerState } from "../model";
import { priorities, providers, tracingState } from "../console/model";
import {
  ciStates,
  decisionItems,
  jobLive,
  modeView,
  openCi,
  openGovernor,
  openJobs,
  openMode,
  openProvider,
  openTriage,
  openWaiting,
  governorTones,
} from "../console/inspectors";
import {
  RAIL_SECTIONS,
  useConsole,
  VIEWS,
  type ViewId,
} from "../console/store";
import { scopedWorkers } from "../views/Workers";

/** The network checks that make the rail show a red dot when they fail. */
const CORE_NETWORK_KEYS = [
  "gateway",
  "gateway_mtu",
  "ipv4",
  "dns",
  "https4",
  "udp",
] as const;
/** A receipt older than this (seconds) counts as stale. */
const STALE_AFTER_S = 180;

type IconName =
  ViewId | "waiting" | "schedules" | "ci" | "jobs" | "advisor" | "system";

const ICONS: Record<IconName, ReactNode> = {
  overview: (
    <>
      <rect x="2" y="2" width="5" height="5" rx="1" />
      <rect x="9" y="2" width="5" height="5" rx="1" />
      <rect x="2" y="9" width="5" height="5" rx="1" />
      <rect x="9" y="9" width="5" height="5" rx="1" />
    </>
  ),
  waiting: (
    <>
      <circle cx="8" cy="8" r="6" />
      <path d="M8 4.8V8l2.2 1.4" />
    </>
  ),
  floor: (
    <>
      <path d="M8 2 14 5.5 8 9 2 5.5 8 2Z" />
      <path d="M2 8.5 8 12 14 8.5" />
      <path d="M2 11.5 8 15 14 11.5" />
    </>
  ),
  machines: (
    <>
      <rect x="2" y="3" width="12" height="4" rx="1" />
      <rect x="2" y="9" width="12" height="4" rx="1" />
    </>
  ),
  network: (
    <>
      <circle cx="3.5" cy="8" r="1.5" />
      <circle cx="12.5" cy="4" r="1.5" />
      <circle cx="12.5" cy="12" r="1.5" />
      <path d="M5 7.3 11 4.6M5 8.7 11 11.4" />
    </>
  ),
  schedules: (
    <>
      <rect x="2" y="3" width="12" height="11" rx="1.5" />
      <path d="M2 6.5h12M5.5 1.8V4M10.5 1.8V4" />
    </>
  ),
  workers: <path d="M3 4.5 6.5 8 3 11.5M8.5 11.5H13" />,
  flows: <path d="M2 8h3l2-4 2.5 8L11.5 8H14" />,
  method: <path d="M3 3h10M3 8h7M3 13h9" />,
  projects: (
    <path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h3l1.5 1.8h4.5A1.5 1.5 0 0 1 14 6.3v5.7a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 12V4.5Z" />
  ),
  ci: (
    <>
      <circle cx="4.5" cy="4" r="1.5" />
      <circle cx="11.5" cy="12" r="1.5" />
      <path d="M4.5 5.5V12M4.5 8c0 2 7 0 7 2.5" />
    </>
  ),
  jobs: (
    <>
      <path d="M3 8h2.5L7 4l2 8 1.5-4H13" />
    </>
  ),
  advisor: (
    <>
      <path d="M8 2.2 14 13H2L8 2.2Z" />
      <path d="M8 6.6v3M8 11.4v.1" />
    </>
  ),
  system: (
    <>
      <circle cx="8" cy="8" r="2" />
      <path d="M8 2v2M8 12v2M2 8h2M12 8h2M3.8 3.8l1.4 1.4M10.8 10.8l1.4 1.4M3.8 12.2l1.4-1.4M10.8 5.2l1.4-1.4" />
    </>
  ),
};

function Icon({ name }: { name: IconName }) {
  return (
    <svg
      className="rail-icon"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      {ICONS[name]}
    </svg>
  );
}

/** Keel's single-stroke hull mark. */
function HullMark() {
  return (
    <svg
      className="rail-hull"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      <path d="M3 11.5 10 4l7 7.5" />
      <path d="M5.5 14.5 10 17l4.5-2.5" />
      <path d="M10 4v13" />
    </svg>
  );
}

interface Badge {
  text: string;
  tone: "" | "warn" | "bad";
  label: string;
}
interface Dot {
  tone: "warn" | "bad";
  label: string;
}

function NavItem({
  icon,
  label,
  active,
  title,
  badge,
  dot,
  onClick,
}: {
  icon: IconName;
  label: string;
  active?: boolean;
  title?: string;
  badge?: Badge | null;
  dot?: Dot | null;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className="rail-item"
      aria-current={active ? "page" : undefined}
      title={title}
      onClick={onClick}
    >
      <Icon name={icon} />
      <span className="rail-text">{label}</span>
      {badge && (
        <span
          className={`rail-count ${badge.tone}`}
          aria-label={badge.label}
          title={badge.label}
        >
          {badge.text}
        </span>
      )}
      {dot && (
        <span
          className={`rail-dot ${dot.tone}`}
          role="img"
          aria-label={dot.label}
          title={dot.label}
        />
      )}
    </button>
  );
}

/** Red when a core check fails, amber when a receipt is stale, else nothing. */
function networkDot(network: ReturnType<typeof useConsole>["e"]["network"]) {
  const hosts: { data?: { latest?: Record<string, unknown> } }[] =
    Array.isArray(network?.hosts) ? network.hosts : [];
  if (!hosts.length) return null;
  const now = Date.now() / 1000;
  let failing = 0;
  let stale = 0;
  for (const host of hosts) {
    const latest = host.data?.latest;
    if (!latest) {
      stale += 1;
      continue;
    }
    if (CORE_NETWORK_KEYS.some((key) => latest[key] === false)) failing += 1;
    const at = latest.timestamp;
    if (typeof at !== "number" || now - at > STALE_AFTER_S || now - at < -60)
      stale += 1;
  }
  if (failing)
    return {
      tone: "bad",
      label: `${plural(failing, "host")} failing a core network check`,
    } as const;
  if (stale)
    return {
      tone: "warn",
      label: `${plural(stale, "host")} with stale network receipts`,
    } as const;
  return null;
}

export function SidebarRail({
  open,
  onClose,
}: {
  open: boolean;
  onClose: () => void;
}) {
  const c = useConsole();
  const origin = c.e.shell?.topology?.control_plane?.omnigent_url;
  const meta = c.e.shell?.meta;
  const decisions = decisionItems(c);
  const urgent = decisions.filter((d) => d.severity === "urgent").length;
  const warnings = decisions.filter((d) => d.severity === "warning").length;
  const waiting = urgent + warnings;
  const active = scopedWorkers(c).filter(
    (worker) => workerState(worker) !== "Idle",
  ).length;
  const ciRed = c.e.ci?.status === "red";
  const net = networkDot(c.e.network);
  const running = (c.e.jobs ?? []).filter(jobLive).length;
  const recs: { priority: string }[] =
    c.e.advise?.prioritized_recommendations ?? [];
  const governor = c.e.governor;
  const rows = providers(c.e);
  const [mode, modeTone] = modeView(c);
  const [tracingLabel, tracingTone] = tracingState(c.e.tracing);
  const [ciLabel] = ciStates[c.e.ci?.status] ?? ["–", ""];
  const extras: Partial<
    Record<ViewId, Partial<Parameters<typeof NavItem>[0]>>
  > = {
    workers: {
      badge: active
        ? {
            text: String(active),
            tone: "",
            label: `${active} active workers`,
          }
        : null,
    },
    network: { dot: net },
  };

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  const go = (id: ViewId) => {
    c.show(id);
    onClose();
  };
  const act = (run: () => void) => () => {
    run();
    onClose();
  };
  const view = (
    id: ViewId,
    extra: Partial<Parameters<typeof NavItem>[0]> = {},
  ) => {
    const index = VIEWS.findIndex(([key]) => key === id);
    return (
      <NavItem
        key={id}
        icon={id}
        label={VIEWS[index][1]}
        active={c.view === id}
        title={`${VIEWS[index][1]} (${index + 1})`}
        onClick={() => go(id)}
        {...extra}
      />
    );
  };

  return (
    <>
      <div
        className={`rail-scrim ${open ? "is-open" : ""}`}
        aria-hidden="true"
        onClick={onClose}
      />
      <aside
        id="rail"
        className={`rail ${open ? "is-open" : ""}`}
        aria-label="Keel navigation"
      >
        <div className="rail-brand">
          <HullMark />
          <a
            className="rail-word"
            href="/"
            title={meta?.version ? `Keel v${meta.version}` : "Keel"}
          >
            Keel
          </a>
          {typeof origin === "string" &&
            /^https:\/\/[a-z0-9.:[\]\-]+$/i.test(origin) && (
              <a
                className="control-link"
                href={origin}
                target="_blank"
                rel="noopener noreferrer"
              >
                Omnigent <span aria-hidden="true">↗</span>
              </a>
            )}
          {meta && (
            <span
              className="rail-rung"
              title={meta.config_loaded ? `Rung ${meta.rung}` : "No manifest"}
            >
              {meta.config_loaded ? `R${meta.rung}` : "R–"}
            </span>
          )}
        </div>

        <div className="rail-scroll">
          {RAIL_SECTIONS.map((section) => (
            <section
              key={section.id}
              className="rail-group"
              aria-labelledby={`rail-g-${section.id}`}
            >
              <h2 id={`rail-g-${section.id}`} className="rail-label">
                {section.label}
              </h2>
              <nav className="rail-nav" aria-label={section.label}>
                {section.views.map((id) => view(id, extras[id]))}
              </nav>
            </section>
          ))}
        </div>

        <div className="rail-foot">
          {(waiting > 0 || ciRed || running > 0 || recs.length > 0) && (
            <nav className="rail-nav" aria-label="Attention">
              {waiting > 0 && (
                <NavItem
                  icon="waiting"
                  label="Waiting"
                  title="Open the decision queue"
                  badge={{
                    text: String(waiting),
                    tone: "warn",
                    label: urgent
                      ? `${waiting} waiting on you, ${urgent} urgent`
                      : `${waiting} waiting on you`,
                  }}
                  onClick={act(() => openWaiting(c))}
                />
              )}
              {ciRed && (
                <NavItem
                  icon="ci"
                  label="CI & PRs"
                  title="CI allowance and preemption"
                  dot={{ tone: "bad", label: `CI ${ciLabel.toLowerCase()}` }}
                  onClick={act(() => openCi(c))}
                />
              )}
              {running > 0 && (
                <NavItem
                  icon="jobs"
                  label="Jobs"
                  title="Open jobs and receipts"
                  badge={{
                    text: String(running),
                    tone: "",
                    label: `${running} running`,
                  }}
                  onClick={act(() => openJobs(c))}
                />
              )}
              {recs.length > 0 && (
                <div
                  className="rail-advisor"
                  role="group"
                  aria-label="Advisor findings"
                >
                  <Icon name="advisor" />
                  <span className="rail-text">Advisor</span>
                  {(["high", "medium", "low"] as const).map((priority) => {
                    const count = recs.filter(
                      (rec) => rec.priority === priority,
                    ).length;
                    if (!count) return null;
                    const [label, tone] = priorities[priority];
                    return (
                      <button
                        key={priority}
                        type="button"
                        className={`rail-chip ${tone}`}
                        title={`${plural(count, "finding")} at ${priority} priority`}
                        aria-label={`${plural(count, "finding")} at ${priority} priority`}
                        onClick={act(() => openTriage(c, priority))}
                      >
                        {priority === "medium" ? "Med" : label} {count}
                      </button>
                    );
                  })}
                </div>
              )}
            </nav>
          )}
          <details className="rail-system">
            <summary>
              <Icon name="system" />
              <span className="rail-text">Health</span>
              {governor && (
                <span
                  className={`rail-state ${governorTones[governor.state] ?? ""}`}
                >
                  {governor.state}
                </span>
              )}
            </summary>
            <div className="rail-system-body">
              <button
                type="button"
                className="rail-row"
                disabled={!governor}
                onClick={act(() => openGovernor(c))}
              >
                <span>Governor</span>
                <b className={governor ? governorTones[governor.state] : ""}>
                  {governor
                    ? governor.state
                    : c.e.probing
                      ? "Checking…"
                      : "Unavailable"}
                </b>
              </button>
              {rows.map((provider) => (
                <button
                  key={provider.id}
                  type="button"
                  className="rail-row"
                  title={provider.tip.join(" · ")}
                  onClick={act(() => openProvider(c, provider.id))}
                >
                  <span>{provider.label}</span>
                  <b className={provider.tone}>
                    {provider.percent != null
                      ? `${provider.row.stale || provider.status === "stale" ? "~" : ""}${provider.percent}%`
                      : provider.short}
                  </b>
                </button>
              ))}
              <button
                type="button"
                className="rail-row"
                onClick={() => go("flows")}
              >
                <span>Tracing</span>
                <b className={tracingTone}>{tracingLabel}</b>
              </button>
              <button
                type="button"
                className="rail-row"
                title="Console mode"
                onClick={act(() => openMode(c))}
              >
                <span>Mode</span>
                <b className={modeTone}>{c.e.session ? mode : "Checking…"}</b>
              </button>
            </div>
          </details>
        </div>
      </aside>
    </>
  );
}

/** The one hairline alert that a stopped fleet shows above the bar. */
export function StopBanner() {
  const c = useConsole();
  const control = c.e.control ?? {};
  const flags = [
    control.paused && "paused",
    control.block_new && "block-new",
    control.revoke_l3 && "L3 revoked",
  ].filter(Boolean);
  if (!flags.length) return null;
  return (
    <div className="stop-alert" role="alert">
      Stop active: {flags.join(" / ")}
    </div>
  );
}

export function TopBar({
  onTheme,
  onToggleRail,
  railOpen,
  busy,
}: {
  onTheme: () => void;
  onToggleRail: () => void;
  railOpen: boolean;
  busy: boolean;
}) {
  const c = useConsole();
  const label = VIEWS.find(([id]) => id === c.view)?.[1] ?? "";
  return (
    <header className="topbar">
      <div className="topbar-left">
        <button
          type="button"
          className="topbar-toggle"
          aria-label="Toggle navigation"
          aria-controls="rail"
          aria-expanded={railOpen}
          onClick={onToggleRail}
        >
          <svg
            viewBox="0 0 16 16"
            width="15"
            height="15"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.4"
            strokeLinecap="round"
            aria-hidden="true"
            focusable="false"
          >
            <path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11" />
          </svg>
        </button>
        <nav className="crumb" aria-label="Breadcrumb">
          <span className="crumb-root">Keel /</span>
          <b aria-current="page">{label}</b>
        </nav>
        <span
          className={`topbar-live ${c.connected ? "" : "is-snapshot"}`}
          role="status"
          title={
            c.unavailable
              ? `${c.unavailable} data sources unavailable · check configuration`
              : "Single-origin operator console"
          }
        >
          <i className={`live-dot ${c.connected ? "good" : ""}`} />
          <span className="topbar-live-text">
            {c.connected ? "Live" : "Snapshot"}
            {c.unavailable ? ` · ${c.unavailable} unavailable` : ""}
          </span>
        </span>
      </div>
      <div className="topbar-right">
        {c.e.factories.length > 0 && (
          <select
            id="factory-filter"
            aria-label="Project factory"
            value={c.factory}
            onChange={(event) => c.setFactory(event.target.value)}
          >
            <option value="">All Factories</option>
            {c.e.factories.map((factory) => (
              <option key={factory.id} value={factory.id}>
                {factory.label ?? factory.id}
              </option>
            ))}
          </select>
        )}
        <button
          id="search"
          type="button"
          className="cmd"
          title="Search workspaces, sessions, projects and decisions (/)"
          onClick={c.openPalette}
        >
          <span className="cmd-label">Search hosts, skills…</span>
          <kbd>⌘K</kbd>
        </button>
        <button
          id="refresh"
          type="button"
          className="tbtn"
          title="Refresh (R)"
          disabled={busy}
          onClick={() => c.refresh(true)}
        >
          Refresh
        </button>
        <button
          type="button"
          className="tbtn"
          aria-label="Toggle theme"
          title="Switch between dark and light"
          onClick={onTheme}
        >
          {c.theme === "dark" ? "Light" : "Dark"}
        </button>
      </div>
    </header>
  );
}
