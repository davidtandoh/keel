// Compile the binary modules unchanged: these entrypoints are deliberately not
// exported through lib.rs until the parallel CLI integration lands.
include!("../src/main.rs");

#[test]
fn catalog_two_tiers_and_audit() -> anyhow::Result<()> {
    let root = std::env::temp_dir().join(jobs::new_id()?);
    std::fs::create_dir(&root)?;
    let override_yaml = "repo: '*'\nentity:\n  kind: Component\n  metadata: {name: external}\n  spec: {lifecycle: fork, dependsOn: ['component:default/missing']}\n";
    let overrides = vec![catalog::CatalogOverride::from_yaml(override_yaml)?];
    let unlinked = catalog::resolve_entity(&root, &[])?;
    assert_eq!(unlinked.source, catalog::CatalogSource::Unlinked);
    assert!(
        unlinked
            .init_hint
            .as_deref()
            .is_some_and(|s| s.starts_with("keel catalog init"))
    );
    let external = catalog::resolve_entity(&root, &overrides)?;
    assert_eq!(external.source, catalog::CatalogSource::EstateOverride);
    let report = catalog::audit_catalog(&[unlinked, external]);
    assert_eq!(report.linked, 1);
    assert_eq!(report.coverage_percent, 50.0);
    assert_eq!(report.broken_dependencies.len(), 1);
    std::fs::write(
        root.join("catalog-info.yaml"),
        "kind: Component\nmetadata: {name: local}\nspec: {lifecycle: production}\n",
    )?;
    assert_eq!(
        catalog::resolve_entity(&root, &overrides)?.source,
        catalog::CatalogSource::RepoLocal
    );
    std::fs::write(root.join("catalog-info.yaml"), "broken: [")?;
    assert!(catalog::resolve_entity(&root, &overrides).is_err());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn telemetry_four_states_dedup_and_stale_host() -> anyhow::Result<()> {
    use method::telemetry::*;
    let now = 90 * 86400;
    let event = TelemetryEvent {
        session_id: "session-a".into(),
        skill: "ship".into(),
        timestamp_bucket: now - 86400,
        harness: "codex".into(),
        friction: 0,
        review_needed: false,
    };
    let host = HostTelemetry {
        host: "local".into(),
        collected_at: now,
        stale: false,
        skills: vec!["ship".into(), "unused".into()],
        events: vec![event.clone()],
        counters: Default::default(),
        counter_window_days: None,
        reviews: Vec::new(),
        truncated: false,
    };
    let mut remote = host.clone();
    remote.host = "worker".into();
    remote.stale = true;
    let merged = merge_host_telemetry(&[host, remote], &[event], 30)?;
    assert_eq!(merged.skills["ship"].invocations_total, 1);
    assert_eq!(merged.skills["ship"].health_status, "active");
    assert_eq!(merged.skills["unused"].health_status, "unused");
    assert_eq!(merged.stale_hosts, ["worker"]);
    assert_eq!(skill_health(1, 0, 0, false), "dormant");
    assert_eq!(skill_health(0, 0, 0, true), "review_needed");
    assert_eq!(skill_health(1, 1, 1, false), "review_needed");
    Ok(())
}

#[test]
fn ci_forbidden_billing_retains_runs_and_estimates() -> anyhow::Result<()> {
    let runs = br#"{"workflow_runs":[{"name":"test","conclusion":"failure","head_branch":"main","created_at":"2026-01-01T00:00:00Z","run_started_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:02:01Z"}]}"#;
    let report = ci_budget::report_from_responses(
        &schema::CiBudget::default(),
        403,
        b"forbidden",
        &[("org/repo", runs.as_slice())],
    )?;
    assert_eq!(report.probe_source, "runs_only_no_billing_scope");
    assert_eq!(report.recent_runs.len(), 1);
    assert_eq!(report.recent_failures, 1);
    assert_eq!(report.estimated_minutes, Some(3));
    assert!(report.note.contains("KEEL_GH_BILLING_TOKEN"));
    Ok(())
}

struct LaneFixture(PathBuf);
impl LaneFixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir().join(jobs::new_id()?);
        std::fs::create_dir(&root)?;
        Ok(Self(root.canonicalize()?))
    }
    fn git(&self, args: &[&str]) -> Result<()> {
        process::bounded_output(process::git_command(&self.0).args(args), 2)?;
        Ok(())
    }
}
impl Drop for LaneFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn catalog_preview_detects_fork_and_apply_never_dirties_it() -> Result<()> {
    let f = LaneFixture::new()?;
    f.git(&["init", "--quiet"])?;
    f.git(&[
        "remote",
        "add",
        "upstream",
        "https://example.invalid/org/project.git",
    ])?;
    std::fs::write(f.0.join("Cargo.toml"), "")?;
    std::fs::create_dir_all(f.0.join(".github/workflows"))?;
    std::fs::write(f.0.join(".github/workflows/check.yml"), "")?;
    let plan = catalog::plan_catalog_init(&f.0, Some("platform"), None)?;
    assert!(plan.estate_override && plan.ci_present);
    assert_eq!(plan.stack.as_deref(), Some("rust"));
    assert!(!f.0.join("catalog-info.yaml").exists());
    assert!(catalog::apply_catalog_init(&plan, None).is_err());
    assert!(catalog::apply_catalog_init(&plan, Some(&f.0.join("override.yaml"))).is_err());
    let estate = LaneFixture::new()?;
    let path = estate.0.join("project.yaml");
    let receipt = catalog::apply_catalog_init(&plan, Some(&path))?;
    assert_eq!(serde_json::to_value(receipt)?["applied"], true);
    let overrides = catalog::read_catalog_overrides(&estate.0)?;
    assert_eq!(
        catalog::resolve_entity(&f.0, &overrides)?.source,
        catalog::CatalogSource::EstateOverride
    );
    assert!(catalog::apply_catalog_init(&plan, Some(&path)).is_err());
    assert!(!f.0.join("catalog-info.yaml").exists());
    Ok(())
}

