// Spec 47: tracked Context Hubs, a read-only discovery preview and the
// Plan -> Confirm / Cancel approval flow. Context health never stands in for
// code or build health.
import { useState, type FormEvent } from "react";
import { contextHubAction, contextHubState, useResource } from "../api";
import type { Row } from "../model";

type Issue = { code: string; field: string; message: string };
type Member = {
  repo: string;
  identity: string | null;
  backlink: string;
  checkouts: string[];
};
type EntryPoint = { role: string; path: string };
type Candidate = {
  path: string;
  name: string | null;
  project_id: string | null;
  revision: string | null;
  context_health: string;
  members: Member[];
  issues: Issue[];
  would_read: string[];
  conflict: string | null;
  entry_points: EntryPoint[];
};
type Checkout = {
  path: string;
  remote: string | null;
  linked: string | null;
};
type Grant = {
  project_id: string;
  name: string;
  hub_repo: string;
  approved_revision: string;
  lifecycle: string;
  context_health: string;
  members: Record<string, unknown>;
  suggested_members: Record<string, unknown>;
  document_scope: EntryPoint[];
  access: { repo: string; reason: string } | null;
  eligibility: { reads: boolean; sync: boolean };
};
type Plan = {
  plan_id: string;
  name: string;
  revision: string;
  members: Record<string, unknown>;
  unselected_members: string[];
  document_scope: EntryPoint[];
};
type Preview = {
  candidates: Candidate[];
  unidentified: Checkout[];
  legacy_hints: { path: string; files: string[] }[];
  not_declared: string[];
  audit: Record<string, number | boolean>;
};

const HEALTH: Record<string, [string, string]> = {
  valid: ["Valid", "good"],
  broken: ["Broken", "bad"],
  access_lost: ["Access Lost", "bad"],
  unreachable: ["Unreachable", "warn"],
  not_checked: ["Not Checked", ""],
};
const short = (sha: unknown) => String(sha ?? "").slice(0, 12) || "unknown";
const list = <T,>(value: unknown): T[] =>
  Array.isArray(value) ? (value as T[]) : [];

/** Context health, labelled so it never reads as code or build health. */
export function ContextHealthBadge({ health }: { health: string }) {
  const [label, tone] = HEALTH[health] ?? HEALTH.not_checked;
  return (
    <span className={`pill ${tone} ctx-health`} data-health={health}>
      Context: {label}
    </span>
  );
}

function TrackedHub({
  grant,
  busy,
  act,
}: {
  grant: Grant;
  busy: boolean;
  act: (action: string, body: Row, done: string) => void;
}) {
  const lifecycle = (action: string, extra: Row = {}) =>
    act(
      "lifecycle",
      { project_id: grant.project_id, action, ...extra },
      `${grant.name}: ${action.replace("_", " ")} recorded.`,
    );
  const suggested = Object.keys(grant.suggested_members ?? {});
  return (
    <li className="ctx-hub" aria-label={`Tracked hub ${grant.name}`}>
      <div className="ctx-hub-head">
        <strong>{grant.name}</strong>
        <ContextHealthBadge health={grant.context_health} />
        <span className="pill">Lifecycle: {grant.lifecycle}</span>
      </div>
      <p className="hint">
        {grant.hub_repo} at <code>{short(grant.approved_revision)}</code>. Code
        and build health are reported separately.
      </p>
      <p className="hint">
        Approved repos:{" "}
        {[grant.hub_repo, ...Object.keys(grant.members ?? {})].join(", ")}.
        Documents: {grant.document_scope.map((entry) => entry.path).join(", ")}
      </p>
      {suggested.length > 0 && (
        <p className="hint">
          Suggested by refresh, not approved: {suggested.join(", ")}
        </p>
      )}
      {grant.access && (
        <p className="ctx-alert" role="note">
          Access lost for {grant.access.repo}: {grant.access.reason}. Sync is
          stopped and cached content is not served.
        </p>
      )}
      <div className="ctx-actions">
        {grant.lifecycle === "active" && (
          <button
            type="button"
            disabled={busy}
            onClick={() => lifecycle("pause")}
          >
            Pause
          </button>
        )}
        {grant.lifecycle === "paused" && (
          <button
            type="button"
            disabled={busy}
            onClick={() => lifecycle("resume")}
          >
            Resume
          </button>
        )}
        {grant.lifecycle !== "untracked" && (
          <button
            type="button"
            disabled={busy}
            onClick={() => lifecycle("untrack")}
          >
            Untrack
          </button>
        )}
        {grant.eligibility?.sync && (
          <>
            <button
              type="button"
              disabled={busy}
              onClick={() => lifecycle("refresh")}
            >
              Refresh
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                lifecycle("access_lost", { reason: "Reported from Studio" })
              }
            >
              Report access lost
            </button>
          </>
        )}
      </div>
    </li>
  );
}

