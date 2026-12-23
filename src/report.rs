use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use clap::{Args, ValueEnum};
use serde::Serialize;
use serde_json::Value;

use crate::{exit, json, ops_files, terminal};

const MAX_RECEIPT_BYTES: usize = 64 * 1024;
const MAX_RECEIPTS: usize = 4096;

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum ShareFormat {
    Markdown,
    Json,
    Svg,
}

#[derive(Args)]
pub struct Options {
    /// Directory of JSON receipts. With --share, defaults to ~/.keel/receipts if available.
    #[arg(long)]
    receipts_dir: Option<PathBuf>,
    /// Write the private report with evidence to a new HTML file.
    #[arg(long, conflicts_with = "share")]
    html_out: Option<PathBuf>,
    /// Publishable aggregate only. Reads local receipts and never contacts a service.
    #[arg(long)]
    share: bool,
    /// Format of the anonymized card.
    #[arg(long, value_enum, default_value = "markdown", requires = "share")]
    format: ShareFormat,
    /// Save the share card to a new file instead of stdout.
    #[arg(long, requires = "share")]
    out: Option<PathBuf>,
    /// Emit JSON. Overrides --format when sharing.
    #[arg(long)]
    json: bool,
}

impl Options {
    fn share_format(&self) -> ShareFormat {
        if self.json {
            ShareFormat::Json
        } else {
            self.format
        }
    }

