// Add a machine via local discovery, SSH preflight checklist, and Plan -> Confirm.
import { useEffect, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { getJson, postJson } from "../api";
import { Command, Pill } from "./kit";
import { PeerHealthPills, type TailscaleHealth } from "./PeerHealth";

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
  } | null>(null);
  const [error, setError] = useState("");

  // Any new target or probe result needs a fresh key-change confirmation.
  useEffect(() => setRotationConfirmed(false), [probeResult]);

  useEffect(() => {
    if (!open) return;
    setError("");
    setProbeResult(null);
    setFingerprintConfirmed(false);
    setPlan(null);
    setReceipt(null);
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
    if (!probeResult) return;
    setPlanning(true);
    setError("");
    try {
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
      const res = (await postJson("/api/actions/plan", {
        action_id: "host.onboard",
        params,
      })) as unknown as PlanResponse;
      setPlan(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Plan creation failed.");
    } finally {
      setPlanning(false);
    }
  }

  async function confirmPlan() {
    if (!plan || !keyConsented) return;
    setPlanning(true);
    setError("");
    try {
      const res = (await postJson("/api/actions/confirm", {
        plan_id: plan.plan_id,
      })) as { status: string; summary: string; output_preview?: string };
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

  return (
    <Dialog.Root
      open={open}
      onOpenChange={(next) => {
        onOpenChange(next);
        if (!next) {
          setError("");
          setProbeResult(null);
          setPlan(null);
          setReceipt(null);
        }
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content className="modal onboard-modal">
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
                      disabled={!row.supported}
                      title={row.unsupported_reason ?? row.host}
                      onClick={() => pickCandidate(row)}
                    >
                      <span className="onboard-peer-main">
                        <strong>{row.label}</strong>
                        <span className="hint mono">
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

          <div className="controls">
            <button
              type="button"
              className="primary"
              disabled={!interactive || probing || !identity.trim()}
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
                    disabled={planning}
                    onClick={() => void createPlan()}
                  >
                    Review & add machine
                  </button>
                </div>
              )}
            </div>
          )}

          {plan && (
            <div className="onboard-section">
              <h3>3. Confirm changes</h3>
              <p>{plan.summary}</p>
              <pre className="log">{plan.command_preview}</pre>
              <pre className="log">
                {JSON.stringify(plan.affected_paths, null, 2)}
              </pre>
              <div className="controls">
                <button
                  type="button"
                  className="primary"
                  disabled={planning || !keyConsented}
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