#[test]
fn catalog_explicit_estate_lifecycle_without_upstream() -> Result<()> {
    let repo = LaneFixture::new()?;
    repo.git(&["init", "--quiet"])?;
    let estate = LaneFixture::new()?;
    for lifecycle in ["fork", "reference", "scratch", "archived"] {
        let plan = catalog::plan_catalog_init(&repo.0, None, Some(lifecycle))?;
        assert!(plan.estate_override, "{lifecycle}");
        assert!(catalog::apply_catalog_init(&plan, None).is_err());
        let receipt =
            catalog::apply_catalog_init(&plan, Some(&estate.0.join(format!("{lifecycle}.yaml"))))?;
        assert_eq!(receipt.source, catalog::CatalogSource::EstateOverride);
    }
    assert!(!repo.0.join("catalog-info.yaml").exists());
    Ok(())
}

#[test]
fn catalog_rejects_missing_and_non_utf8_names_before_matching_globs() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let repo = LaneFixture::new()?;
    let path = repo.0.join(std::ffi::OsStr::from_bytes(b"invalid-\xff"));
    // macOS APFS refuses non-UTF-8 directory creation (EILSEQ); resolve_entity
    // must still reject the non-UTF-8 path name directly on every OS.
    let _ = std::fs::create_dir(&path);
    let overrides = [catalog::CatalogOverride::from_yaml(
        "repo: '*'\nentity:\n  kind: Component\n  metadata: {name: external}\n  spec: {lifecycle: fork}\n",
    )?];
    assert!(catalog::resolve_entity(&path, &overrides).is_err());
    assert!(catalog::resolve_entity(std::path::Path::new("/"), &overrides).is_err());
    Ok(())
}