    pub fn json_requested(&self) -> bool {
        self.share_format() == ShareFormat::Json
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct Counters {
    receipts_read: u64,
    prs_opened: u64,
    prs_merged: u64,
    tasks_completed: u64,
    gate_passed: u64,
    gate_failed: u64,
    gate_pass_rate: Option<f64>,
    bytes_reclaimed: u64,
    governor_alerts: u64,
    skill_proposals_filed: u64,
    skill_proposals_generated: u64,
    upgrades_completed: u64,
}

impl Counters {
    /// Count every readable object, but only recognized kinds contribute metrics.
    fn add(&mut self, receipt: &Value) -> Result<bool> {
        ensure!(receipt.is_object(), "receipt must be a JSON object");
        self.receipts_read += 1;
        let count = |key| -> Result<u64> {
            receipt.get(key).map_or(Ok(0), |value| {
                value
                    .as_u64()
                    .with_context(|| format!("{key} must be a nonnegative integer"))
            })
        };
        let status = receipt.get("status").and_then(Value::as_str);
        let kind = receipt.get("kind").and_then(Value::as_str);
        match kind {
            Some("cleanup") if matches!(status, Some("applied" | "failed")) => {
                self.bytes_reclaimed = self
                    .bytes_reclaimed
                    .saturating_add(count("bytes_reclaimed")?);
            }
            Some("upgrade") | None
                if receipt.get("component").is_some() && receipt.get("target_sha").is_some() =>
            {
                if status == Some("upgraded")
                    && receipt.get("mode").and_then(Value::as_str) == Some("apply")
                {
                    self.upgrades_completed += 1;
                }
            }
            Some("backpass") | None
                if kind.is_some()
                    || (receipt.get("cohort").is_some()
                        && receipt.get("skill_proposals").is_some()) =>
            {
                self.skill_proposals_filed = self
                    .skill_proposals_filed
                    .saturating_add(count("skill_proposals_filed")?);
                if let Some(proposals) = receipt.get("skill_proposals") {
                    self.skill_proposals_generated = self.skill_proposals_generated.saturating_add(
                        proposals
                            .as_array()
                            .context("skill_proposals must be an array")?
                            .len() as u64,
                    );
                }
            }
            Some("session" | "pr" | "task" | "governor") => {
                self.tasks_completed = self
                    .tasks_completed
                    .saturating_add(count("tasks_completed")?);
                self.prs_opened = self.prs_opened.saturating_add(count("prs_opened")?);
                self.prs_merged = self.prs_merged.saturating_add(count("prs_merged")?);
                self.gate_passed = self.gate_passed.saturating_add(count("gate_passed")?);
                self.gate_failed = self.gate_failed.saturating_add(count("gate_failed")?);
                self.governor_alerts = self
                    .governor_alerts
                    .saturating_add(count("governor_alerts")?);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn metrics(&self) -> [(&'static str, String); 12] {
        [
            ("Receipts read", self.receipts_read.to_string()),
            ("PRs opened", self.prs_opened.to_string()),
            ("PRs merged", self.prs_merged.to_string()),
            ("Tasks completed", self.tasks_completed.to_string()),
            ("Gates passed", self.gate_passed.to_string()),
            ("Gates failed", self.gate_failed.to_string()),
            (
                "Gate pass rate",
                self.gate_pass_rate
                    .map_or_else(|| "—".into(), |rate| format!("{:.1}%", rate * 100.0)),
            ),
            ("Bytes reclaimed", self.bytes_reclaimed.to_string()),
            ("Governor alerts", self.governor_alerts.to_string()),
            (
                "Skill proposals filed",
                self.skill_proposals_filed.to_string(),
            ),
            (
                "Skill proposals generated",
                self.skill_proposals_generated.to_string(),
            ),
            ("Upgrades completed", self.upgrades_completed.to_string()),
        ]
    }
}

#[derive(Default, Serialize)]
struct YieldCard {
    #[serde(flatten)]
    counters: Counters,
    evidence: Vec<String>,
    skipped: Vec<String>,
}

type CountsByName = BTreeMap<&'static str, u64>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum ShareGovernorBand {
    Green,
    Yellow,
    Red,
    Unknown,
}

impl ShareGovernorBand {
    fn from_value(value: Option<&Value>) -> Option<Self> {
        match value
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("green") => Some(Self::Green),
            Some("yellow") => Some(Self::Yellow),
            Some("red") => Some(Self::Red),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Green => "GREEN",
            Self::Yellow => "YELLOW",
            Self::Red => "RED",
            Self::Unknown => "UNKNOWN",
        }
    }
}

impl fmt::Display for ShareGovernorBand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Serialize)]
struct ShareSummary {
    schema_version: u8,
    kind: &'static str,
    governor_band: ShareGovernorBand,
    hosts_online: Option<u64>,
    sessions_observed: u64,
    workers_active: Option<u64>,
    workers_idle: Option<u64>,
    skill_coverage_rate: Option<f64>,
    #[serde(flatten)]
    counters: Counters,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    harness_counts: CountsByName,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    host_role_counts: CountsByName,
}

fn count_name(counts: &mut CountsByName, value: &Value, allowed: &[&'static str]) {
    if let Some(&name) = allowed.iter().find(|&&name| value.as_str() == Some(name)) {
        *counts.entry(name).or_default() += 1;
    }
}

impl ShareSummary {
    fn from_receipts(dir: Option<&Path>) -> Result<Self> {
        let mut harness_counts = CountsByName::new();
        let mut host_role_counts = CountsByName::new();
        let mut governor_band = ShareGovernorBand::Unknown;
        let mut hosts_online = None;
        let mut sessions_observed = 0u64;
        let mut workers_active = None;
        let mut workers_idle = None;
        let mut skill_coverage_rate = None;
        let observe = |_: &str, receipt: Option<&Value>| {
            if let Some(receipt) = receipt {
                if receipt.get("kind").and_then(Value::as_str) == Some("session") {
                    sessions_observed += 1;
                }
                if receipt.get("kind").and_then(Value::as_str) == Some("governor") {
                    if let Some(band) = ShareGovernorBand::from_value(
                        receipt.get("governor_band").or_else(|| receipt.get("band")),
                    ) {
                        governor_band = band;
                    }
                    if let Some(hosts) = receipt.get("hosts_online").and_then(Value::as_u64) {
                        hosts_online = Some(hosts);
                    }
                }
                if let Some(active) = receipt.get("workers_active").and_then(Value::as_u64) {
                    workers_active = Some(active);
                }
                if let Some(idle) = receipt.get("workers_idle").and_then(Value::as_u64) {
                    workers_idle = Some(idle);
                }
                if let (Some(observed), Some(total)) = (
                    receipt.get("skills_observed").and_then(Value::as_u64),
                    receipt.get("skills_total").and_then(Value::as_u64),
                ) && total > 0
                {
                    skill_coverage_rate = Some((observed.min(total) as f64) / (total as f64));
                }
                count_name(
                    &mut harness_counts,
                    &receipt["harness"],
                    &["claude", "codex", "antigravity", "cursor", "kiro"],
                );
                count_name(
                    &mut host_role_counts,
                    &receipt["host_role"],
                    &["laptop", "station", "linux-worker"],
                );
            }
        };
        let counters = match dir {
            Some(dir) => aggregate(dir, false, observe)
                .map_err(|_| anyhow!("could not read share receipts from --receipts-dir"))?,
            None => match std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute())
            {
                Some(home) => {
                    let default_dir = keel::state_dir::for_home(&home)?.join("receipts");
                    match fs::symlink_metadata(&default_dir) {
                        Err(error) if error.kind() == ErrorKind::NotFound => Counters::default(),
                        Ok(_) => aggregate(&default_dir, true, observe).map_err(|_| {
                            anyhow!("could not read share receipts from default receipts directory")
                        })?,
                        Err(_) => {
                            return Err(anyhow!(
                                "could not read share receipts from default receipts directory"
                            ));
                        }
                    }
                }
                None => Counters::default(),
            },
        };
        Ok(Self {
            schema_version: 1,
            kind: "keel.share.v1",
            governor_band,
            hosts_online,
            sessions_observed,
            workers_active,
            workers_idle,
            skill_coverage_rate,
            counters,
            harness_counts,
            host_role_counts,
        })
    }

    fn fleet_metrics(&self) -> [(&'static str, String); 4] {
        [
            (
                "Hosts online",
                self.hosts_online
                    .map_or_else(|| "—".into(), |count| count.to_string()),
            ),
            ("Sessions observed", self.sessions_observed.to_string()),
            (
                "Workers active / idle",
                match (self.workers_active, self.workers_idle) {
                    (Some(active), Some(idle)) => format!("{active} / {idle}"),
                    (Some(active), None) => format!("{active} / —"),
                    _ => "—".into(),
                },
            ),
            (
                "Skill coverage",
                self.skill_coverage_rate
                    .map_or_else(|| "—".into(), |rate| format!("{:.1}%", rate * 100.0)),
            ),
        ]
    }

    fn breakdowns(&self) -> [(&'static str, String); 2] {
        [
            ("Harnesses", &self.harness_counts),
            ("Host roles", &self.host_role_counts),
        ]
        .map(|(label, counts)| {
            let values = counts
                .iter()
                .map(|(name, count)| format!("{name} {count}"))
                .collect::<Vec<_>>()
                .join("  ·  ");
            (label, values)
        })
    }

    fn markdown(&self, out: &mut impl Write) -> Result<()> {
        writeln!(out, "## Keel · Delivery & maintenance\n")?;
        writeln!(out, "Governor band **{}**\n", self.governor_band)?;
        writeln!(out, "| Metric | Value |\n| :--- | ---: |")?;
        for (label, value) in self.fleet_metrics() {
            writeln!(out, "| {label} | {value} |")?;
        }
        for (label, value) in self.counters.metrics() {
            writeln!(out, "| {label} | {value} |")?;
        }
        for (label, values) in self.breakdowns() {
            if !values.is_empty() {
                writeln!(out, "\n**{label}**  {values}")?;
            }
        }
        writeln!(
            out,
            "\n_Generated by keel report --share (anonymized aggregate only)_"
        )?;
        Ok(())
    }

    fn svg(&self, out: &mut impl Write) -> Result<()> {
        let band = self.governor_band;
        let accent = match band {
            ShareGovernorBand::Green => "#1B7F4B",
            ShareGovernorBand::Yellow => "#A66208",
            ShareGovernorBand::Red => "#C4322B",
            ShareGovernorBand::Unknown => "#575550",
        };
        writeln!(
            out,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 720 364" role="img" aria-labelledby="title">
<title id="title">Keel · Anonymized delivery &amp; maintenance report</title>
<style>
text {{ font-family:ui-sans-serif, system-ui, sans-serif; font-size:13px; fill:#575550 }}
.num {{ font-family:ui-monospace, monospace; font-variant-numeric:tabular-nums; fill:#1C1A18; font-weight:600 }}
</style>
<rect x=".5" y=".5" width="719" height="363" rx="18" fill="#F7F5F2" stroke="#E2DFDA"/>
<path d="M24 33h26l-6 6H30zM36 13v17H25zm3 5 10 12H39z" fill="#1C1A18"/>
<text x="58" y="35" style="font-size:22px;font-weight:600;fill:#1C1A18">Keel</text>
<text x="124" y="34">Delivery &amp; maintenance</text>
<text x="608" y="34" text-anchor="end">Governor</text>
<circle cx="623" cy="29" r="4" fill="{accent}"/>
<text x="636" y="34" class="num" style="fill:{accent}">{band}</text>
<rect x="20" y="54" width="680" height="78" rx="10" fill="#FFFFFF" stroke="#E2DFDA"/>
<path d="M190 68v50M360 68v50M530 68v50M360 148v126M24 287h672" stroke="#E2DFDA"/>"##
        )?;

        let [
            receipts,
            opened,
            merged,
            tasks,
            passed,
            failed,
            rate,
            bytes,
            alerts,
            filed,
            generated,
            upgrades,
        ] = self.counters.metrics();
        let [hosts_online, sessions, workers, coverage] = self.fleet_metrics();
        for (x, (label, value)) in [36, 206, 376, 546]
            .into_iter()
            .zip([tasks, opened, merged, rate])
        {
            // Keep even a saturated u64 within its column in a monospaced face.
            let size = (216 / value.chars().count()).min(26);
            writeln!(
                out,
                r#"<text x="{x}" y="79">{}</text>
<text x="{x}" y="115" class="num" style="font-size:{size}px">{}</text>"#,
                html_escape(label),
                html_escape(&value)
            )?;
        }
        for (left, right, metrics) in [
            (
                26,
                338,
                [hosts_online, sessions, receipts, passed, failed, alerts],
            ),
            (
                382,
                694,
                [workers, coverage, bytes, filed, generated, upgrades],
            ),
        ] {
            for (y, (label, value)) in [159, 181, 203, 225, 247, 269].into_iter().zip(metrics) {
                writeln!(
                    out,
                    r#"<text x="{left}" y="{y}">{}</text>
<text x="{right}" y="{y}" class="num" text-anchor="end">{}</text>"#,
                    html_escape(label),
                    html_escape(&value)
                )?;
            }
        }
        for (y, (label, values)) in [308, 328].into_iter().zip(self.breakdowns()) {
            let values = if values.is_empty() { "—" } else { &values };
            writeln!(
                out,
                r#"<text x="26" y="{y}">{}</text>
<text x="118" y="{y}" class="num">{}</text>"#,
                html_escape(label),
                html_escape(values)
            )?;
        }
        writeln!(
            out,
            r#"<text x="26" y="349" style="font-size:11px">Generated by keel report --share (anonymized aggregate only)</text>
</svg>"#
        )?;
        Ok(())
    }
}

fn html_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            character => escaped.push(character),
        }
    }
    escaped
}

fn html(card: &YieldCard) -> String {
    let mut page = String::from(concat!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">",
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">",
        "<title>Factory Yield Card</title><style>",
        "body{background:#101923;color:#e5edf5;font:1rem system-ui;margin:2rem auto;padding:0 1rem;max-width:50rem}",
        "table{width:100%;border-collapse:collapse;text-align:left;background:#172635}",
        "th,td{border-bottom:1px solid #3f566b;padding:.6rem 1rem}",
        "td{text-align:right;font-variant-numeric:tabular-nums}li{overflow-wrap:anywhere}",
        "</style><main><h1>Factory Yield Card</h1><table>",
        "<thead><tr><th scope=\"col\">Metric</th><th scope=\"col\">Value</th></tr></thead><tbody>"
    ));
    for (metric, value) in card.counters.metrics() {
        page.push_str(&format!(
            "<tr><th scope=\"row\">{}</th><td>{}</td></tr>",
            html_escape(metric),
            html_escape(&value)
        ));
    }
    page.push_str("</tbody></table>");
    for (heading, items) in [
        ("Evidence", &card.evidence),
        ("Unrecognized receipts", &card.skipped),
    ] {
        if !items.is_empty() {
            page.push_str(&format!("<h2>{heading}</h2><ul>"));
            for item in items {
                page.push_str(&format!("<li>{}</li>", html_escape(item)));
            }
            page.push_str("</ul>");
        }
    }
    page.push_str("</main></html>\n");
    page
}

fn read_receipt(path: &Path, name: &str) -> Result<Value> {
    let file = ops_files::open_regular(path)?;
    let bytes = ops_files::read_bounded(&file, MAX_RECEIPT_BYTES)
        .with_context(|| format!("read receipt {name}"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse receipt {name}"))
}

fn aggregate(
    dir: &Path,
    best_effort: bool,
    mut observe: impl FnMut(&str, Option<&Value>),
) -> Result<Counters> {
    let dir = ops_files::checked_path(dir)?;
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            ensure!(
                paths.len() < MAX_RECEIPTS,
                "report exceeds {MAX_RECEIPTS} JSON receipts"
            );
            paths.push(path);
        }
    }
    paths.sort_unstable();
    let mut counters = Counters::default();
    for path in paths {
        let name = path
            .file_name()
            .context("missing receipt filename")?
            .to_string_lossy();
        // A bad field late in an automatically discovered receipt must not leave partial totals.
        let mut next = counters;
        let result = read_receipt(&path, &name).and_then(|receipt| {
            let recognized = next
                .add(&receipt)
                .with_context(|| format!("aggregate receipt {name}"))?;
            observe(&name, recognized.then_some(&receipt));
            Ok(())
        });
        if best_effort && result.is_err() {
            continue;
        }
        result?;
        counters = next;
    }
    let total = counters.gate_passed as f64 + counters.gate_failed as f64;
    counters.gate_pass_rate = (total > 0.0).then(|| counters.gate_passed as f64 / total);
    Ok(counters)
}

fn share(options: Options, out: &mut impl Write) -> Result<()> {
    let summary = ShareSummary::from_receipts(options.receipts_dir.as_deref())?;
    let mut card = Vec::new();
    match options.share_format() {
        ShareFormat::Markdown => summary.markdown(&mut card)?,
        ShareFormat::Json => json(&mut card, &summary)?,
        ShareFormat::Svg => summary.svg(&mut card)?,
    }
    if let Some(path) = options.out {
        ops_files::checked_path(&path)
            .and_then(|path| ops_files::create_new(&path, &card, 0o600))
            .map_err(|_| anyhow!("cannot create --out file, use a new path without symlinks"))?;
    } else {
        out.write_all(&card)?;
    }
    Ok(())
}

pub fn run(options: Options, out: &mut impl Write) -> Result<std::process::ExitCode> {
    if options.share {
        share(options, out)?;
        return Ok(exit(false));
    }
    let dir = options
        .receipts_dir
        .context("--receipts-dir is required unless --share is set")?;
    let mut card = YieldCard::default();
    card.counters = aggregate(&dir, false, |name, receipt| {
        if let Some(receipt) = receipt {
            let label = receipt
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| id.len() <= 256)
                .unwrap_or(name);
            card.evidence.push(label.to_owned());
        } else {
            card.skipped.push(name.to_owned());
        }
    })?;
    if let Some(path) = options.html_out {
        let path = ops_files::checked_path(&path)?;
        ops_files::create_new(&path, html(&card).as_bytes(), 0o600)?;
    }
    if options.json {
        json(out, &card)?;
    } else {
        writeln!(
            out,
            "Factory Yield Card\n\n{:<28} {:>12}",
            "METRIC", "VALUE"
        )?;
        for (label, value) in card.counters.metrics() {
            writeln!(out, "{label:<28} {value:>12}")?;
        }
        for name in card.skipped {
            writeln!(out, "Unrecognized receipt {}", terminal(&name))?;
        }
    }
    Ok(exit(false))
}
