// Add a machine via local discovery, SSH preflight checklist, and Plan -> Confirm.
import { useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { getJson, postJson } from "../api";
import { useCapabilities } from "../lib/capabilities";
import { useReturnFocus } from "../lib/returnFocus";
import { Command, Pill } from "./kit";
import {
  HostConnectionCue,
  PeerHealthPills,
  readConnectionMode,
  type ConnectionMode,
  type TailscaleHealth,
} from "./PeerHealth";

interface DiscoveredHost {
  id: string;
  label: string;
  source: string;
  host: string;
  dns_name?: string | null;
  ip?: string | null;
  os: string;
  online: boolean;
  supported: boolean;
  unsupported_reason?: string | null;
  in_fleet: boolean;
  suggested_profile: "laptop" | "station" | "linux-worker";
  suggested_user: string;
  suggested_identity: string;
  tailscale_health?: TailscaleHealth | null;
}

/** The SSH host key a probe offers, with optional Spec 37 provenance. */
interface HostKeyOffer {
  host: string;
  fingerprint: string;
  key_line: string;
  verify_command: string;
  /** `tailscale_coordination` when the key matches coordination `sshHostKeys`. */
  source?: string | null;
  rotation_detected?: boolean | null;
  conflict_detected?: boolean | null;
  previous_fingerprint?: string | null;
  note?: string | null;
}

interface ProbeResponse {
  probe: {
    status:
      | "ok"
      | "unknown_host_key"
      | "host_key_changed"
      | "auth_denied"
      | "unreachable";
    summary: string;
    remote_os?: string | null;
    remote_arch?: string | null;
    remote_user?: string | null;
    host_key?: HostKeyOffer | null;
    auth_help?: {
      tailscale_ssh_command: string;
      authorized_keys_command?: string | null;
      has_local_pubkey: boolean;
    } | null;
    diagnostic: string;
  };
  id: string;
  profile: "laptop" | "station" | "linux-worker";
  identity: string;
  host: string;
  config_path: string;
  yaml_preview?: string | null;
  already_in_fleet: boolean;
}

interface PlanResponse {
  plan_id: string;
  summary: string;
  command_preview: string;
  affected_paths: string[];
  expires_utc: string;
}

const sourceLabels: Record<string, string> = {
  tailscale: "Tailscale",
  ssh_config: "SSH config",
  both: "Tailscale + SSH",
};

type Probe = ProbeResponse["probe"];

/**
 * How the new machine will talk to Keel (P3-5, D8): the live-updates helper,
 * plain SSH by choice, or plain SSH because this server cannot install the
 * helper yet.
 */
export type OnboardMode = "live" | "plain" | "fallback";

export function onboardMode(
  wantLive: boolean,
  canInstall: boolean,
): OnboardMode {
  if (!wantLive) return "plain";
  return canInstall ? "live" : "fallback";
}

/** The plan's plain sentence about the helper. */
export function onboardModeWords(mode: OnboardMode, id: string): string {
  if (mode === "live")
    return `Keel will install the live-updates helper on ${id} over SSH. You can remove it later from the machine's details.`;
  if (mode === "plain")
    return `${id} will use plain SSH only. Nothing is installed on it.`;
  return `This Keel server can't install the live-updates helper yet, so ${id} will use plain SSH only. Nothing is installed on it.`;
}

const FAILED_WORDS = new Set([
  "failed",
  "failure",
  "error",
  "unavailable",
  "skipped",
  "disabled",
]);

/**
 * The connection the receipt proves. Live needs explicit transport evidence
 * (`connection_mode` or `transport_mode`, read by the shared parser) on the
 * receipt or its `live_updates` record; an installed helper alone is not an
 * active connection. Anything else is SSH polling, and onboarding still
 * succeeded.
 */
export function onboardOutcome(
  receipt: Record<string, unknown>,
  mode: OnboardMode,
): { mode: ConnectionMode; note: string } {
  if (mode !== "live")
    return {
      mode: "polling",
      note:
        mode === "plain"
          ? "This machine uses plain SSH. You can turn on live updates later from its details."
          : "This machine uses plain SSH. Live updates can be turned on from its details once this Keel server supports them.",
    };
  const helper = receipt.live_updates;
  const transport =
    readConnectionMode(receipt) ?? readConnectionMode(helper) ?? null;
  if (transport === "live")
    return { mode: "live", note: "Live updates are on for this machine." };
  if (transport === "reconnecting")
    return {
      mode: "reconnecting",
      note: "The live-updates helper is installed and Keel is still connecting to it. Until then this machine is checked over SSH.",
    };
  const status =
    helper && typeof helper === "object"
      ? (helper as Record<string, unknown>).status
      : helper;
  const failed =
    status === false || FAILED_WORDS.has(String(status ?? "").toLowerCase());
  return {
    mode: "polling",
    note: failed
      ? "The live-updates helper couldn't be set up, so this machine uses plain SSH. You can retry from its details."
      : status === undefined || status === null
        ? "Keel hasn't confirmed the live-updates helper, so this machine uses plain SSH for now. You can retry from its details."
        : "The live-updates helper is installed, but Keel hasn't confirmed a live connection yet, so this machine uses SSH polling for now.",
  };
}

/** A changed or disputed key: fails closed until the operator confirms. */
export const keyChangeDetected = (probe: Probe): boolean =>
  probe.status === "host_key_changed" ||
  probe.host_key?.rotation_detected === true ||
  probe.host_key?.conflict_detected === true;

/** A clean match against Tailscale coordination `sshHostKeys`. */
export const verifiedByCoordination = (probe: Probe): boolean =>
  probe.host_key?.source === "tailscale_coordination" &&
  !keyChangeDetected(probe);

function checklistPill(
  status: ProbeResponse["probe"]["status"],
  already: boolean,
): [string, string] {
  if (status === "ok") return ["Ready", "good"];
  if (status === "unknown_host_key") return ["Verify host key", "warn"];
  if (status === "auth_denied") return ["Needs SSH auth", "warn"];
  if (status === "host_key_changed") return ["Key mismatch", "bad"];
  if (already) return ["In fleet", ""];
  return ["Unreachable", "bad"];
}

export function AddMachineModal({
  open,
  onOpenChange,
  interactive,
  onAdded,
}: {
  open: boolean;
  onOpenChange: (value: boolean) => void;
  interactive: boolean;
  onAdded: () => void;
}) {
  const returnFocus = useReturnFocus();
  const [discovering, setDiscovering] = useState(false);
  const [candidates, setCandidates] = useState<DiscoveredHost[]>([]);
  const [notes, setNotes] = useState<string[]>([]);
  const [selectedHost, setSelectedHost] = useState("");
  const [identity, setIdentity] = useState("");
  const [hostId, setHostId] = useState("");
  const [profile, setProfile] = useState<"linux-worker" | "station">(
    "linux-worker",
  );
  const [probing, setProbing] = useState(false);
  const [probeResult, setProbeResult] = useState<ProbeResponse | null>(null);
  const [fingerprintConfirmed, setFingerprintConfirmed] = useState(false);
  const [rotationConfirmed, setRotationConfirmed] = useState(false);
  const [authTab, setAuthTab] = useState<"tailscale" | "key">("tailscale");
  const [planning, setPlanning] = useState(false);
  const [plan, setPlan] = useState<PlanResponse | null>(null);
  const [receipt, setReceipt] = useState<{
    status: string;
    summary: string;
    output_preview?: string;
    live_updates?: unknown;
    connection_mode?: unknown;
  } | null>(null);
  const [error, setError] = useState("");
  // D8: live updates are on by default, with a visible plain-SSH opt-out.
  const [wantLive, setWantLive] = useState(true);
  // The exact target and mode the shown plan was prepared for. Confirm is
  // bound to it, so a later change can never apply an unreviewed plan.
  const [reviewed, setReviewed] = useState<{
    key: string;
    mode: OnboardMode;
  } | null>(null);
  // Each plan request gets a number; only the latest may land.
  const planSeq = useRef(0);
  const caps = useCapabilities(open);
  const mode = onboardMode(wantLive, caps.onboardLiveUpdates);
  const planMode = reviewed?.mode ?? null;

  // Any new target or probe result needs a fresh key-change confirmation.
  useEffect(() => setRotationConfirmed(false), [probeResult]);

  useEffect(() => {
    if (!open) return;
    setError("");
    setProbeResult(null);
    setFingerprintConfirmed(false);
    setPlan(null);
    setReceipt(null);
    setWantLive(true);
    setReviewed(null);
    setDiscovering(true);
    let cancelled = false;
    void getJson("/api/hosts/discover")
      .then((res) => {
        if (cancelled) return;
        const rows = Array.isArray(res.candidates)
          ? (res.candidates as DiscoveredHost[])
          : [];
        setCandidates(rows);
        setNotes(
          Array.isArray(res.notes)
            ? res.notes.map((entry) => String(entry))
            : [],
        );
        const preferred = rows.find(
          (row) => row.supported && !row.in_fleet && row.online,
        );
        if (preferred) {
          setSelectedHost(preferred.host);
          setIdentity(preferred.suggested_identity);
          setHostId(preferred.id);
          setProfile(
            preferred.suggested_profile === "station"
              ? "station"
              : "linux-worker",
          );
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(
            err instanceof Error ? err.message : "Could not discover peers.",
          );
        }
      })
      .finally(() => {
        if (!cancelled) setDiscovering(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open]);

  function pickCandidate(row: DiscoveredHost) {
    setSelectedHost(row.host);
    setIdentity(row.suggested_identity);
    setHostId(row.id);
    setProfile(
      row.suggested_profile === "station" ? "station" : "linux-worker",
    );
    setProbeResult(null);
    setFingerprintConfirmed(false);
    setPlan(null);
    setReceipt(null);
    setError("");
  }

  async function runProbe() {
    if (!identity.trim()) return;
    setProbing(true);
    setError("");
    setPlan(null);
    setReceipt(null);
    try {
      const payload: Record<string, string> = {
        identity: identity.trim(),
        profile,
      };
      if (hostId.trim()) payload.id = hostId.trim();
      if (selectedHost.trim()) payload.host = selectedHost.trim();
      const res = (await postJson(
        "/api/hosts/probe",
        payload,
      )) as unknown as ProbeResponse;
      setProbeResult(res);
      setFingerprintConfirmed(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : "SSH probe failed.");
    } finally {
      setProbing(false);
    }
  }

  async function createPlan() {
    if (!planRequest) return;
    const seq = ++planSeq.current;
    const request = planRequest;
    setPlanning(true);
    setError("");
    try {
      const res = (await postJson("/api/actions/plan", {
        action_id: "host.onboard",
        params: request.params,
      })) as unknown as PlanResponse;
      // A superseded request (inputs changed, modal closed) never lands.
      if (seq !== planSeq.current) return;
      setPlan(res);
      setReviewed({ key: request.key, mode: request.mode });
    } catch (err) {
      if (seq === planSeq.current)
        setError(err instanceof Error ? err.message : "Plan creation failed.");
    } finally {
      if (seq === planSeq.current) setPlanning(false);
    }
  }

  async function confirmPlan() {
    if (!plan || !keyConsented || !planRequest) return;
    if (reviewed?.key !== planRequest.key) return;
    setPlanning(true);
    setError("");
    try {
      const res = (await postJson("/api/actions/confirm", {
        plan_id: plan.plan_id,
      })) as {
        status: string;
        summary: string;
        output_preview?: string;
        live_updates?: unknown;
      };
      setReceipt(res);
      setPlan(null);
      if (res.status === "succeeded") {
        onAdded();
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Onboarding apply failed.");
    } finally {
      setPlanning(false);
    }
  }

  const keyChange = probeResult ? keyChangeDetected(probeResult.probe) : false;
  const verified = probeResult
    ? verifiedByCoordination(probeResult.probe)
    : false;
  const conflict = probeResult?.probe.host_key?.conflict_detected === true;
  // A key-changing probe needs the explicit rotation tick; a new key needs a
  // manual fingerprint check unless coordination already vouched for it.
  const keyConsented = Boolean(
    probeResult &&
    (keyChange
      ? rotationConfirmed && probeResult.probe.host_key?.key_line
      : probeResult.probe.status === "ok" ||
        (probeResult.probe.status === "unknown_host_key" &&
          probeResult.probe.host_key?.key_line &&
          (verified || fingerprintConfirmed))),
  );
  const canCreatePlan = Boolean(
    interactive &&
    probeResult &&
    !probeResult.already_in_fleet &&
    probeResult.yaml_preview &&
    keyConsented,
  );

  // The params a plan would be prepared with now, and their fingerprint.
  let planRequest: {
    params: Record<string, string | boolean>;
    key: string;
    mode: OnboardMode;
  } | null = null;
  if (probeResult) {
    const params: Record<string, string | boolean> = {
      id: probeResult.id,
      profile: probeResult.profile,
      identity: probeResult.identity,
    };
    const { probe } = probeResult;
    const keyLine = probe.host_key?.key_line;
    if (
      keyLine &&
      keyConsented &&
      (probe.status !== "ok" || keyChangeDetected(probe))
    )
      params.pin_host_key = keyLine;
    if (keyChangeDetected(probe) && rotationConfirmed)
      params.confirm_key_rotation = true;
    // Only a server that advertises the field is asked for the helper.
    if (caps.onboardLiveUpdates) params.live_updates = mode === "live";
    planRequest = {
      params,
      mode,
      key: JSON.stringify([probeResult.host, params, mode]),
    };
  }
  const currentKey = planRequest?.key ?? "";

  // Any change to the target, key consent or mode discards a shown plan and
  // supersedes one still being prepared.
  useEffect(() => {
    planSeq.current += 1;
    setPlanning(false);
    setPlan(null);
    setReviewed(null);
  }, [currentKey, open]);

  return (
    <Dialog.Root
      open={open}
      onOpenChange={(next) => {
        onOpenChange(next);
        if (!next) {
          planSeq.current += 1;
          setError("");
          setProbeResult(null);
          setPlan(null);
          setReceipt(null);
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content className="modal onboard-modal" {...returnFocus}>
          <p className="eyebrow">Fleet onboarding</p>
          <Dialog.Title>Add machine</Dialog.Title>
          <Dialog.Description className="hint">
            Pick a Tailscale peer or direct SSH host, test connectivity without
            passwords or private keys, and confirm updates to{" "}
            <code>~/.config/keel/fleet.yaml</code>.
          </Dialog.Description>

          {!interactive && (
            <p className="hint warn" role="status">
              Discovery is read-only here. Open Studio directly on loopback
              without <code>--read-only</code> to test and add machines.
            </p>
          )}

          <div className="onboard-section">
            <h3>1. On your network</h3>
            {discovering ? (
              <p className="hint">Checking Tailscale peers and SSH config…</p>
            ) : candidates.length ? (
              <div
                className="onboard-peers"
                role="listbox"
                aria-label="Discovered machines"
              >
                {candidates.map((row) => {
                  const selected =
                    identity === row.suggested_identity ||
                    selectedHost === row.host;
                  const [badge, tone] = row.in_fleet
                    ? ["In fleet", "good"]
                    : !row.supported
                      ? ["Unsupported", "warn"]
                      : row.online
                        ? ["Online", "good"]
                        : ["Offline", "bad"];
                  return (
                    <button
                      key={`${row.source}:${row.id}:${row.host}`}
                      type="button"
                      className={`onboard-peer${selected ? " selected" : ""}`}
                      disabled={!row.supported || planning}
                      title={row.unsupported_reason ?? row.host}
                      onClick={() => pickCandidate(row)}
                    >
                      <span className="onboard-peer-main">
                        <strong>{row.label}</strong>
                        <span className="hint">
                          {row.ip ?? row.host} · {row.os} ·{" "}
                          {sourceLabels[row.source] ?? row.source}
                        </span>
                        {!row.supported && row.unsupported_reason && (
                          <span className="hint">{row.unsupported_reason}</span>
                        )}
                      </span>
                      <span className="onboard-peer-pills">
                        <PeerHealthPills health={row.tailscale_health} />
                        <Pill tone={tone}>{badge}</Pill>
                      </span>
                    </button>
                  );
                })}
              </div>
            ) : (
              <p className="hint">
                No Tailscale peers or direct SSH aliases found. Enter{" "}
                <code>user@host</code> manually below.
              </p>
            )}
            {notes.map((note, idx) => (
              <p key={idx} className="hint">
                {note}
              </p>
            ))}
          </div>

          <div className="onboard-fields">
            <label className="field">
              <span>SSH destination (user@host or alias)</span>
              <input
                type="text"
                value={identity}
                disabled={planning}
                placeholder="operator@linux-worker.tailnet.ts.net"
                onChange={(e) => {
                  setIdentity(e.target.value);
                  setSelectedHost("");
                  setProbeResult(null);
                  setPlan(null);
                }}
              />
            </label>
            <label className="field">
              <span>Host ID</span>
              <input
                type="text"
                value={hostId}
                disabled={planning}
                placeholder="linux-worker"
                onChange={(e) => {
                  setHostId(e.target.value);
                  setProbeResult(null);
                  setPlan(null);
                }}
              />
            </label>
            <label className="field">
              <span>Role profile</span>
              <select
                value={profile}
                disabled={planning}
                onChange={(e) => {
                  setProfile(
                    e.target.value === "station" ? "station" : "linux-worker",
                  );
                  setProbeResult(null);
                  setPlan(null);
                }}
              >
                <option value="linux-worker">linux-worker</option>
                <option value="station">station (macOS)</option>
              </select>
            </label>
          </div>

          <fieldset className="onboard-live">
            <legend>How Keel stays in touch</legend>
            <label className="onboard-live-choice">
              <input
                type="radio"
                name="onboard-live"
                checked={wantLive}
                disabled={planning || Boolean(plan)}
                onChange={() => setWantLive(true)}
              />
              <span>
                <strong>Enable live updates (recommended)</strong>
                <span className="hint">
                  Keel sets up a small helper on this machine over SSH. You can
                  remove it later.
                </span>
              </span>
            </label>
            <label className="onboard-live-choice">
              <input
                type="radio"
                name="onboard-live"
                checked={!wantLive}
                disabled={planning || Boolean(plan)}
                onChange={() => setWantLive(false)}
              />
              <span>
                <strong>Use plain SSH only</strong>
                <span className="hint">
                  Keel checks this machine over SSH every few seconds. Nothing
                  is installed.
                </span>
              </span>
            </label>
            {wantLive && caps.loaded && !caps.onboardLiveUpdates && (
              <p className="hint" role="note">
                This Keel server can't install the helper yet, so the machine is
                added on plain SSH. Adding it still works.
              </p>
            )}
            <details className="onboard-live-details">
              <summary>Details: what gets installed</summary>
              <ul>
                <li>
                  A small Keel helper program in your home folder on that
                  machine, started by a user-level service. No root access.
                </li>
                <li>
                  It reports back over the same SSH connection Keel already
                  uses. No new ports are opened.
                </li>
                <li>
                  Remove it any time from the machine's details; Keel then falls
                  back to plain SSH.
                </li>
              </ul>
            </details>
          </fieldset>

          <div className="controls">
            <button
              type="button"
              className="primary"
              disabled={!interactive || probing || planning || !identity.trim()}
              onClick={() => void runProbe()}
            >
              {probing
                ? "Testing SSH…"
                : probeResult
                  ? "Retry test"
                  : "Test & preview"}
            </button>
          </div>

          {probeResult && (
            <div className="onboard-section">
              <div className="onboard-check-head">
                <h3>2. Preflight checklist</h3>
                <Pill
                  tone={
                    checklistPill(
                      probeResult.probe.status,
                      probeResult.already_in_fleet,
                    )[1]
                  }
                >
                  {
                    checklistPill(
                      probeResult.probe.status,
                      probeResult.already_in_fleet,
                    )[0]
                  }
                </Pill>
              </div>
              <ul className="onboard-checks">
                <li>
                  <strong>1. Address validated</strong>
                  <span className="hint">{probeResult.identity}</span>
                </li>
                <li>
                  <strong>2. Host key</strong>
                  <span className="hint">
                    {conflict
                      ? "OpenSSH and Tailscale coordination disagree on this host key."
                      : keyChange
                        ? "Host key changed since it was pinned. Confirm the rotation below."
                        : verified
                          ? "Verified via Tailscale coordination"
                          : probeResult.probe.status === "unknown_host_key"
                            ? "New key not yet pinned in ~/.config/keel/known_hosts"
                            : probeResult.probe.status === "host_key_changed"
                              ? "Host key changed! Inspect manually in a terminal before trusting."
                              : probeResult.probe.status === "unreachable"
                                ? probeResult.probe.diagnostic ||
                                  "Connection failed"
                                : "Trusted"}
                  </span>
                </li>
                <li>
                  <strong>3. SSH authentication</strong>
                  <span className="hint">
                    {probeResult.probe.status === "ok"
                      ? `Authenticated as ${probeResult.probe.remote_user ?? "remote"} (${probeResult.probe.remote_os ?? "?"}/${probeResult.probe.remote_arch ?? "?"})`
                      : probeResult.probe.summary}
                  </span>
                </li>
                <li>
                  <strong>4. Fleet manifest</strong>
                  <span className="hint">
                    {probeResult.already_in_fleet
                      ? "Host ID is already declared in fleet config."
                      : `Ready to update ${probeResult.config_path}`}
                  </span>
                </li>
              </ul>

              {keyChange && probeResult.probe.host_key && (
                <div
                  className={`onboard-remedy is-key-change${conflict ? " is-conflict" : ""}`}
                  role="alert"
                >
                  <h4>
                    {conflict
                      ? "Host key conflict between OpenSSH and Tailscale SSH"
                      : "Host key changed"}
                  </h4>
                  <dl className="onboard-fingerprints">
                    <dt>Previous</dt>
                    <dd>
                      {probeResult.probe.host_key.previous_fingerprint ??
                        "Not recorded"}
                    </dd>
                    <dt>Offered</dt>
                    <dd>{probeResult.probe.host_key.fingerprint}</dd>
                  </dl>
                  {probeResult.probe.host_key.note && (
                    <p className="hint">{probeResult.probe.host_key.note}</p>
                  )}
                  <p className="hint">
                    Check the key on the worker before you trust it:
                  </p>
                  <Command text={probeResult.probe.host_key.verify_command} />
                  <label className="onboard-consent">
                    <input
                      type="checkbox"
                      checked={rotationConfirmed}
                      disabled={planning}
                      onChange={(e) => setRotationConfirmed(e.target.checked)}
                    />
                    <span>Confirm host key change (update known_hosts)</span>
                  </label>
                </div>
              )}

              {verified && probeResult.probe.host_key && (
                <div className="onboard-remedy">
                  <div className="onboard-verified">
                    <Pill tone="good">Verified via Tailscale coordination</Pill>
                    <code>{probeResult.probe.host_key.fingerprint}</code>
                  </div>
                  <p className="hint">
                    The tailnet coordination server advertises this host key, so
                    Keel pins it without a manual fingerprint check.
                  </p>
                </div>
              )}

              {!keyChange &&
                !verified &&
                probeResult.probe.status === "unknown_host_key" &&
                probeResult.probe.host_key && (
                  <div className="onboard-remedy">
                    <p>
                      Verify this ed25519 fingerprint against the worker before
                      pinning into <code>~/.config/keel/known_hosts</code>:
                    </p>
                    <pre className="log">
                      {probeResult.probe.host_key.fingerprint}
                    </pre>
                    <p className="hint">Check on the worker:</p>
                    <Command text={probeResult.probe.host_key.verify_command} />
                    <label className="onboard-consent">
                      <input
                        type="checkbox"
                        checked={fingerprintConfirmed}
                        disabled={planning}
                        onChange={(e) =>
                          setFingerprintConfirmed(e.target.checked)
                        }
                      />
                      <span>
                        I verified this fingerprint — pin to{" "}
                        <code>~/.config/keel/known_hosts</code>
                      </span>
                    </label>
                  </div>
                )}

              {probeResult.probe.status === "auth_denied" &&
                probeResult.probe.auth_help && (
                  <div className="onboard-remedy">
                    <p>
                      Authorize SSH on the worker once, then click{" "}
                      <strong>Retry test</strong>:
                    </p>
                    <div
                      className="onboard-tabs"
                      role="tablist"
                      aria-label="SSH authorization options"
                    >
                      <button
                        type="button"
                        role="tab"
                        aria-selected={authTab === "tailscale"}
                        onClick={() => setAuthTab("tailscale")}
                      >
                        Tailscale SSH
                      </button>
                      <button
                        type="button"
                        role="tab"
                        aria-selected={authTab === "key"}
                        onClick={() => setAuthTab("key")}
                      >
                        SSH pubkey
                      </button>
                    </div>
                    {authTab === "tailscale" ? (
                      <Command
                        text={probeResult.probe.auth_help.tailscale_ssh_command}
                      />
                    ) : probeResult.probe.auth_help.authorized_keys_command ? (
                      <Command
                        text={
                          probeResult.probe.auth_help.authorized_keys_command
                        }
                      />
                    ) : (
                      <p className="hint">
                        No <code>~/.ssh/id_ed25519.pub</code> or{" "}
                        <code>id_rsa.pub</code> found locally. Generate one with{" "}
                        <code>ssh-keygen -t ed25519</code> or use Tailscale SSH.
                      </p>
                    )}
                  </div>
                )}

              {probeResult.yaml_preview && (
                <details open={canCreatePlan}>
                  <summary>Preview fleet config diff</summary>
                  <pre className="log">{probeResult.yaml_preview}</pre>
                </details>
              )}

              {!plan && !receipt && canCreatePlan && (
                <div className="controls">
                  <button
                    type="button"
                    className="primary"
                    disabled={planning || !caps.loaded}
                    aria-describedby={
                      caps.loaded ? undefined : "onboard-caps-checking"
                    }
                    onClick={() => void createPlan()}
                  >
                    {planning ? "Preparing plan…" : "Review & add machine"}
                  </button>
                  {!caps.loaded && (
                    <span
                      className="hint"
                      role="status"
                      id="onboard-caps-checking"
                    >
                      Checking what this Keel server supports…
                    </span>
                  )}
                </div>
              )}
            </div>
          )}

          {plan && (
            <div className="onboard-section">
              <h3>3. Confirm changes</h3>
              <p>{plan.summary}</p>
              <p className="onboard-mode" data-mode={planMode ?? mode}>
                <strong>
                  {(planMode ?? mode) === "live"
                    ? "Live updates helper: will be installed"
                    : "Plain SSH only: nothing is installed"}
                </strong>{" "}
                {onboardModeWords(planMode ?? mode, probeResult?.id ?? hostId)}
              </p>
              <pre className="log">{plan.command_preview}</pre>
              <pre className="log">
                {JSON.stringify(plan.affected_paths, null, 2)}
              </pre>
              <div className="controls">
                <button
                  type="button"
                  className="primary"
                  disabled={
                    planning ||
                    !keyConsented ||
                    reviewed?.key !== planRequest?.key
                  }
                  onClick={() => void confirmPlan()}
                >
                  Confirm & add machine
                </button>
              </div>
            </div>
          )}

          {receipt && (
            <div className="onboard-section" role="status">
              <h3>
                {receipt.status === "succeeded"
                  ? "Machine added"
                  : "Apply failed"}
              </h3>
              <p>{receipt.output_preview || receipt.summary}</p>
              {receipt.status === "succeeded" &&
                (() => {
                  const outcome = onboardOutcome(receipt, planMode ?? mode);
                  return (
                    <p className="onboard-outcome">
                      <HostConnectionCue mode={outcome.mode} /> {outcome.note}
                    </p>
                  );
                })()}
            </div>
          )}

          {error && (
            <p role="alert" className="hint bad">
              {error}
            </p>
          )}

          <div className="controls">
            <Dialog.Close>{receipt ? "Done" : "Close"}</Dialog.Close>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
