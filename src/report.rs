use std::fs;
use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;
use serde_json::Value;

use crate::{exit, json, ops_files, terminal};

const MAX_RECEIPT_BYTES: usize = 64 * 1024;
const MAX_RECEIPTS: usize = 4096;

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    receipts_dir: PathBuf,
    #[arg(long)]
    html_out: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Default, Serialize)]
struct YieldCard {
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
    evidence: Vec<String>,
    skipped: Vec<String>,
}

impl YieldCard {
    fn add(&mut self, name: &str, receipt: &Value) -> Result<()> {
        ensure!(receipt.is_object(), "receipt must be a JSON object");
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
            _ => {
                self.skipped.push(name.to_owned());
                return Ok(());
            }
        }
        let label = receipt
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| id.len() <= 256)
            .unwrap_or(name);
        self.evidence.push(label.to_owned());
        Ok(())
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
    for (metric, value) in card.metrics() {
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

pub fn run(options: Options, out: &mut impl Write) -> Result<std::process::ExitCode> {
    let dir = ops_files::checked_path(&options.receipts_dir)?;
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
    let mut card = YieldCard::default();
    for path in paths {
        let file = ops_files::open_regular(&path)?;
        let name = path
            .file_name()
            .context("missing receipt filename")?
            .to_string_lossy();
        let bytes = ops_files::read_bounded(&file, MAX_RECEIPT_BYTES)
            .with_context(|| format!("read receipt {name}"))?;
        let receipt =
            serde_json::from_slice(&bytes).with_context(|| format!("parse receipt {name}"))?;
        card.add(&name, &receipt)
            .with_context(|| format!("aggregate receipt {name}"))?;
        card.receipts_read += 1;
    }
    let total = card.gate_passed as f64 + card.gate_failed as f64;
    card.gate_pass_rate = (total > 0.0).then(|| card.gate_passed as f64 / total);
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
        for (label, value) in card.metrics() {
            writeln!(out, "{label:<28} {value:>12}")?;
        }
        for name in card.skipped {
            writeln!(out, "Unrecognized receipt {}", terminal(&name))?;
        }
    }
    Ok(exit(false))
}