#[test]
fn catalog_local_apply_revalidates_plan_and_refuses_overwrite() -> Result<()> {
    let f = LaneFixture::new()?;
    f.git(&["init", "--quiet"])?;
    let plan = catalog::plan_catalog_init(&f.0, None, Some("production"))?;
    f.git(&[
        "remote",
        "add",
        "upstream",
        "https://example.invalid/org/project.git",
    ])?;
    assert!(catalog::apply_catalog_init(&plan, None).is_err());
    f.git(&["remote", "remove", "upstream"])?;
    catalog::apply_catalog_init(&plan, None)?;
    assert!(catalog::apply_catalog_init(&plan, None).is_err());
    assert_eq!(
        catalog::audit_catalog(&[catalog::resolve_entity(&f.0, &[])?]).coverage_percent,
        100.0
    );
    assert_eq!(catalog::audit_catalog(&[]).coverage_percent, 0.0);
    assert!(catalog::plan_catalog_init(&f.0, None, Some("unknown")).is_err());
    Ok(())
}

#[test]
fn catalog_bounds_aliases_symlinks_and_exact_match_priority() -> Result<()> {
    let f = LaneFixture::new()?;
    let name =
        f.0.file_name()
            .context("fixture name")?
            .to_str()
            .context("UTF-8")?;
    let registry = |pattern: &str, entity: &str| {
        catalog::CatalogOverride::from_yaml(&format!(
            "repo: '{pattern}'\nentity:\n  kind: Component\n  metadata: {{name: {entity}}}\n  spec: {{lifecycle: scratch}}\n"
        ))
    };
    let overrides = vec![registry("*", "glob")?, registry(name, "exact")?];
    assert_eq!(
        catalog::resolve_entity(&f.0, &overrides)?
            .entity
            .context("entity")?
            .name,
        "exact"
    );
    assert!(catalog::CatalogOverride::from_yaml("repo: '*'\nentity: &x [*x]").is_err());
    assert!(catalog::CatalogOverride::from_yaml(&"x".repeat(65537)).is_err());
    std::fs::write(f.0.join("catalog-info.yaml"), "x".repeat(65537))?;
    assert!(catalog::resolve_entity(&f.0, &overrides).is_err());
    std::fs::remove_file(f.0.join("catalog-info.yaml"))?;
    std::os::unix::fs::symlink("missing", f.0.join("catalog-info.yaml"))?;
    assert!(catalog::resolve_entity(&f.0, &overrides).is_err());
    Ok(())
}

fn telemetry_fixture() -> method::telemetry::HostTelemetry {
    method::telemetry::HostTelemetry {
        host: "local".into(),
        collected_at: 100 * 86400,
        stale: false,
        skills: vec!["ship".into(), "review".into(), "unused".into()],
        events: vec![method::telemetry::TelemetryEvent {
            session_id: "session".into(),
            skill: "ship".into(),
            timestamp_bucket: 80 * 86400,
            harness: "codex".into(),
            friction: 0,
            review_needed: false,
        }],
        counters: Default::default(),
        counter_window_days: None,
        reviews: vec!["review".into()],
        truncated: false,
    }
}

#[test]
fn telemetry_window_roundtrip_and_missing_invocations_with_review() -> Result<()> {
    use method::telemetry::*;
    let snapshot = telemetry_fixture();
    let bytes = snapshot.to_json(DEFAULT_DORMANT_AFTER_DAYS)?;
    assert!(bytes.len() <= MAX_HOST_BYTES);
    let parsed = HostTelemetry::from_json(&bytes)?;
    let recent = merge_host_telemetry(std::slice::from_ref(&parsed), &[], 30)?;
    let short = merge_host_telemetry(std::slice::from_ref(&parsed), &[], 7)?;
    assert_eq!(recent.skills["ship"].health_status, "active");
    assert_eq!(short.skills["ship"].health_status, "dormant");
    assert_eq!(recent.skills["review"].invocations_total, 0);
    assert_eq!(recent.skills["review"].health_status, "review_needed");
    assert!(merge_host_telemetry(&[parsed], &[], 0).is_err());
    assert!(HostTelemetry::from_json(&vec![b' '; MAX_HOST_BYTES + 1]).is_err());
    Ok(())
}

