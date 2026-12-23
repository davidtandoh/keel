// Workspace 9: the decision queue as a page. The drawer shows the same queue.
import type { ReactNode } from "react";
import { BrandMark, hasBrandMark } from "../components/BrandMark";
import {
  actionIcon,
  DomainIcon,
  type DomainIconName,
} from "../components/icons";
import { PillIcons, StatusIcon } from "../components/kit";
import { HostMark, hostOs } from "../components/PeerHealth";
import { plural } from "../format";
import { harnessName } from "../vocab";
import {
  DecisionQueue,
  decisionItems,
  isActionableDecision,
} from "../console/inspectors";
import {
  extraDecisionMcpProposals,
  inFactory,
  incompleteDecisionCoverage,
  type Api,
} from "../console/model";
import { useConsole, type Console } from "../console/store";
import { needsYouQueue } from "../console/headline";

/** Icons for the words the queue prints on its severity and source pills. */
const PILL_ICONS: Record<string, DomainIconName> = {
  Urgent: "alert",
  Soon: "alert",
  Account: "lock",
  Job: "worker",
  Hold: "stop",
  Milestone: "loop",
  "MCP proposal": "preview",
  "Method proposal": "experiment",
  "Pending review": "alert",
};

/** The queue's cards are shared with the drawer, so pills match by their text. */
function pillIcon(c: Console, text: string): ReactNode {
  if (text === "Coordinator") return <BrandMark id="coordinator" size={14} />;
  if (Object.hasOwn(PILL_ICONS, text))
    return <DomainIcon name={PILL_ICONS[text]} />;
  const host = text.replace(/^Target · /, "");
  return Object.hasOwn(c.e.shell?.hosts_meta ?? {}, host) ? (
    <HostMark os={hostOs(c.e, host)} />
  ) : null;
}

/** The agent a decision is about: its action target, else its title prefix. */
function decisionHarness(item: Api): string | null {
  const named = [
    item.action_params?.provider,
    item.action_params?.agent,
    String(item.title ?? "").split(/[\s:]/)[0],
  ];
  return named.find(hasBrandMark)?.toLowerCase() ?? null;
}

const VERBS: Partial<Record<DomainIconName, string>> = {
  lock: "Sign in",
  sync: "Refresh",
  cleanup: "Clean up",
  cpu: "Tune",
};

/** What the queue needs, as agents then verbs, before any card is read. */
function QueueKey({ items }: { items: Api[] }) {
  const agents = [...new Set(items.map(decisionHarness))].filter(
    (id): id is string => id != null,
  );
  const verbs = [
    ...new Set(items.map(({ action_id }) => actionIcon(action_id))),
  ].filter((icon): icon is DomainIconName => Boolean(icon && VERBS[icon]));
  if (!agents.length && !verbs.length) return null;
  return (
    <ul className="decision-key" aria-label="In this queue">
      {agents.map((id) => (
        <li key={id}>
          <BrandMark id={id} size={14} className="inline-icon" />
          {harnessName(id)}
        </li>
      ))}
      {verbs.map((icon) => (
        <li key={icon}>
          <DomainIcon name={icon} className="inline-icon" />
          {VERBS[icon]}
        </li>
      ))}
    </ul>
  );
}

export function DecisionsView() {
  const c = useConsole();
  const shown = c.view === "decisions";
  const checking = Boolean(c.decisionsChecking);
  const known = Array.isArray(c.e.decisions?.items) && !c.e.decisions.stale;
  const items = known ? decisionItems(c) : [];
  const extraMcp = known
    ? extraDecisionMcpProposals(c.e.decisions, items).filter(
        (item) => !c.factory || inFactory(c.e, c.factory, item),
      )
    : [];
  const actionable = items.filter(isActionableDecision);
  // The same selector as the rail badge and the Overview banner.
  const queue = needsYouQueue(c);
  const actionableCount = queue.count;
  const notices = items.length - actionable.length;
  const urgent = known ? queue.urgent : 0;
  const gaps =
    incompleteDecisionCoverage(c.e.decisions) ||
    (shown && (c.e.accounts === null || c.e.mates === null));
  const clear =
    known &&
    !checking &&
    !queue.stale &&
    !queue.count &&
    !items.length &&
    !extraMcp.length &&
    !c.factory &&
    !gaps;
  const summary =
    checking && !actionableCount
      ? "Checking decisions…"
      : !actionableCount &&
          (!known || (gaps && !items.length && !extraMcp.length))
        ? "Decisions unavailable"
        : actionableCount
          ? `${queue.label}${urgent ? ` · ${urgent} urgent` : ""}${notices ? ` · ${plural(notices, "notice")}` : ""}`
          : notices
            ? plural(notices, "notice")
            : "";
  return (
    <section
      id="decisions"
      className="view view-decisions"
      aria-label="Decisions"
      hidden={!shown}
    >
      {shown &&
        (clear ? (
          <div className="sheet decisions-clear" role="status">
            <StatusIcon tone="good" />
            <h2>Nothing needs you</h2>
            <p>Approvals and sign-ins will appear here.</p>
          </div>
        ) : (
          <div className="sheet decisions-sheet">
            <header className="sheet-head">
              <h2>Waiting on you</h2>
              <span className="hint" role="status">
                {summary}
              </span>
              <QueueKey items={actionable} />
            </header>
            {queue.workerOnly.length > 0 && (
              <button type="button" onClick={() => c.show("workers")}>
                {plural(queue.workerOnly.length, "worker")} needs input →
                Workers
              </button>
            )}
            {known &&
              (!gaps || items.length > 0 || extraMcp.length > 0) &&
              (!checking || actionableCount > 0) && (
                <div className="decision-list scroll">
                  <PillIcons.Provider value={(text) => pillIcon(c, text)}>
                    {(items.length > 0 ||
                      extraMcp.length > 0 ||
                      !queue.workerOnly.length) && <DecisionQueue c={c} />}
                  </PillIcons.Provider>
                </div>
              )}
          </div>
        ))}
    </section>
  );
}
