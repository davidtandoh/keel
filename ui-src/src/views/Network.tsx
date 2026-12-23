import { BrandMark } from "../components/BrandMark";
import { DomainIcon } from "../components/icons";
import { Command, InfoTip, Pill } from "../components/kit";
import { HostMark, hostOs } from "../components/PeerHealth";
import { StatusIcon } from "../components/TraceStatus";
import type { Api } from "../console/model";
import { plural } from "../format";
import { useConsole } from "../console/store";

const CHECKS = [
  ["gateway", "Gateway ICMP"],
  ["gateway_mtu", "MTU 1400B DF"],
  ["ipv4", "IPv4 TLS"],
  ["ipv6", "IPv6 TLS"],
  ["dns", "System DNS"],
  ["https4", "IPv4 HTTPS"],
  ["https6", "IPv6 HTTPS"],
  ["udp", "Tailscale UDP"],
] as const;

const CORE_KEYS = [
  "gateway",
  "gateway_mtu",
  "ipv4",
  "dns",
  "https4",
  "udp",
] as const;

const OPTIONAL_KEYS = new Set<string>(["ipv6", "https6"]);
const OPTIONAL_TIP = "IPv6 is optional and does not count as a failure.";

function resultPill(value: unknown, optional = false) {
  if (value === true) return <Pill tone="good">OK</Pill>;
  if (value === false)
    return optional ? <Pill>Off</Pill> : <Pill tone="bad">Failed</Pill>;
  return <Pill>Unknown</Pill>;
}

function rate(value: unknown) {
  return typeof value === "number"
    ? `${(value / 125000).toFixed(2)} Mb/s`
    : "—";
}

function hostFreshness(latest: Api | undefined) {
  if (!latest || typeof latest.timestamp !== "number") {
    return { fresh: false, stale: true };
  }
  const age = Date.now() / 1000 - latest.timestamp;
  const stale = age > 180 || age < -60;
  return { fresh: !stale, stale };
}

// The server only reads saved samples, so Studio has nothing to start here.
const SAMPLER_NOTE =
  "A small sampler on each machine runs the checks and saves the results. Studio reads them, but cannot start the sampler for you.";
const networkCommand = "keel network --config fleet.yaml --json";

const failing = (latest: Api) =>
  CORE_KEYS.filter((key) => latest[key] === false).length;

/** One status for a machine: failing checks first, then the sample's age. */
function hostStatus(latest: Api | undefined): [word: string, tone: string] {
  if (!latest) return ["Not checked yet", ""];
  const bad = failing(latest);
  if (hostFreshness(latest).stale) return ["Out of date", "warn"];
  if (bad) return [`${plural(bad, "check")} failing`, "bad"];
  return CORE_KEYS.some((key) => latest[key] === true)
    ? ["Healthy", "good"]
    : ["Not known", ""];
}

/** How peers reach this machine, matching the Overview route badge. */
function routeWord(latest: Api): string | null {
  if ((latest.direct ?? 0) > 0) return "Direct";
  if ((latest.relay ?? 0) > 0) return "Relayed only";
  return null;
}

/** A link is healthy only when every reported check passed. */
function linkTone(...checks: unknown[]): string {
  if (checks.some((check) => check === false)) return "bad";
  return checks.every((check) => check === true) ? "good" : "";
}
const linkWords: Record<string, string> = {
  good: "working",
  bad: "failing",
  "": "not known",
};

/** The path traffic takes from this machine, coloured by the latest sample. */
function LinkDiagram({ host, latest }: { host: string; latest: Api }) {
  const links = [
    ["Router", linkTone(latest.gateway, latest.gateway_mtu)],
    ["Internet", linkTone(latest.ipv4, latest.https4)],
    ["Names (DNS)", linkTone(latest.dns)],
    ["Tailnet", linkTone(latest.udp, latest.tailnet_running)],
  ];
  return (
    <ul className="net-links" aria-label={`Links from ${host}`}>
      {links.map(([name, tone]) => (
        <li key={name} className={tone || "off"}>
          <StatusIcon tone={tone} label={linkWords[tone]} />
          <span>
            {name === "Tailnet" && (
              <BrandMark id="tailscale" size={14} className="inline-icon" />
            )}
            {name}
          </span>
        </li>
      ))}
    </ul>
  );
}

/** Two machines with a dashed link: nothing has been measured yet. */
const LinksSketch = () => (
  <svg className="links-sketch" viewBox="0 0 264 64" aria-hidden="true">
    <rect x="8" y="12" width="56" height="36" rx="7" />
    <path d="M26 56H46" />
    <path className="sketch-link" d="M72 30H104M160 30H192" />
    <circle className="sketch-accent" cx="132" cy="30" r="18" />
    <path className="sketch-accent" d="M122 30H127L130 23L135 37L138 30H142" />
    <rect x="200" y="12" width="56" height="36" rx="7" />
    <path d="M218 56H238" />
  </svg>
);