#[test]
fn telemetry_dedup_keeps_distinct_skill_time_and_strongest_review() -> Result<()> {
    use method::telemetry::*;
    let mut local = telemetry_fixture();
    let mut remote = local.clone();
    remote.host = "worker".into();
    remote.collected_at -= 61;
    remote.events[0].friction = 2;
    let mut tags = local.events.clone();
    tags[0].review_needed = true;
    tags[0].harness = "mlflow".into();
    let mut other_skill = tags[0].clone();
    other_skill.skill = "review".into();
    tags.push(other_skill);
    let mut later = tags[0].clone();
    later.timestamp_bucket += 1;
    tags.push(later);
    local.truncated = true;
    let report = merge_host_telemetry(&[local, remote], &tags, 30)?;
    assert_eq!(report.skills["ship"].invocations_total, 2);
    assert_eq!(report.skills["review"].invocations_total, 1);
    assert_eq!(report.skills["ship"].friction_count, 2);
    assert_eq!(report.skills["ship"].health_status, "review_needed");
    assert_eq!(report.stale_hosts, ["worker"]);
    assert_eq!(report.incomplete_hosts, ["local"]);
    Ok(())
}

#[test]
fn telemetry_clamps_future_events_to_host_clock() -> Result<()> {
    let mut host = telemetry_fixture();
    host.events[0].timestamp_bucket = host.collected_at + 60;
    let merged = method::telemetry::merge_host_telemetry(&[host], &[], 30)?;
    assert_eq!(merged.skills["ship"].invocations_7d, 1);
    assert_eq!(merged.skills["ship"].health_status, "active");
    Ok(())
}

#[test]
fn local_snapshot_reads_real_receipts_without_prompt_text() -> Result<()> {
    let f = LaneFixture::new()?;
    std::fs::create_dir_all(f.0.join(".agents/skills/ship"))?;
    std::fs::create_dir_all(f.0.join(".claude"))?;
    std::fs::write(
        f.0.join(".agents/skills/ship/SKILL.md"),
        "---\nname: ship\n---\n",
    )?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let good = serde_json::json!({"timestamp":(now + 60) * 1000,"session_id":"fixture-session","display":"/ship PRIVATE_PROMPT"});
    let malformed = serde_json::json!({"timestamp":now * 1000,"session_id":"invalid/session","display":"/ship"});
    std::fs::write(
        f.0.join(".claude/history.jsonl"),
        format!("{good}\n{malformed}\n"),
    )?;
    let snapshot = method::local_telemetry_snapshot_at(None, Some(&f.0), 30)?;
    assert!(snapshot.truncated);
    assert_eq!(snapshot.events.len(), 1);
    assert_eq!(snapshot.events[0].session_id, "fixture-session");
    let encoded = snapshot.to_json(30)?;
    assert!(!String::from_utf8_lossy(&encoded).contains("PRIVATE_PROMPT"));
    let report = method::telemetry::merge_host_telemetry(
        std::slice::from_ref(&snapshot),
        &snapshot.events,
        30,
    )?;
    assert_eq!(report.skills["ship"].invocations_total, 2);
    assert_eq!(report.skills["ship"].invocations_window, 2);
    assert_eq!(report.skills["ship"].health_status, "active");
    Ok(())
}

#[test]
fn local_snapshot_keeps_old_counts_after_event_cap_and_drops_bad_labels() -> Result<()> {
    use method::telemetry::*;
    let f = LaneFixture::new()?;
    let skills = f.0.join(".agents/skills");
    let claude = f.0.join(".claude");
    std::fs::create_dir_all(&claude)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let mut history = String::new();
    for skill in ["old".to_owned(), "bad-session".to_owned()]
        .into_iter()
        .chain((0..33).map(|i| format!("recent-{i}")))
    {
        let path = skills.join(&skill);
        std::fs::create_dir_all(&path)?;
        std::fs::write(path.join("SKILL.md"), format!("---\nname: {skill}\n---\n"))?;
        let (count, age) = if skill.starts_with("recent") {
            (128, 1)
        } else {
            (1, 40 * 86400)
        };
        for i in 0..count {
            let session = if skill == "bad-session" {
                "malformed/session".into()
            } else {
                format!("fixture-{i}")
            };
            history.push_str(
                &serde_json::json!({
                    "timestamp": (now - age) * 1000,
                    "session_id": session,
                    "display": format!("/{skill}")
                })
                .to_string(),
            );
            history.push('\n');
        }
    }
    std::fs::write(claude.join("history.jsonl"), history)?;
    let snapshot = method::local_telemetry_snapshot_at(None, Some(&f.0), 30)?;
    assert!(snapshot.truncated);
    assert_eq!(snapshot.events.len(), 4096);
    assert!(
        snapshot
            .events
            .iter()
            .all(|event| !event.session_id.contains('/'))
    );
    let snapshot = HostTelemetry::from_json(&snapshot.to_json(30)?)?;
    let merged = merge_host_telemetry(&[snapshot], &[], 30)?;
    assert_eq!(merged.skills["old"].health_status, "dormant");
    assert_eq!(merged.skills["old"].invocations_total, 1);
    assert_eq!(merged.skills["old"].invocations_window, 0);
    assert!(merged.skills["old"].last_utc.is_some());
    Ok(())
}

