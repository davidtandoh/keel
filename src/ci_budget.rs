//! Read-only CI evidence collection and pure allowance policy for CLI and UI.
use crate::{
    process,
    schema::{self, CiBudget, Fleet},
};
use anyhow::Result;
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use std::{io::Write, path::PathBuf, process::ExitCode};

// Four seconds per subprocess; at most three remotes and four API requests.
// Credential and Git probes use the shared 4 MiB cap. HTTP is capped at
// 512 KiB including headers; reports retain at most fifty runs.
const PROBE_SECONDS: u64 = 4;
// Keep each HTTP request within the two-second cold-probe budget.
const HTTP_SECONDS: u64 = 2;
const CONNECT_SECONDS: u64 = 1;
const MAX_REPOS: usize = 3;
const MAX_RUNS: usize = 50;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkflowRunSummary {
    pub repo: String,
    pub name: String,
    pub conclusion: String,
    pub branch: String,
    pub created_at: String,
}
#[derive(Debug, Serialize)]
pub struct CiBudgetReport {
    pub status: &'static str,
    pub used_minutes: Option<u64>,
    pub estimated_minutes: Option<u64>,
    pub included_minutes: u64,
    pub remaining_minutes: Option<u64>,
    pub percent_used: Option<u8>,
    pub preemption_active: bool,
    pub skip_ci_recommended: bool,
    pub local_verify_host: Option<String>,
    pub probe_source: &'static str,
    pub recent_failures: usize,
    pub recent_runs: Vec<WorkflowRunSummary>,
    pub recommended_action: String,
    pub note: String,
}

fn sanitized(value: &str) -> String {
    crate::local_file::display_metadata(&crate::terminal(value), 256)
        .unwrap_or_else(|| "[redacted]".into())
}

pub fn evaluate_ci_budget(
    config: &CiBudget,
    billing: Option<(u64, u64)>,
    runs: Option<Vec<WorkflowRunSummary>>,
) -> CiBudgetReport {
    let included_minutes = billing.map_or(config.monthly_limit_minutes, |(_, limit)| limit);
    let used_minutes = billing.map(|(used, _)| used);
    let percent_used = used_minutes.map(|used| {
        if included_minutes == 0 {
            100
        } else {
            (u128::from(used) * 100 / u128::from(included_minutes)).min(100) as u8
        }
    });
    let runs_available = runs.is_some();
    let mut recent_runs = runs.unwrap_or_default();
    recent_runs.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.repo.cmp(&b.repo))
    });
    recent_runs.truncate(MAX_RUNS);
    let recent_failures = recent_runs
        .iter()
        .filter(|run| {
            matches!(
                run.conclusion.as_str(),
                "failure" | "timed_out" | "action_required" | "startup_failure"
            )
        })
        .count();
    for run in &mut recent_runs {
        run.repo = sanitized(&run.repo);
        run.name = sanitized(&run.name);
        run.conclusion = sanitized(&run.conclusion);
        run.branch = sanitized(&run.branch);
        run.created_at = sanitized(&run.created_at);
    }
    let preemption_active =
        config.skip_ci_active || percent_used.is_some_and(|p| p >= config.preempt_percent);
    let status = if preemption_active {
        "red"
    } else if percent_used.is_some_and(|p| p >= config.warn_percent) || recent_failures >= 2 {
        "amber"
    } else if billing.is_some() || runs_available {
        "green"
    } else {
        "unavailable"
    };
    let skip_ci_recommended = matches!(status, "red" | "amber");
    let local_verify_host = config.local_verify_host.as_deref().map(sanitized);
    let recommended_action = if skip_ci_recommended {
        format!(
            "Run verification on {} and use [skip ci] for deferrable work.{}",
            local_verify_host
                .as_deref()
                .unwrap_or("a local verification host"),
            if preemption_active {
                " Defer P2/P3 workloads; retain P0/P1 admission."
            } else {
                " Review recent CI failures."
            }
        )
    } else if status == "unavailable" {
        "Configure ci_budget.github_owner and check GitHub CLI authentication and connectivity."
            .into()
    } else {
        "Continue normal CI; monitor allowance and workflow health.".into()
    };
    CiBudgetReport {
        status,
        used_minutes,
        estimated_minutes: None,
        included_minutes,
        remaining_minutes: used_minutes.map(|used| included_minutes.saturating_sub(used)),
        percent_used,
        preemption_active,
        skip_ci_recommended,
        local_verify_host,
        probe_source: if billing.is_some() {
            "github_billing"
        } else if runs_available {
            "workflow_runs"
        } else if config.skip_ci_active {
            "config_only"
        } else {
            "unavailable"
        },
        recent_failures,
        recent_runs,
        recommended_action,
        note: if billing.is_none() {
            "Billing unavailable; remaining allowance is unknown. Workflow health and configured preemption still apply.".into()
        } else if !runs_available {
            "Billing available; recent workflow health is unavailable.".into()
        } else {
            "Billing and recent workflow health collected successfully.".into()
        },
    }
}

fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn github_repo(remote: &str) -> Option<(String, String)> {
    let path = remote
        .trim()
        .strip_prefix("https://github.com/")
        .or_else(|| remote.trim().strip_prefix("git@github.com:"))
        .or_else(|| remote.trim().strip_prefix("ssh://git@github.com/"))?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    (valid_component(owner) && valid_component(repo)).then(|| (owner.into(), repo.into()))
}
fn workflow_runs(repo: &str, value: &serde_json::Value) -> Option<Vec<WorkflowRunSummary>> {
    value
        .get("workflow_runs")?
        .as_array()?
        .iter()
        .take(MAX_RUNS)
        .map(|run| {
            Some(WorkflowRunSummary {
                repo: repo.into(),
                name: run.get("name")?.as_str()?.into(),
                conclusion: match run.get("conclusion")? {
                    serde_json::Value::Null => "pending",
                    value => value.as_str()?,
                }
                .into(),
                branch: run.get("head_branch")?.as_str()?.into(),
                created_at: run.get("created_at")?.as_str()?.into(),
            })
        })
        .collect()
}

pub fn collect(fleet: Option<&Fleet>) -> CiBudgetReport {
    let env_ref = std::env::var("KEEL_CI_BILLING_TOKEN_REF")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::var_os("KEEL_GH_BILLING_TOKEN")
                .is_some()
                .then(|| "env:KEEL_GH_BILLING_TOKEN".to_owned())
        });
    collect_with_billing_token(fleet, env_ref.as_deref())
}

fn collect_impl(fleet: Option<&Fleet>, billing_token_ref: Option<&str>) -> CiBudgetReport {
    let defaults = CiBudget::default();
    let config = fleet
        .and_then(|fleet| fleet.ci_budget.as_ref())
        .unwrap_or(&defaults);
    let repos: Vec<_> = fleet
        .into_iter()
        .flat_map(|fleet| &fleet.factories)
        .flat_map(|factory| {
            factory
                .repos
                .iter()
                .map(move |repo| factory.declared_path(repo))
        })
        .take(MAX_REPOS)
        .filter_map(|path| {
            let output = process::bounded_output(
                process::git_command(&path).args(["remote", "get-url", "origin"]),
                PROBE_SECONDS,
            )
            .ok()?;
            github_repo(std::str::from_utf8(&output).ok()?)
        })
        .collect();
    let owner = config
        .github_owner
        .as_deref()
        .or_else(|| repos.first().map(|(owner, _)| owner.as_str()));
    let default_token = process::bounded_output(
        std::process::Command::new("gh").args(["auth", "token", "--hostname", "github.com"]),
        PROBE_SECONDS,
    )
    .ok()
    .and_then(|bytes| BillingToken::from_bytes(bytes).ok());
    let billing_token = billing_token_ref.and_then(|reference| read_billing_token(reference).ok());
    let billing_credential_unavailable = billing_token_ref.is_some() && billing_token.is_none();
    let billing = owner
        .filter(|owner| valid_component(owner) && !billing_credential_unavailable)
        .and_then(|owner| {
            fetch_cached_ci_response(
                &format!("/users/{owner}/settings/billing/actions"),
                billing_token.as_ref().or(default_token.as_ref()),
            )
            .ok()
        });
    let mut bodies = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (owner, repo) in repos {
        let repo = format!("{owner}/{repo}");
        if !seen.insert(repo.clone()) {
            continue;
        }
        if let Ok(response) = fetch_cached_ci_response(
            &format!("/repos/{repo}/actions/runs?per_page=15"),
            default_token.as_ref(),
        ) && response.status == 200
        {
            bodies.push((repo, response.body));
        }
    }
    let references: Vec<_> = bodies
        .iter()
        .map(|(repo, body)| (repo.as_str(), body.as_slice()))
        .collect();
    let mut report = report_from_responses(
        config,
        billing.as_ref().map_or(0, |r| r.status),
        billing.as_ref().map_or(&[][..], |r| r.body.as_slice()),
        &references,
    )
    .unwrap_or_else(|_| evaluate_ci_budget(config, None, None));
    if billing_credential_unavailable {
        report.probe_source = "billing_credential_unavailable";
        report.note = "Configured billing credential unavailable. Set KEEL_GH_BILLING_TOKEN (or KEEL_CI_BILLING_TOKEN_REF). Runtime estimates cover observed runs only.".into();
    }
    report
}