export function NetworkView() {
  const c = useConsole();
  const netData = (c.e as { network?: Api | null }).network ?? null;
  const hosts: Api[] = Array.isArray(netData?.hosts) ? netData.hosts : [];
  const refreshing = Boolean(c.networkLoading);
  const loading = refreshing && !hosts.length;
  const error = c.networkError ?? "";
  const onRefresh = () => {
    if (c.refreshNetwork) c.refreshNetwork();
    else c.refresh(true);
  };

  const samples: (Api | undefined)[] = hosts.map((host) => host.data?.latest);
  const measured = samples.filter(Boolean).length;
  const statuses = samples.map((latest) => hostStatus(latest)[1]);
  const problems = statuses.filter((tone) => tone === "bad").length;
  const old = statuses.filter((tone) => tone === "warn").length;
  const [summary, alertTone] = !measured
    ? ["No checks have run yet", ""]
    : problems
      ? [`${plural(problems, "machine")} with failing checks`, "bad"]
      : old
        ? [`${plural(old, "machine")} with old results`, "warn"]
        : measured < hosts.length
          ? [`${measured} of ${hosts.length} machines checked`, ""]
          : statuses.every((tone) => tone === "good")
            ? ["All core checks healthy", "good"]
            : ["Results are incomplete", ""];
  const refreshButton = (primary: boolean) => (
    <button
      type="button"
      className={primary ? "primary" : "net-refresh"}
      disabled={refreshing}
      onClick={onRefresh}
    >
      <DomainIcon name="sync" />
      {refreshing ? "Checking…" : "Check for new results"}
    </button>
  );

  return (
    <section
      id="network"
      className="view view-network"
      aria-label="Network"
      hidden={c.view !== "network"}
    >
      <header className="net-head">
        <div className="net-head-title">
          <span className="title-with-tip">
            <DomainIcon name="network" size={16} />
            <h1>Network</h1>
            <InfoTip
              label="About network checks"
              text="Keel reads saved results and never probes your network from Studio. IPv6 can be off by design, so it does not count as a failure."
            />
          </span>
          <p className="net-sub">
            Can each machine reach your router, the internet and the others?
          </p>
          {measured < hosts.length && hosts.length > 0 && (
            // Said once for the page, not in every machine without results.
            <p className="net-sampler-note hint">
              {SAMPLER_NOTE} If a machine is off, its results appear once it is
              back.
            </p>
          )}
        </div>
        <div className="net-head-actions">
          {hosts.length > 0 && (
            <>
              <span role="status" className="net-summary">
                <StatusIcon tone={alertTone} />
                {summary}
              </span>
              {refreshButton(false)}
            </>
          )}
        </div>
      </header>

      <div className="net-grid" aria-label="Network health">
        {error && (
          <article className="sheet sheet-wide" aria-labelledby="net-err-title">
            <header className="sheet-head">
              <h2 id="net-err-title">Network health</h2>
            </header>
            <p className="empty" role="alert">
              {error}
            </p>
          </article>
        )}
        {!hosts.length && (
          <article
            className="sheet sheet-wide"
            aria-labelledby={loading || error ? undefined : "net-empty-title"}
            aria-label={loading || error ? "Network checks" : undefined}
          >
            <div className="roster-empty net-empty">
              {loading ? (
                <p role="status">Looking for network results…</p>
              ) : (
                !error && (
                  <>
                    <LinksSketch />
                    <h2 id="net-empty-title">No network checks yet</h2>
                    <p>
                      Network shows whether each machine can reach your router,
                      the internet and your other machines.
                    </p>
                    <p>{SAMPLER_NOTE}</p>
                  </>
                )
              )}
              {refreshButton(true)}
            </div>
          </article>
        )}
        {hosts.map((host) => {
          const data = host.data;
          const latest = data?.latest;
          const [word, tone] = hostStatus(latest);
          const recent: Api[] = Array.isArray(data?.recent)
            ? data.recent.slice(-30)
            : [];
          const titleId = `net-host-${host.id}`;
          const stamp =
            latest && typeof latest.timestamp === "number"
              ? new Date(latest.timestamp * 1000).toLocaleTimeString([], {
                  hour: "2-digit",
                  minute: "2-digit",
                  second: "2-digit",
                })
              : "";
          return (
            <article
              key={host.id}
              className="sheet net-host"
              aria-labelledby={titleId}
            >
              <header className="net-host-head">
                <div className="net-host-id">
                  <h2 id={titleId}>
                    <HostMark
                      os={hostOs(c.e, host.id)}
                      className="inline-icon"
                    />
                    {host.id}
                  </h2>
                  {latest && (
                    <p className="net-host-meta">
                      {plural(data.samples_24h ?? 0, "sample")} in 24 hours
                      {routeWord(latest) && ` · ${routeWord(latest)}`}
                    </p>
                  )}
                </div>
                <span
                  className="net-state"
                  title={stamp ? `Last sample ${stamp}` : undefined}
                >
                  <StatusIcon tone={tone} />
                  {word}
                </span>
              </header>
              <div className="net-body">
                {!latest ? (
                  <div className="net-unsampled">
                    <h3>
                      {/invalid/.test(host.error ?? "")
                        ? `The network results on ${host.id} could not be read`
                        : `Network checks haven't run on ${host.id} yet`}
                    </h3>
                    <details>
                      <summary>Details</summary>
                      {host.error && (
                        <p className="hint">Keel reported: {host.error}</p>
                      )}
                      <Command text={networkCommand} />
                    </details>
                  </div>
                ) : (
                  <>
                    <LinkDiagram host={host.id} latest={latest} />
                    <div
                      className="net-rows"
                      role="list"
                      aria-label={`${host.id} probes`}
                    >
                      {CHECKS.map(([key, label]) => {
                        const optional = OPTIONAL_KEYS.has(key);
                        const count = data.counts_24h?.[key];
                        const okCount = count?.ok ?? 0;
                        const failCount = count?.failed ?? 0;
                        const unkCount = count?.unknown ?? 0;
                        const summaryAria = recent
                          .map((s) =>
                            s[key] === true
                              ? "OK"
                              : s[key] === false
                                ? optional
                                  ? "off"
                                  : "failed"
                                : "unknown",
                          )
                          .join(", ");
                        return (
                          <div
                            key={key}
                            className={
                              optional ? "net-row is-optional" : "net-row"
                            }
                            role="listitem"
                          >
                            <span
                              className="net-row-k"
                              title={optional ? OPTIONAL_TIP : undefined}
                            >
                              {label}
                            </span>
                            <span
                              className="net-ticks"
                              aria-label={`Recent ${label}: ${summaryAria || "none"}`}
                            >
                              {recent.map((s, idx) => {
                                const v = s[key];
                                const cls =
                                  v === true
                                    ? "is-ok"
                                    : v === false
                                      ? optional
                                        ? "is-opt"
                                        : "is-bad"
                                      : "is-unk";
                                const when =
                                  typeof s.timestamp === "number"
                                    ? new Date(
                                        s.timestamp * 1000,
                                      ).toLocaleTimeString()
                                    : "";
                                return (
                                  <span
                                    key={idx}
                                    className={`net-tick ${cls}`}
                                    title={`${when}: ${v === true ? "OK" : v === false ? (optional ? "Off (optional)" : "Failed") : "Unknown"}`}
                                  />
                                );
                              })}
                            </span>
                            <span
                              className="net-counts"
                              title={
                                optional
                                  ? "24-hour OK / Off / Unknown counts (optional)"
                                  : "24-hour OK / Failed / Unknown counts"
                              }
                            >
                              <span className="net-c-ok">{okCount}</span>
                              {"/"}
                              <span
                                className={
                                  !optional && failCount > 0 ? "net-c-bad" : ""
                                }
                              >
                                {failCount}
                              </span>
                              {unkCount > 0 ? `/${unkCount}` : ""}
                            </span>
                            <span
                              className="net-row-status"
                              title={optional ? OPTIONAL_TIP : undefined}
                            >
                              {resultPill(latest[key], optional)}
                            </span>
                          </div>
                        );
                      })}
                    </div>
                    <footer className="net-foot">
                      <div className="net-telemetry">
                        <span>
                          Default RX {rate(latest.rx_bps)} · TX{" "}
                          {rate(latest.tx_bps)}
                        </span>
                        <span>
                          <BrandMark
                            id="tailscale"
                            size={14}
                            className="inline-icon"
                          />
                          Tailnet RX {rate(latest.tail_rx_bps)} · TX{" "}
                          {rate(latest.tail_tx_bps)}
                        </span>
                        <span>
                          {latest.route_kind ?? "Unknown route"} ·{" "}
                          {latest.active_peers ?? "—"} peers ·{" "}
                          {latest.relay ?? "—"} relayed
                        </span>
                        <span>
                          Direct {latest.direct ?? "—"} · Load{" "}
                          {latest.load_1m ?? "—"} · NAT varies{" "}
                          {latest.mapping_varies == null
                            ? "Unknown"
                            : latest.mapping_varies
                              ? "Yes"
                              : "No"}
                        </span>
                      </div>
                      <div className="net-status-foot">
                        <span className="net-pill-item">
                          <span className="net-pill-lbl">Mesh</span>
                          {resultPill(latest.tailnet_running)}
                        </span>
                        <span className="net-pill-item">
                          <span className="net-pill-lbl">STUN v4</span>
                          {resultPill(latest.stun_ipv4)}
                        </span>
                        <span className="net-pill-item" title={OPTIONAL_TIP}>
                          <span className="net-pill-lbl">STUN v6</span>
                          {resultPill(latest.stun_ipv6, true)}
                        </span>
                      </div>
                    </footer>
                  </>
                )}
              </div>
            </article>
          );
        })}
      </div>
    </section>
  );
}