#[test]
fn ci_etag_cache_hits_expiry_not_modified_and_bounds() -> Result<()> {
    use ci_budget::*;
    let mut cache = EtagCache::default();
    let first = parse_ci_http(b"HTTP/1.1 200 OK\r\nETag: \"v1\"\r\n\r\n{}")?;
    cached_ci_response(&mut cache, 10, |etag| {
        assert!(etag.is_none());
        Ok(first)
    })?;
    let hit = cached_ci_response(&mut cache, 129, |_| anyhow::bail!("must use cache"))?;
    assert_eq!(hit.body, b"{}");
    let unchanged = cached_ci_response(&mut cache, 130, |etag| {
        assert_eq!(etag, Some("\"v1\""));
        parse_ci_http(b"HTTP/1.1 304 Not Modified\r\n\r\n")
    })?;
    assert_eq!(unchanged.body, b"{}");
    assert!(cache.get(129).is_none());
    assert!(cache.get(249).is_some());
    assert!(cache.get(250).is_none());
    assert!(
        EtagCache::default()
            .update(
                CiResponse {
                    status: 304,
                    etag: None,
                    body: vec![]
                },
                1
            )
            .is_err()
    );
    assert!(parse_ci_http(&vec![b' '; MAX_HTTP_BYTES + 1]).is_err());
    assert!(
        cache
            .update(
                CiResponse {
                    status: 200,
                    etag: Some("bad\r\nheader".into()),
                    body: vec![]
                },
                251
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn ci_collection_uses_bounded_github_page_and_preserves_billing_errors() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = LaneFixture::new()?;
    fixture.git(&["init", "--quiet"])?;
    fixture.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/example/project.git",
    ])?;
    let repository = serde_json::json!({
        "id": 42,
        "full_name": "example/project",
        "private": true,
        "owner": {"login": "example", "type": "Organization"},
        "url": "https://api.github.com/repos/example/project",
        "pulls_url": "https://api.github.com/repos/example/project/pulls{/number}",
        "issues_url": "https://api.github.com/repos/example/project/issues{/number}",
    });
    let runs: Vec<_> = (0..50).map(|i| serde_json::json!({
        "id": i,
        "run_number": i,
        "name": "Build and test",
        "event": "pull_request",
        "status": "completed",
        "conclusion": "success",
        "head_branch": "main",
        "created_at": format!("2026-01-01T00:00:{i:02}Z"),
        "run_started_at": format!("2026-01-01T00:00:{i:02}Z"),
        "updated_at": format!("2026-01-01T00:02:{i:02}Z"),
        "jobs_url": format!("https://api.github.com/repos/example/project/actions/runs/{i}/jobs"),
        "logs_url": format!("https://api.github.com/repos/example/project/actions/runs/{i}/logs"),
        "head_commit": {
            "id": "aab31de49cad",
            "message": format!("Document build changes\n\n{}", "Describe changes and verification for the integration build.\n".repeat(180)),
            "author": {"name": "Example Contributor"},
            "committer": {"name": "Example Contributor"}
        },
        "repository": repository,
        "head_repository": repository,
    })).collect();
    let make_response = |count| {
        let body = serde_json::json!({"total_count": 50, "workflow_runs": &runs[..count]});
        format!("HTTP/1.1 200 OK\r\nETag: \"runs-v1\"\r\n\r\n{body}")
    };
    assert!(ci_budget::parse_ci_http(make_response(50).as_bytes()).is_err());
    let page = make_response(15);
    assert!(page.len() < ci_budget::MAX_HTTP_BYTES / 2);
    std::fs::write(fixture.0.join("response"), page)?;
    let curl = fixture.0.join("curl");
    std::fs::write(
        &curl,
        r#"#!/bin/sh
set -eu
cat >/dev/null
case "$*" in
    *"/actions/runs?per_page=15") test ! -e "$KEEL_CI_FIXTURE/runs-requested"
        touch "$KEEL_CI_FIXTURE/runs-requested"
        cat "$KEEL_CI_FIXTURE/response" ;;
    *"/settings/billing/actions") test ! -e "$KEEL_CI_FIXTURE/billing-requested"
        touch "$KEEL_CI_FIXTURE/billing-requested"
        printf 'HTTP/1.1 403 Forbidden\r\n\r\n{}' ;;
    *) exit 1 ;;
