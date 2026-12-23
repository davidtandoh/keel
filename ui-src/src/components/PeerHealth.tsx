// Passive Tailscale peer health (Spec 37): compact pills for key expiry,
// reachability and the WireGuard path. Every field is optional, so hosts
// without `tailscale_health` render nothing.
import type { Evidence } from "../console/model";
import { allocateGroupTints } from "../lib/groupTint";
import { BrandMark } from "./BrandMark";
import { DomainIcon } from "./icons";
import { StateGlyph, type DeliveryMode } from "./kit";

export interface TailscaleHealth {
  online?: boolean | null;
  last_seen?: string | null;
  key_expiry?: string | null;
  key_expiring_soon?: boolean | null;
  path_kind?: string | null;
}

const asHealth = (value: unknown): TailscaleHealth | null =>
  value && typeof value === "object" && !Array.isArray(value)
    ? (value as TailscaleHealth)
    : null;

/** Health for one host: declared metadata first, then network receipts. */
export function hostHealth(e: Evidence, host: string): TailscaleHealth | null {
  const declared = asHealth(e.shell?.hosts_meta?.[host]?.tailscale_health);
  if (declared) return declared;
  const reports: unknown = e.network?.hosts;
  if (!Array.isArray(reports)) return null;
  const report = reports.find(
    (entry) => entry?.id === host || entry?.host === host,
  );
  return asHealth(report?.tailscale_health);
}

/** The operating system a host last reported. Nothing is guessed. */
export function hostOs(e: Evidence, host: string): string | undefined {
  const hosts: unknown = e.status?.hosts;
  if (!Array.isArray(hosts)) return undefined;
  const os = hosts.find((entry) => entry?.id === host)?.data?.os;
  return typeof os === "string" && os.trim() ? os : undefined;
}

/** A host's operating system mark, or the plain machine icon without a report. */
export const HostMark = ({
  os,
  className,
}: {
  os?: string;
  className?: string;
}) =>
  os ? (
    <BrandMark id={os} size={14} className={className} />
  ) : (
    <DomainIcon name="host" className={className} />
  );

// Unknown path kinds render nothing rather than a guess.
const PATHS: Record<string, [label: string, tone: string, title: string]> = {
  direct: ["Direct", "", "Direct WireGuard path"],
  peer_relay: [
    "Peer Relay",
    "warn",
    "Relayed through a Tailscale peer relay; may be slower than direct",
  ],
  derp: [
    "DERP",
    "warn",
    "Relayed through a Tailscale DERP server; expect higher latency",
  ],
};

export function PeerHealthPills({
  health,
}: {
  health: TailscaleHealth | null | undefined;
}) {
  const h = asHealth(health);
  if (!h) return null;
  const path = typeof h.path_kind === "string" ? PATHS[h.path_kind] : undefined;
  const offline = h.online === false;
  const expiring = h.key_expiring_soon === true;
  if (!path && !offline && !expiring) return null;
  return (
    <span className="peer-health" aria-label="Tailscale peer health">
      <BrandMark id="tailscale" size={14} />
      {expiring && (
        <span
          className="pill warn"
          title={
            h.key_expiry
              ? `Tailscale node key expires ${h.key_expiry}`
              : "Tailscale node key expires within 7 days"
          }
        >
          Key expires &lt;7d
        </span>
      )}
      {offline && (
        <span
          className="pill peer-offline"
          title={h.last_seen ? `Last seen ${h.last_seen}` : "Peer offline"}
        >
          Offline
        </span>
      )}
      {path && !offline && (
        <span className={`pill ${path[1]}`} title={path[2]}>
          {path[0]}
        </span>
      )}
    </span>
  );
}

// --- Host connection mode (P2-9, decision D8) ---------------------------------

/** How Keel hears from a remote host. Local hosts have no mode. */
export type ConnectionMode = "live" | "polling" | "reconnecting";

const LIVE_WORDS = new Set(["live", "daemon", "push", "stream", "streaming"]);
const POLL_WORDS = new Set(["ssh", "polling", "ssh_polling", "poll", "plain"]);
const RECONNECT_WORDS = new Set(["reconnecting", "reconnect", "recovering"]);

/**
 * The connection mode a record states in `connection_mode` or
 * `transport_mode`, or null when it states none. Shared by host evidence and
 * onboarding receipts so both read transport the same way.
 */