/// Maximum body accepted from either GitHub endpoint.
pub const MAX_HTTP_BYTES: usize = 512 * 1024;
pub const CACHE_TTL_SECONDS: u64 = 120;

/// Opaque credential: Debug and serialization never expose the material.
pub struct BillingToken(String);
impl std::fmt::Debug for BillingToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BillingToken([redacted])")
    }
}
impl Serialize for BillingToken {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str("[redacted]")
    }
}

impl BillingToken {
    fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        anyhow::ensure!(bytes.len() <= 4096, "billing credential unavailable");
        let value = String::from_utf8(bytes)
            .map_err(|_| anyhow::anyhow!("billing credential unavailable"))?;
        let value = value.trim();
        anyhow::ensure!(
            !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "billing credential unavailable"
        );
        Ok(Self(value.to_owned()))
    }
}

/// Resolve only an explicit environment variable or macOS keychain service.
/// All failures are fixed text; neither the reference nor subprocess output escapes.
pub fn read_billing_token(reference: &str) -> Result<BillingToken> {
    let (kind, name) = reference
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("invalid billing credential reference"))?;
    anyhow::ensure!(
        !name.is_empty()
            && name.len() <= 128
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
        "invalid billing credential reference"
    );
    let bytes = match kind {
        "env" if name.starts_with("KEEL_") && name.len() > "KEEL_".len() => std::env::var(name)
            .map(String::into_bytes)
            .map_err(|_| anyhow::anyhow!("billing credential unavailable"))?,
        "keychain" => process::bounded_output(
            std::process::Command::new("security").args([
                "find-generic-password",
                "-s",
                name,
                "-w",
            ]),
            PROBE_SECONDS,
        )
        .map_err(|_| anyhow::anyhow!("billing credential unavailable"))?,
        _ => anyhow::bail!("invalid billing credential reference"),
    };
    BillingToken::from_bytes(bytes)
}

#[derive(Clone)]
pub struct CiResponse {
    pub status: u16,
    pub etag: Option<String>,
    pub body: Vec<u8>,
}

/// One endpoint per cache. Caller owns endpoint identity; no global token cache.
#[derive(Default)]
pub struct EtagCache {
    response: Option<CiResponse>,
    checked_at: u64,
}
impl EtagCache {
    pub fn get(&self, now: u64) -> Option<&CiResponse> {
        (now >= self.checked_at && now - self.checked_at < CACHE_TTL_SECONDS)
            .then_some(self.response.as_ref())
            .flatten()
    }
    pub fn conditional_etag(&self) -> Option<&str> {
        self.response.as_ref()?.etag.as_deref()
    }
    pub fn update(&mut self, mut response: CiResponse, now: u64) -> Result<&CiResponse> {
        anyhow::ensure!(
            response.body.len() <= MAX_HTTP_BYTES,
            "CI response exceeds byte limit"
        );
        if let Some(etag) = &response.etag {
            anyhow::ensure!(
                etag.len() <= 256 && !etag.chars().any(char::is_control),
                "invalid CI cache validator"
            );
        }
        if response.status == 304 {
            let cached = self
                .response
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("CI cache miss for not-modified response"))?;
            if response.etag.is_some() {
                cached.etag = response.etag.take();
            }
        } else {
            anyhow::ensure!(response.status == 200, "CI response unavailable");
            self.response = Some(response);
        }
        self.checked_at = now;
        self.response
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("CI cache unavailable"))
    }
}