esac
"#,
    )?;
    std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o700))?;
    let gh = fixture.0.join("gh");
    std::fs::write(&gh, "#!/bin/sh\nexit 1\n")?;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700))?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "ci_collection_child_probe", "--nocapture"])
        .env("PATH", format!("{}:/usr/bin:/bin", fixture.0.display()))
        .env("KEEL_CI_FIXTURE", &fixture.0)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn ci_collection_child_probe() -> Result<()> {
    let Ok(repo) = std::env::var("KEEL_CI_FIXTURE") else {
        return Ok(());
    };
    let fleet = serde_json::from_value(serde_json::json!({
        "schema_version": "2",
        "rung": 1,
        "hosts": {},
        "factories": [{"id": "fixture", "label": "fixture", "repos": [repo]}],
    }))?;
    let denied = ci_budget::collect(Some(&fleet));
    assert_eq!(denied.probe_source, "runs_only_no_billing_scope");
    assert_eq!(denied.recent_runs.len(), 15);
    let unavailable =
        ci_budget::collect_with_billing_token(Some(&fleet), Some("env:AWS_SECRET_ACCESS_KEY"));
    assert_eq!(unavailable.probe_source, "billing_credential_unavailable");
    assert_eq!(unavailable.recent_runs.len(), 15);
    assert_eq!(unavailable.estimated_minutes, Some(30));
    Ok(())
}

#[test]
fn ci_reports_sanitize_secrets_and_retain_fifty_runs() -> Result<()> {
    let marker = ["gh", "p_", "fixturecredential"].concat();
    let runs: Vec<_> = (0..75).map(|i| serde_json::json!({"name":marker,"conclusion":"failure","head_branch":"main","created_at":format!("2026-01-01T00:00:{:02}Z",i % 60)})).collect();
    let body = serde_json::to_vec(&serde_json::json!({"workflow_runs":runs}))?;
    let forbidden = ci_budget::parse_ci_http(b"HTTP/1.1 403 Forbidden\r\n\r\n{}")?;
    let report = ci_budget::report_from_responses(
        &schema::CiBudget::default(),
        forbidden.status,
        &forbidden.body,
        &[("org/repo", &body)],
    )?;
    assert_eq!(report.recent_runs.len(), 50);
    assert!(!serde_json::to_string(&report)?.contains(&marker));
    let error = ci_budget::read_billing_token(&marker)
        .err()
        .context("invalid reference")?;
    assert!(!error.to_string().contains(&marker));
    assert!(
        ci_budget::report_from_responses(
            &schema::CiBudget::default(),
            200,
            &vec![b' '; ci_budget::MAX_HTTP_BYTES + 1],
            &[]
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn billing_token_child_probe() -> Result<()> {
    if std::env::var_os("KEEL_FIXTURE_CHILD").is_none() {
        return Ok(());
    }
    assert!(ci_budget::read_billing_token("env:AWS_SECRET_ACCESS_KEY").is_err());
    let token = ci_budget::read_billing_token("env:KEEL_FIXTURE_BILLING")?;
    assert_eq!(serde_json::to_string(&token)?, "\"[redacted]\"");
    assert_eq!(format!("{token:?}"), "BillingToken([redacted])");
    Ok(())
}

#[test]
fn billing_environment_token_stays_opaque() -> Result<()> {
    let marker = ["gh", "p_", "fixturecredential"].concat();
    let output = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "billing_token_child_probe", "--nocapture"])
        .env("KEEL_FIXTURE_CHILD", "1")
        .env("AWS_SECRET_ACCESS_KEY", "unrelated-fixture-credential")
        .env("KEEL_FIXTURE_BILLING", &marker)
        .output()?;
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains(&marker));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(&marker));
    Ok(())
}