export function readConnectionMode(source: unknown): ConnectionMode | null {
  if (!source || typeof source !== "object") return null;
  const row = source as Record<string, unknown>;
  for (const field of ["connection_mode", "transport_mode"]) {
    const raw = row[field];
    if (typeof raw !== "string") continue;
    const word = raw.trim().toLowerCase();
    if (RECONNECT_WORDS.has(word)) return "reconnecting";
    if (LIVE_WORDS.has(word)) return "live";
    if (POLL_WORDS.has(word)) return "polling";
  }
  return null;
}

/** True when status reports or Tailscale health mark a host offline. */
export function isHostOffline(e: Evidence, host: string): boolean {
  const report = Array.isArray(e.status?.hosts)
    ? e.status.hosts.find((entry: { id?: string }) => entry?.id === host)
    : undefined;
  if (
    report &&
    (report.status === "unavailable" || (!report.data && Boolean(report.error)))
  ) {
    return true;
  }
  return hostHealth(e, host)?.online === false;
}

/**
 * A host's connection mode from the API. Explicit `connection_mode` or
 * `transport_mode` fields win (host metadata, then the status report, then
 * network receipts). Otherwise a declared SSH host is polled over SSH and a
 * local host has no mode. Offline hosts return null so "SSH polling" is
 * never shown beside an offline machine.
 */
export function connectionMode(
  e: Evidence,
  host: string,
): ConnectionMode | null {
  if (isHostOffline(e, host)) return null;
  const meta = e.shell?.hosts_meta?.[host];
  if (meta?.connection_kind === "local") return null;
  const report = Array.isArray(e.status?.hosts)
    ? e.status.hosts.find((entry: { id?: string }) => entry?.id === host)
    : undefined;
  const network = Array.isArray(e.network?.hosts)
    ? e.network.hosts.find(
        (entry: { id?: string; host?: string }) =>
          entry?.id === host || entry?.host === host,
      )
    : undefined;
  const explicit =
    readConnectionMode(meta) ??
    readConnectionMode(report) ??
    readConnectionMode(report?.data) ??
    readConnectionMode(network);
  if (explicit) return explicit;
  return meta && meta.connection_kind !== "local" ? "polling" : null;
}

/** The delivery behaviour a host's mode allows. */
export const deliveryMode = (mode: ConnectionMode | null): DeliveryMode =>
  mode === "polling" ? "polling" : mode ? "live" : "local";

export const CONNECTION_WORDS: Record<
  ConnectionMode,
  [word: string, tip: string]
> = {
  live: ["Live", "Live updates from Keel's remote helper on this machine"],
  polling: ["SSH polling", "Checked over SSH every few seconds"],
  reconnecting: ["Reconnecting…", "Reconnecting to Keel's remote helper"],
};

/**
 * A quiet, neutral label beside a remote host name. Mode is not health, so it
 * never uses a status colour; a shape tells the modes apart without colour.
 * Live and Reconnecting reserve the same width, so a reconnect never shifts
 * the row and never raises a banner.
 */
export function HostConnectionCue({
  mode,
  offline = false,
}: {
  mode: ConnectionMode | null;
  offline?: boolean;
}) {
  if (offline) {
    return (
      <span
        className="conn-cue is-offline"
        title="Host is offline or unreachable"
        data-mode="offline"
      >
        Offline
      </span>
    );
  }
  if (!mode) return null;
  const [word, tip] = CONNECTION_WORDS[mode];
  const liveLink = mode !== "polling";
  return (
    <span className={`conn-cue is-${mode}`} title={tip} data-mode={mode}>
      {mode === "reconnecting" ? (
        <StateGlyph state="Reconnecting" decorative animate={false} />
      ) : (
        <svg className="conn-mark" viewBox="-8 -8 16 16" aria-hidden="true">
          {mode === "live" ? (
            <circle r="3.6" className="fill" />
          ) : (
            <circle r="4.4" />
          )}
        </svg>
      )}
      {liveLink ? (
        <span className="conn-words">
          <span>{word}</span>
          <span aria-hidden="true" className="conn-reserve">
            {mode === "live"
              ? CONNECTION_WORDS.reconnecting[0]
              : CONNECTION_WORDS.live[0]}
          </span>
        </span>
      ) : (
        word
      )}
      <span className="sr-only">. {tip}</span>
    </span>
  );
}

/** Stable tint indexes for every machine the console knows about. */
export function machineTints(e: Evidence, extra: string[] = []) {
  const declared = Object.keys(e.shell?.hosts_meta ?? {});
  return allocateGroupTints([...declared, ...extra]);
}