/// Transport is injected for offline tests and for conditional HTTP requests.
pub fn cached_ci_response<F>(cache: &mut EtagCache, now: u64, fetch: F) -> Result<CiResponse>
where
    F: FnOnce(Option<&str>) -> Result<CiResponse>,
{
    if let Some(response) = cache.get(now) {
        return Ok(response.clone());
    }
    let response = fetch(cache.conditional_etag())?;
    if matches!(response.status, 200 | 304) {
        Ok(cache.update(response, now)?.clone())
    } else {
        Ok(response)
    }
}

fn fetch_cached_ci_response(endpoint: &str, token: Option<&BillingToken>) -> Result<CiResponse> {
    use std::sync::{LazyLock, Mutex};
    use std::time::Instant;

    // Cache only bounded responses. Partition by credential fingerprint so
    // switching identities cannot reuse private evidence or its validator.
    type CacheEntry = (String, Option<String>, EtagCache);
    static CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    let fingerprint = token
        .map(|token| crate::component::digest(token.0.as_bytes(), 4096))
        .transpose()?;
    let mut entries = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    let cache = if let Some(index) = entries
        .iter()
        .position(|(key, auth, _)| key == endpoint && *auth == fingerprint)
    {
        &mut entries[index].2
    } else {
        if entries.len() == MAX_REPOS + 1 {
            entries.remove(0);
        }
        &mut entries
            .push_mut((endpoint.to_owned(), fingerprint, EtagCache::default()))
            .2
    };
    cached_ci_response(cache, START.elapsed().as_secs(), |etag| {
        fetch_ci_response(endpoint, token, etag)
    })
}