function CandidateCard({
  candidate,
  scope,
  busy,
  act,
  onTracked,
}: {
  candidate: Candidate;
  scope: string;
  busy: boolean;
  act: (action: string, body: Row, done: string) => Promise<Row | null>;
  onTracked: () => void;
}) {
  const [selected, setSelected] = useState<string[]>([]);
  const [plan, setPlan] = useState<{ token: string; plan: Plan } | null>(null);
  const valid = candidate.context_health === "valid" && !candidate.conflict;
  const name = candidate.name ?? candidate.path;
  const toggle = (repo: string) =>
    setSelected((now) =>
      now.includes(repo) ? now.filter((r) => r !== repo) : [...now, repo],
    );
  const makePlan = async () => {
    const result = await act(
      "plan",
      { hub_checkout: candidate.path, members: selected, scope },
      `Plan ready for ${name}. Review it, then confirm or cancel.`,
    );
    if (result) setPlan(result as unknown as { token: string; plan: Plan });
  };
  const finish = async (action: "confirm" | "cancel") => {
    if (!plan) return;
    const done =
      action === "confirm"
        ? `${name} is tracked at ${short(plan.plan.revision)}.`
        : `Plan for ${name} cancelled. Nothing was approved.`;
    if (!(await act(action, { token: plan.token }, done))) return;
    setPlan(null);
    if (action === "confirm") onTracked();
  };
  return (
    <li className="ctx-candidate" aria-label={`Candidate ${name}`}>
      <div className="ctx-hub-head">
        <strong>{name}</strong>
        <ContextHealthBadge health={candidate.context_health} />
        <span className="pill">Unapproved</span>
      </div>
      <p className="hint">
        {candidate.path} at <code>{short(candidate.revision)}</code>. Would read
        after approval: {candidate.would_read.join(", ") || "nothing"}.
      </p>
      {candidate.conflict && (
        <p className="ctx-alert" role="note">
          {candidate.conflict}
        </p>
      )}
      {candidate.issues.length > 0 && (
        <ul className="ctx-issues" aria-label={`Issues in ${name}`}>
          {candidate.issues.map((issue, index) => (
            <li key={index}>
              <code>{issue.code}</code> {issue.field}: {issue.message}
            </li>
          ))}
        </ul>
      )}
      {candidate.members.length > 0 && (
        <fieldset className="ctx-members" disabled={!valid || Boolean(plan)}>
          <legend>Member repos to approve (none selected by default)</legend>
          {candidate.members.map((member) => (
            <label key={member.repo}>
              <input
                type="checkbox"
                checked={selected.includes(member.repo)}
                onChange={() => toggle(member.repo)}
              />
              {member.repo}{" "}
              <span className="hint">
                backlink {member.backlink.replace("_", " ")}
                {member.checkouts.length === 0 && ", no local checkout"}
              </span>
            </label>
          ))}
        </fieldset>
      )}
      {!plan ? (
        <div className="ctx-actions">
          <button type="button" disabled={busy || !valid} onClick={makePlan}>
            Plan tracking
          </button>
        </div>
      ) : (
        <div className="ctx-plan" role="group" aria-label="Review plan">
          <p>
            Revision <code>{short(plan.plan.revision)}</code>. Members:{" "}
            {Object.keys(plan.plan.members).join(", ") || "hub only"}. Left
            unapproved: {plan.plan.unselected_members.join(", ") || "none"}.
            Documents:{" "}
            {plan.plan.document_scope.map((entry) => entry.path).join(", ")}.
          </p>
          <div className="ctx-actions">
            <button
              type="button"
              disabled={busy}
              onClick={() => finish("confirm")}
            >
              Confirm
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => finish("cancel")}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
    </li>
  );
}

function LinkCheckout({
  checkout,
  busy,
  act,
}: {
  checkout: Checkout;
  busy: boolean;
  act: (action: string, body: Row, done: string) => Promise<Row | null>;
}) {
  const [repo, setRepo] = useState("");
  const id = `ctx-link-${checkout.path.replace(/[^a-z0-9]/gi, "-")}`;
  const submit = (event: FormEvent) => {
    event.preventDefault();
    void act(
      "link-checkout",
      { repo: repo.trim(), checkout: checkout.path },
      `Linked ${checkout.path} to ${repo.trim()}.`,
    );
  };
  return (
    <li>
      <form className="ctx-link" onSubmit={submit}>
        <span>
          {checkout.path} ({checkout.remote ?? "no origin"}) needs a manual
          link. Keel does not guess SSH aliases.
        </span>
        <label htmlFor={id}>Canonical repo URL</label>
        <input
          id={id}
          type="url"
          inputMode="url"
          placeholder="https://host/owner/repo.git"
          value={repo}
          onChange={(event) => setRepo(event.target.value)}
        />
        <button type="submit" disabled={busy || !repo.trim()}>
          Link checkout
        </button>
      </form>
    </li>
  );
}

/** `active` defers the state read until the Projects workspace is open. */
export function ContextHubPanel({ active = true }: { active?: boolean }) {
  const [revision, setRevision] = useState(0);
  const state = useResource(active ? contextHubState : null, revision);
  if (state.error)
    return (
      <article className="sheet ctx-panel" aria-labelledby="ctx-title">
        <header className="sheet-head">
          <h2 id="ctx-title">Context Hubs</h2>
        </header>
        <div className="ctx-body">
          <p className="ctx-alert" role="status">
            Local operator only. Open an interactive Studio session on this
            machine to view tracked hubs.
          </p>
          <p className="hint">{state.error}</p>
        </div>
      </article>
    );
  return (
    <HubControls
      hubs={list<Grant>(state.data.hubs)}
      loading={state.loading}
      refresh={() => setRevision((n) => n + 1)}
    />
  );
}

function HubControls({
  hubs,
  loading,
  refresh,
}: {
  hubs: Grant[];
  loading: boolean;
  refresh: () => void;
}) {
  const [scope, setScope] = useState("");
  const [preview, setPreview] = useState<Preview | null>(null);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const act = async (action: string, body: Row, done: string) => {
    setBusy(true);
    setError("");
    try {
      const result = await contextHubAction(action, body);
      setMessage(done);
      refresh();
      return result;
    } catch (err) {
      setMessage("");
      setError(err instanceof Error ? err.message : "Request failed.");
      return null;
    } finally {
      setBusy(false);
    }
  };
  const runPreview = async (event: FormEvent) => {
    event.preventDefault();
    const result = await act(
      "preview",
      { scope: scope.trim() },
      "Preview finished. Nothing was fetched, cloned, indexed or approved.",
    );
    if (result) setPreview(result as unknown as Preview);
  };
  // A confirmed hub moves from the candidate list to the tracked list.
  const reloadPreview = () => {
    contextHubAction("preview", { scope: scope.trim() })
      .then((result) => setPreview(result as unknown as Preview))
      .catch(() => setPreview(null));
  };
  const actAndForget = (action: string, body: Row, done: string) => {
    void act(action, body, done);
  };
  const audit = preview?.audit ?? {};

  return (
    <article className="sheet ctx-panel" aria-labelledby="ctx-title">
      <header className="sheet-head">
        <h2 id="ctx-title">Context Hubs</h2>
      </header>
      <div className="ctx-body">
        <p className="hint" role="status" aria-live="polite">
          {message}
        </p>
        {error && (
          <p className="ctx-alert" role="alert">
            {error}
          </p>
        )}
        <section aria-labelledby="ctx-tracked">
          <h3 id="ctx-tracked">Tracked hubs</h3>
          {!hubs.length && (
            <p className="empty">
              {loading ? "Loading tracked hubs…" : "No hub is tracked yet."}
            </p>
          )}
          <ul className="ctx-list">
            {hubs.map((grant) => (
              <TrackedHub
                key={grant.project_id}
                grant={grant}
                busy={busy}
                act={actAndForget}
              />
            ))}
          </ul>
        </section>
        <section aria-labelledby="ctx-discover">
          <h3 id="ctx-discover">Discovered candidates (preview)</h3>
          <form className="ctx-scope" onSubmit={runPreview}>
            <label htmlFor="ctx-scope">Discovery scope</label>
            <input
              id="ctx-scope"
              placeholder="/path/to/a/workspace/folder"
              value={scope}
              onChange={(event) => setScope(event.target.value)}
            />
            <button type="submit" disabled={busy || !scope.trim()}>
              Read-only preview
            </button>
            <span className="hint">
              Reads root manifests in this folder and its direct children. No
              fetch, clone or indexing of sibling repos.
            </span>
          </form>
          {preview && (
            <>
              <p className="hint" aria-label="Preview audit">
                Audit: {String(audit.network_operations ?? 0)} network
                operations, {String(audit.fetches ?? 0)} fetches,{" "}
                {String(audit.clones ?? 0)} clones,{" "}
                {String(audit.indexed_documents ?? 0)} indexed documents,{" "}
                {String(audit.sibling_documents_read ?? 0)} sibling documents
                read.
              </p>
              {!preview.candidates.length && (
                <p className="empty">No untracked hub in this scope.</p>
              )}
              <ul className="ctx-list">
                {preview.candidates.map((candidate) => (
                  <CandidateCard
                    key={`${candidate.path}-${candidate.revision}`}
                    candidate={candidate}
                    scope={scope.trim()}
                    busy={busy}
                    act={act}
                    onTracked={reloadPreview}
                  />
                ))}
              </ul>
              {preview.unidentified.length > 0 && (
                <ul
                  className="ctx-list"
                  aria-label="Checkouts that need a link"
                >
                  {preview.unidentified.map((checkout) => (
                    <LinkCheckout
                      key={checkout.path}
                      checkout={checkout}
                      busy={busy}
                      act={act}
                    />
                  ))}
                </ul>
              )}
              {preview.legacy_hints.length > 0 && (
                <p className="hint">
                  Legacy hints (not authoritative):{" "}
                  {preview.legacy_hints
                    .map((hint) => `${hint.path} (${hint.files.join(", ")})`)
                    .join("; ")}
                </p>
              )}
            </>
          )}
        </section>
      </div>
    </article>
  );
}
