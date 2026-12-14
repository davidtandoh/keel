import { useCallback, useEffect, useState } from "react";
import { getJson, useResource } from "../api";
import { Pill } from "../components/kit";
import type { Api } from "../console/model";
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

function resultPill(value: unknown) {
  if (value === true) return <Pill tone="good">OK</Pill>;
  if (value === false) return <Pill tone="bad">Failed</Pill>;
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

export function NetworkView() {
  const c = useConsole();
  const evidenceNet = (c.e as { network?: Api | null }).network ?? null;
  const [freshNet, setFreshNet] = useState<Api | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [refreshErr, setRefreshErr] = useState("");
  const fallback = useResource(
    c.view === "network" && evidenceNet == null && freshNet == null
      ? "/api/network"
      : "",
    0,
    false,
  );

  // Clear local override whenever global evidence updates from SSE/Refresh.
  useEffect(() => {
    if (evidenceNet != null) setFreshNet(null);
  }, [evidenceNet]);

  const onRefresh = useCallback(async () => {
    setRefreshing(true);
    setRefreshErr("");
    try {
      const data = await getJson("/api/network?refresh=1");
      setFreshNet(data);
    } catch (err) {
      setRefreshErr(err instanceof Error ? err.message : "Refresh failed");
    } finally {
      setRefreshing(false);
    }
  }, []);

  const netData = freshNet ?? evidenceNet ?? fallback.data;
  const hosts: Api[] = Array.isArray(netData?.hosts) ? netData.hosts : [];
  const loading =
    freshNet == null &&
    evidenceNet == null &&
    fallback.loading &&
    !hosts.length;
  const error = refreshErr || (evidenceNet == null ? fallback.error : "");

  let freshCount = 0;
  let coreFailing = 0;
  for (const host of hosts) {
    const latest = host.data?.latest;
    if (hostFreshness(latest).fresh) freshCount += 1;
    if (latest && CORE_KEYS.some((k) => latest[k] === false)) coreFailing += 1;
  }

  const summary = !hosts.length
    ? loading
      ? "Loading network receipts…"
      : "No network receipts."
    : `${freshCount}/${hosts.length} fresh · ${coreFailing ? `${coreFailing} core check failing` : "core IPv4/LAN checks OK"}`;

  const alertTone = !hosts.length
    ? ""
    : coreFailing > 0
      ? "bad"
      : freshCount < hosts.length
        ? "warn"
        : "good";

  return (
    <section
      id="network"
      className="view view-network"
      aria-label="Network"
      hidden={c.view !== "network"}
    >
      <header className="net-head">
        <div className="net-head-title">
          <h1>Network</h1>
          <p className="net-sub">
            Read-only local probes · traffic in Mb/s · IPv6 may be unavailable
            by design
          </p>
        </div>
        <div className="net-head-actions">
          <span role="status">
            <Pill tone={alertTone}>{summary}</Pill>
          </span>
          <button
            type="button"
            className="net-refresh"
            disabled={refreshing}
            onClick={onRefresh}
          >
            {refreshing ? "Refreshing…" : "Refresh receipts"}
          </button>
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
        {!error && !hosts.length && (
          <article
            className="sheet sheet-wide"
            aria-labelledby="net-empty-title"
          >
            <header className="sheet-head">
              <h2 id="net-empty-title">Network health</h2>
            </header>
            <p className="empty">
              {loading
                ? "Loading network receipts…"
                : "No network receipts available."}
            </p>
          </article>
        )}
        {hosts.map((host) => {
          const data = host.data;
          const latest = data?.latest;
          const { stale } = hostFreshness(latest);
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
                  <h2 id={titleId}>{host.id}</h2>
                  <p className="net-host-meta">
                    {latest
                      ? `${latest.route_kind ?? "—"} · ${latest.active_peers ?? "—"} peers · ${latest.relay ?? "—"} relay · ${data.samples_24h ?? 0} samples / 24h`
                      : "No sample collected yet"}
                  </p>
                </div>
                {latest ? (
                  stale ? (
                    <Pill tone="warn">Stale · {stamp}</Pill>
                  ) : (
                    <Pill tone="good">Fresh · {stamp}</Pill>
                  )
                ) : (
                  <Pill tone="warn">No sample</Pill>
                )}
              </header>
              <div className="net-body">
                {!latest ? (
                  <p className="empty">
                    {host.error ?? "No sample collected yet."}
                  </p>
                ) : (
                  <>
                    <div
                      className="net-rows"
                      role="list"
                      aria-label={`${host.id} probes`}
                    >
                      {CHECKS.map(([key, label]) => {
                        const count = data.counts_24h?.[key];
                        const okCount = count?.ok ?? 0;
                        const failCount = count?.failed ?? 0;
                        const unkCount = count?.unknown ?? 0;
                        const summaryAria = recent
                          .map((s) =>
                            s[key] === true
                              ? "OK"
                              : s[key] === false
                                ? "failed"
                                : "unknown",
                          )
                          .join(", ");
                        return (
                          <div key={key} className="net-row" role="listitem">
                            <span className="net-row-k">{label}</span>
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
                                      ? "is-bad"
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
                                    title={`${when}: ${v === true ? "OK" : v === false ? "Failed" : "Unknown"}`}
                                  />
                                );
                              })}
                            </span>
                            <span
                              className="net-counts"
                              title="24-hour OK / Failed / Unknown counts"
                            >
                              <span className="net-c-ok">{okCount}</span>
                              {"/"}
                              <span
                                className={failCount > 0 ? "net-c-bad" : ""}
                              >
                                {failCount}
                              </span>
                              {unkCount > 0 ? `/${unkCount}` : ""}
                            </span>
                            <span className="net-row-status">
                              {resultPill(latest[key])}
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
                          Tailnet RX {rate(latest.tail_rx_bps)} · TX{" "}
                          {rate(latest.tail_tx_bps)}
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
                        <span className="net-pill-item">
                          <span className="net-pill-lbl">STUN v6</span>
                          {resultPill(latest.stun_ipv6)}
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
