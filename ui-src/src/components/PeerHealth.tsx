// Passive Tailscale peer health (Spec 37): compact pills for key expiry,
// reachability and the WireGuard path. Every field is optional, so hosts
// without `tailscale_health` render nothing.
import type { Evidence } from "../console/model";
import { BrandMark } from "./BrandMark";
import { DomainIcon } from "./icons";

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