#[test]
fn bounded_catalog_and_ten_host_merge_budget() -> Result<()> {
    use method::telemetry::*;
    let f = LaneFixture::new()?;
    let entities = (0..100)
        .map(|_| catalog::resolve_entity(&f.0, &[]))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(catalog::audit_catalog(&entities).total, 100);
    let mut hosts = Vec::new();
    for h in 0..10 {
        let mut host = telemetry_fixture();
        host.host = format!("host-{h}");
        host.events = (0..4096)
            .map(|i| TelemetryEvent {
                session_id: format!("session-{h}-{i}"),
                skill: "ship".into(),
                timestamp_bucket: host.collected_at - i,
                harness: "codex".into(),
                friction: 0,
                review_needed: false,
            })
            .collect();
        assert!(host.to_json(30)?.len() <= MAX_HOST_BYTES);
        hosts.push(host);
    }
    let merged = merge_host_telemetry(&hosts, &[], 30)?;
    assert_eq!(merged.skills["ship"].invocations_total, 40960);
    Ok(())
}

#[test]
fn ci_transport_child_probe() -> Result<()> {
    if std::env::var_os("KEEL_FIXTURE_TRANSPORT").is_none() {
        return Ok(());
    }
    let token = ci_budget::read_billing_token("env:KEEL_FIXTURE_BILLING")?;
    let result = ci_budget::fetch_ci_response(
        "/users/example/settings/billing/actions",
        Some(&token),
        Some("\"cached\""),
    );
    if std::env::var_os("KEEL_FIXTURE_ECHO").is_some() {
        assert_eq!(
            result.err().context("reject echo")?.to_string(),
            "CI response contains credential material"
        );
    } else {
        let response = result?;
        assert_eq!(response.status, 403);
        assert_eq!(response.etag.as_deref(), Some("\"v1\""));
    }
    Ok(())
}

#[test]
fn ci_transport_sends_token_only_on_stdin_and_rejects_echo() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let f = LaneFixture::new()?;
    let curl = f.0.join("curl");
    std::fs::write(
        &curl,
        r#"#!/bin/sh
set -eu
case "$*" in *"$KEEL_FIXTURE_BILLING"*) exit 1;; esac
config=$(cat)
case "$config" in *"Authorization: Bearer $KEEL_FIXTURE_BILLING"*) ;; *) exit 2;; esac
printf 'HTTP/1.1 403 Forbidden\r\nETag: "v1"\r\n\r\n'
if [ -n "${KEEL_FIXTURE_ECHO:-}" ]; then printf '%s' "$KEEL_FIXTURE_BILLING"; else printf '{}'; fi
"#,
    )?;
    std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o700))?;
    for echo in [false, true] {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command
            .args(["--exact", "ci_transport_child_probe", "--nocapture"])
            .env("PATH", format!("{}:/usr/bin:/bin", f.0.display()))
            .env("KEEL_FIXTURE_TRANSPORT", "1")
            .env("KEEL_FIXTURE_BILLING", "opaque-fixture-credential");
        if echo {
            command.env("KEEL_FIXTURE_ECHO", "1");
        }
        let output = command.output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("opaque-fixture-credential"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("opaque-fixture-credential"));
    }
    Ok(())
}