/// Bounded curl transport. Credential travels through stdin, never argv or stderr.
pub fn fetch_ci_response(
    endpoint: &str,
    token: Option<&BillingToken>,
    etag: Option<&str>,
) -> Result<CiResponse> {
    use std::io::Read;
    use std::process::Stdio;
    anyhow::ensure!(
        endpoint.starts_with('/')
            && endpoint.len() <= 512
            && endpoint
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_.-?=&".contains(&b)),
        "invalid CI endpoint"
    );
    let mut config = String::new();
    if let Some(token) = token {
        config.push_str(&format!("header = \"Authorization: Bearer {}\"\n", token.0));
    }
    if let Some(etag) = etag {
        anyhow::ensure!(
            etag.len() <= 256 && !etag.chars().any(char::is_control),
            "invalid CI cache validator"
        );
        config.push_str(&format!(
            "header = \"If-None-Match: {}\"\n",
            etag.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    let timeout = HTTP_SECONDS.to_string();
    let connect_timeout = CONNECT_SECONDS.to_string();
    let mut child = std::process::Command::new("curl")
        .args([
            "--disable",
            "--silent",
            "--suppress-connect-headers",
            "--max-time",
            &timeout,
            "--connect-timeout",
            &connect_timeout,
            "--max-filesize",
            "524288",
            "--include",
            "--config",
            "-",
            "--url",
        ])
        .arg(format!("https://api.github.com{endpoint}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow::anyhow!("CI transport unavailable"))?;
    let result = (|| -> Result<Vec<u8>> {
        if let Some(mut input) = child.stdin.take() {
            input.write_all(config.as_bytes())?;
        }
        let mut bytes = Vec::new();
        if let Some(output) = child.stdout.take() {
            output
                .take((MAX_HTTP_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
        }
        anyhow::ensure!(
            bytes.len() <= MAX_HTTP_BYTES,
            "CI response exceeds byte limit"
        );
        Ok(bytes)
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child
        .wait()
        .map_err(|_| anyhow::anyhow!("CI transport unavailable"))?;
    let bytes =
        result.map_err(|_| anyhow::anyhow!("CI transport unavailable or response too large"))?;
    anyhow::ensure!(status.success(), "CI transport unavailable");
    let response = parse_ci_http(&bytes)?;
    if let Some(token) = token {
        // Reject even an unexpected server echo before it can enter any cache.
        anyhow::ensure!(
            !response
                .body
                .windows(token.0.len())
                .any(|part| part == token.0.as_bytes())
                && !response
                    .etag
                    .as_deref()
                    .is_some_and(|etag| etag.contains(&token.0)),
            "CI response contains credential material"
        );
    }
    Ok(response)
}

pub fn parse_ci_http(bytes: &[u8]) -> Result<CiResponse> {
    anyhow::ensure!(
        bytes.len() <= MAX_HTTP_BYTES,
        "CI response exceeds byte limit"
    );
    let boundary = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("invalid CI response"))?;
    let headers = std::str::from_utf8(&bytes[..boundary])
        .map_err(|_| anyhow::anyhow!("invalid CI response"))?;
    let status = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("invalid CI response"))?;
    let etag = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("etag"))
        .map(|(_, value)| value.trim().to_owned());
    Ok(CiResponse {
        status,
        etag,
        body: bytes[boundary + 4..].to_vec(),
    })
}

/// Independently decode billing and runs. Invalid or denied billing cannot erase runs.
pub fn report_from_responses(
    config: &CiBudget,
    billing_status: u16,
    billing_body: &[u8],
    run_bodies: &[(&str, &[u8])],
) -> Result<CiBudgetReport> {
    anyhow::ensure!(
        billing_body.len() <= MAX_HTTP_BYTES && run_bodies.len() <= MAX_REPOS,
        "CI response exceeds limit"
    );
    let billing = (billing_status == 200)
        .then(|| serde_json::from_slice::<serde_json::Value>(billing_body).ok())
        .flatten()
        .and_then(|v| {
            Some((
                v["total_minutes_used"].as_u64()?,
                v["included_minutes"].as_u64()?,
            ))
        });
    let mut runs = None;
    let mut estimate = 0_u64;
    let mut durations = std::collections::BTreeMap::new();
    for (repo, body) in run_bodies {
        anyhow::ensure!(
            body.len() <= MAX_HTTP_BYTES,
            "CI response exceeds byte limit"
        );
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body)
            && let Some(recent) = workflow_runs(repo, &value)
        {
            for run in value["workflow_runs"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_RUNS)
            {
                let duration = run["run_started_at"]
                    .as_str()
                    .and_then(crate::utc::timestamp)
                    .zip(run["updated_at"].as_str().and_then(crate::utc::timestamp))
                    .filter(|(start, end)| end.0 >= start.0)
                    .map(|(start, end)| (end.0 - start.0) as u64);
                if let (Some(name), Some(created), Some(seconds)) =
                    (run["name"].as_str(), run["created_at"].as_str(), duration)
                {
                    durations.insert(
                        (repo.to_string(), sanitized(name), created.to_owned()),
                        seconds.div_ceil(60),
                    );
                }
            }
            runs.get_or_insert_with(Vec::new).extend(recent);
        }
    }
    let mut report = evaluate_ci_budget(config, billing, runs);
    let mut measured = false;
    for run in &report.recent_runs {
        if let Some(minutes) =
            durations.get(&(run.repo.clone(), run.name.clone(), run.created_at.clone()))
        {
            estimate = estimate.saturating_add(*minutes);
            measured = true;
        }
    }
    report.estimated_minutes = measured.then_some(estimate);
    if billing.is_none() && matches!(billing_status, 401 | 403) {
        report.probe_source = "runs_only_no_billing_scope";
        report.note = "Billing scope unavailable; allowance unknown. Set KEEL_GH_BILLING_TOKEN to query Actions billing. Runtime estimates cover observed runs only.".into();
    }
    Ok(report)
}

/// CLI-ready adapter; default runs auth remains separate from the billing token.
pub fn collect_with_billing_token(
    fleet: Option<&Fleet>,
    billing_token_ref: Option<&str>,
) -> CiBudgetReport {
    collect_impl(fleet, billing_token_ref)
}

#[derive(Subcommand)]
pub enum Command {
    Status(Options),
}
#[derive(Args)]
pub struct Options {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    json: bool,
}
impl Command {
    pub fn json_requested(&self) -> bool {
        let Self::Status(options) = self;
        options.json
    }
    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        let Self::Status(options) = self;
        let fleet = schema::load(&options.config)?;
        let report = collect(Some(&fleet));
        if options.json {
            crate::json(out, &report)?;
        } else {
            writeln!(
                out,
                "CI: {}\n{}\n{}",
                report.status, report.recommended_action, report.note
            )?;
        }
        Ok(ExitCode::SUCCESS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thresholds_and_unknown_allowance() {
        let config = CiBudget::default();
        for (used, status, preempt) in [
            (0, "green", false),
            (1399, "green", false),
            (1400, "amber", false),
            (1699, "amber", false),
            (1700, "red", true),
            (2500, "red", true),
            (u64::MAX, "red", true),
        ] {
            let report = evaluate_ci_budget(&config, Some((used, 2000)), Some(vec![]));
            assert_eq!(report.status, status);
            assert_eq!(report.preemption_active, preempt);
            assert_eq!(report.skip_ci_recommended, status != "green");
            assert_eq!(
                report.remaining_minutes,
                Some(2000_u64.saturating_sub(used))
            );
        }
        let report = evaluate_ci_budget(&config, None, None);
        assert_eq!(report.status, "unavailable");
        assert_eq!(report.percent_used, None);
        assert_eq!(report.probe_source, "unavailable");
        assert_eq!(
            evaluate_ci_budget(&config, Some((0, 0)), None).status,
            "red"
        );
    }
    #[test]
    fn explicit_preemption_survives_failed_billing() {
        let config = CiBudget {
            skip_ci_active: true,
            local_verify_host: Some("build-host".into()),
            ..CiBudget::default()
        };
        for runs in [None, Some(vec![])] {
            let report = evaluate_ci_budget(&config, None, runs);
            assert_eq!(report.status, "red");
            assert!(report.preemption_active && report.skip_ci_recommended);
            assert!(report.recommended_action.contains("build-host"));
            assert!(report.recommended_action.contains("[skip ci]"));
        }
    }
    fn run(conclusion: &str) -> WorkflowRunSummary {
        WorkflowRunSummary {
            repo: "org/repo".into(),
            name: "test\u{1b}\n".into(),
            conclusion: conclusion.into(),
            branch: "main".into(),
            created_at: "2026-01-01".into(),
        }
    }
    #[test]
    fn workflow_fallback_health_and_bounded_sanitized_report() {
        for (count, status) in [(0, "green"), (1, "green"), (2, "amber"), (24, "amber")] {
            let report = evaluate_ci_budget(
                &CiBudget::default(),
                None,
                Some(vec![run("failure"); count]),
            );
            assert_eq!(report.status, status);
            assert_eq!(report.probe_source, "workflow_runs");
            assert_eq!(report.recent_failures, count);
            assert_eq!(report.recent_runs.len(), count.min(MAX_RUNS));
            assert!(
                report
                    .recent_runs
                    .iter()
                    .all(|run| !run.name.chars().any(char::is_control))
            );
            assert_eq!(report.used_minutes, None);
        }
    }
    #[test]
    fn remote_and_run_parsing_rejects_untrusted_shapes() {
        assert_eq!(
            github_repo("git@github.com:org/repo.git"),
            Some(("org".into(), "repo".into()))
        );
        assert_eq!(
            github_repo("https://github.com/org/repo.git"),
            Some(("org".into(), "repo".into()))
        );
        for remote in [
            "https://example.com/org/repo",
            "https://github.com/org/../repo",
            "git@github.com:org/repo?x",
            "https://token@github.com/org/repo",
            "https://x-access-token:fixture@github.com/org/repo.git",
        ] {
            assert!(github_repo(remote).is_none());
        }
        assert!(workflow_runs("org/repo", &serde_json::json!({})).is_none());
        assert!(workflow_runs("org/repo", &serde_json::json!({"workflow_runs":[{}]})).is_none());
        assert_eq!(
            workflow_runs("org/repo", &serde_json::json!({"workflow_runs":[]})).map(|r| r.len()),
            Some(0)
        );
    }
}
