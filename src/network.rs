//! Read only bounded, redacted per-host receipts. Never run network probes from the console.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{HostReport, host_reports, process::Target, schema::Fleet};

const READ: &str = r#"p="$HOME/.local/state/keel/network/latest.json"
[ -f "$p" ] && [ ! -L "$p" ] && head -c 65537 "$p""#;

#[derive(Deserialize, Serialize)]
pub struct Sample {
    timestamp: u64,
    gateway: Option<bool>,
    #[serde(default)]
    gateway_mtu: Option<bool>,
    ipv4: Option<bool>,
    ipv6: Option<bool>,
    dns: Option<bool>,
    https4: Option<bool>,
    https6: Option<bool>,
    udp: Option<bool>,
    stun_ipv4: Option<bool>,
    stun_ipv6: Option<bool>,
    mapping_varies: Option<bool>,
    tailnet_running: Option<bool>,
    direct: Option<u64>,
    relay: Option<u64>,
    active_peers: Option<u64>,
    rx_bps: Option<u64>,
    tx_bps: Option<u64>,
    tail_rx_bps: Option<u64>,
    tail_tx_bps: Option<u64>,
    load_1m: Option<f64>,
    #[serde(default)]
    route_kind: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Count {
    ok: u64,
    failed: u64,
    unknown: u64,
}

#[derive(Deserialize, Serialize)]
pub struct Receipt {
    version: u64,
    latest: Sample,
    recent: Vec<Sample>,
    counts_24h: BTreeMap<String, Count>,
    samples_24h: u64,
}

fn parse(bytes: &[u8]) -> Result<Receipt> {
    ensure!(bytes.len() <= 65536, "network receipt exceeds 64 KiB");
    let mut receipt: Receipt = serde_json::from_slice(bytes)?;
    ensure!(
        receipt.version == 1 && receipt.recent.len() <= 30,
        "unsupported network receipt"
    );
    receipt.counts_24h.retain(|key, _| {
        matches!(
            key.as_str(),
            "gateway" | "gateway_mtu" | "ipv4" | "ipv6" | "dns" | "https4" | "https6" | "udp"
        )
    });
    Ok(receipt)
}

fn read(target: Target<'_>) -> Result<Receipt> {
    let bytes = target.shell(READ, &[], 8).map_err(|_| {
        anyhow::anyhow!("network receipt unavailable (sampler not installed or host unreachable)")
    })?;
    parse(&bytes).map_err(|_| anyhow::anyhow!("network receipt invalid"))
}

pub fn collect(fleet: Option<&Fleet>) -> Vec<HostReport<Receipt>> {
    host_reports(fleet, |host| read(host.target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_ignores_extra_fields() -> Result<()> {
        let receipt = parse(br#"{"version":1,"latest":{"timestamp":100,"dns":false,"secret":"ignored"},"recent":[],"counts_24h":{"private-name":{"ok":1,"failed":0,"unknown":0}},"samples_24h":1}"#)?;
        let json = serde_json::to_string(&receipt)?;
        assert!(!json.contains("secret"));
        assert!(!json.contains("private-name"));
        assert!(json.contains("\"dns\":false"));
        assert!(parse(&vec![b' '; 65537]).is_err());
        Ok(())
    }
}
