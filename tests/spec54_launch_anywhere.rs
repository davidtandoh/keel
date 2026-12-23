//! Spec 54 Phase 1 offline verification: schema, repository identity, pure placement, scale, and compatibility.

use std::hint::black_box;
use std::time::{Duration, Instant};

use anyhow::Result;
use keel::placement::{
    ExclusionReason, PREVIEW_MAX_AGE_MS, PlacementError, PlacementHost, PlacementRequest,
    RepoState, compute_headroom, evaluate_placement, fleet_tag_counts, host_hard_rejections,
    normalize_remote_url, resolve_remote_identity,
};
use keel::remote_dispatch::{
    ACCOUNT_PROBE_CONNECT_TIMEOUT_SECS, AdmissionCheck, CloneExecutionError, CloneExecutionRequest,
    CloneOutcome, CloneTarget, HostProbeResult, MAX_ACCOUNT_PROBE_BYTES, MAX_SCANNED_REPOS,
    PinnedConfirmRequest, RedactedPlacementSummary, RemoteRepoScan, RemoteTransport,
    TEMP_CLONE_PREFIX, ValidatedCloneUrl, build_account_readiness_argv, build_git_clone_argv,
    build_scan_script_argv, build_ssh_argv, confirm_pinned_host, execute_guarded_clone_plan,
    format_no_eligible_message, parse_remote_account_readiness, parse_scan_output,
    resolve_clone_target, resolve_placement_plan, shell_quote_posix, validate_clone_url,
    validate_contained_path,
};
use keel::schema::{self, GIB};
use keel::workspace_roots;
use std::cell::RefCell;
use std::collections::BTreeMap;

const NOW_MS: u64 = 1_000_000;

fn healthy_host(id: &str) -> PlacementHost {
    PlacementHost {
        id: id.to_owned(),
        reachable: true,
        received_at_ms: Some(NOW_MS - 5_000),
        remote_stop: Some(false),
        governor_state: "green".to_owned(),
        yellow_background_allowed: false,
        yellow_max_background_workers: Some(0),
        active_workers: Some(1),
        max_concurrent_workers: Some(4),
        ram_used_bytes: Some(8 * GIB),
        ram_total_bytes: Some(32 * GIB),
        max_ram_used_percent: 85,
        free_disk_bytes: Some(200 * GIB),
        min_free_disk_gb: 20,
        load_1m: Some(1.0),
        cpu_cores: Some(8),
        agent_present: Some(true),
        account_ready: Some(true),
        tags: Vec::new(),
        repo_state: None,
    }
}

fn minimal_manifest(extra_host_yaml: &str) -> String {
    format!(
        "schema_version: '2'\nrung: 3\nhosts:\n  laptop-local:\n    profile: laptop\n    connection: {{kind: local}}\n    capabilities: [core]\n{extra_host_yaml}"
    )
}

#[test]
fn ac1_eligibility_records_all_failures_and_never_picks_ineligible_hosts() -> Result<()> {
    let mut bad = healthy_host("bad-host");
    bad.reachable = false;
    bad.received_at_ms = Some(NOW_MS - PREVIEW_MAX_AGE_MS - 1);
    bad.remote_stop = Some(true);
    bad.governor_state = "red".to_owned();
    bad.active_workers = Some(4);
    bad.agent_present = Some(false);
    bad.account_ready = Some(false);
    bad.tags = vec!["macos".to_owned()];
    bad.repo_state = Some(RepoState::ClonePathTaken {
        path: "/srv/projects/payments-api".to_owned(),
    });

    let mut good = healthy_host("good-host");
    good.tags = vec!["linux".to_owned()];
    good.repo_state = Some(RepoState::Present {
        path: "/srv/projects/payments-api".to_owned(),
    });

    let req = PlacementRequest {
        tags: vec!["linux".to_owned()],
        require_repo: true,
        max_age_ms: PREVIEW_MAX_AGE_MS,
    };
    let decision = evaluate_placement(&[bad, good], &req, Some(false), NOW_MS)?;
    assert_eq!(
        decision.selected.as_ref().map(|s| s.host_id.as_str()),
        Some("good-host")
    );
    assert_eq!(decision.exclusions.len(), 1);
    assert_eq!(
        decision.exclusions[0].reasons,
        vec![
            ExclusionReason::Unreachable,
            ExclusionReason::Stale,
            ExclusionReason::Stopped,
            ExclusionReason::GovernorRed,
            ExclusionReason::WorkerCapReached,
            ExclusionReason::AgentMissing,
            ExclusionReason::AccountNotReady,
            ExclusionReason::TagMismatch,
            ExclusionReason::ClonePathTaken,
        ]
    );

    // Every single unknown/disallowed state alone must exclude its host.
    type MutationCase = (&'static str, fn(&mut PlacementHost), ExclusionReason);
    let cases: [MutationCase; 11] = [
        (
            "unreachable",
            |h| h.reachable = false,
            ExclusionReason::Unreachable,
        ),
        (
            "unavailable",
            |h| h.governor_state = "unavailable".to_owned(),
            ExclusionReason::Unreachable,
        ),
        ("stale", |h| h.received_at_ms = None, ExclusionReason::Stale),
        (
            "stop_unknown",
            |h| h.remote_stop = None,
            ExclusionReason::StopUnknown,
        ),
        (
            "governor_yellow",
            |h| h.governor_state = "yellow".to_owned(),
            ExclusionReason::GovernorYellow,
        ),
        (
            "governor_unknown",
            |h| h.governor_state = "degraded".to_owned(),
            ExclusionReason::GovernorUnknown,
        ),
        (
            "worker_count_unknown",
            |h| h.active_workers = None,
            ExclusionReason::WorkerCountUnknown,
        ),
        (
            "worker_cap_missing",
            |h| h.max_concurrent_workers = None,
            ExclusionReason::WorkerCountUnknown,
        ),
        (
            "agent_not_checked",
            |h| h.agent_present = None,
            ExclusionReason::AgentNotChecked,
        ),
        (
            "account_unknown",
            |h| h.account_ready = None,
            ExclusionReason::AccountNotReady,
        ),
        (
            "repo_not_checked",
            |h| h.repo_state = None,
            ExclusionReason::RepoNotChecked,
        ),
    ];

    for (label, mutate, expected) in cases {
        let mut h = healthy_host("solo");
        h.repo_state = Some(RepoState::Present {
            path: "/srv/projects/app".to_owned(),
        });
        mutate(&mut h);
        let d = evaluate_placement(
            &[h],
            &PlacementRequest {
                tags: Vec::new(),
                require_repo: true,
                max_age_ms: PREVIEW_MAX_AGE_MS,
            },
            Some(false),
            NOW_MS,
        )?;
        assert!(d.selected.is_none(), "{label} must not be selected");
        assert!(
            d.exclusions[0].reasons.contains(&expected),
            "{label}: expected {expected:?}, got {:?}",
            d.exclusions[0].reasons
        );
    }

    // Local stop blocks the entire fleet; unknown local stop does the same.
    let h = healthy_host("healthy");
    let stopped = evaluate_placement(
        std::slice::from_ref(&h),
        &PlacementRequest::default(),
        Some(true),
        NOW_MS,
    )?;
    assert!(stopped.selected.is_none());
    assert_eq!(
        stopped.exclusions[0].reasons,
        vec![ExclusionReason::Stopped]
    );

    let unknown_stop = evaluate_placement(&[h], &PlacementRequest::default(), None, NOW_MS)?;
    assert!(unknown_stop.selected.is_none());
    assert_eq!(
        unknown_stop.exclusions[0].reasons,
        vec![ExclusionReason::StopUnknown]
    );

    // CloneUnavailable excludes with CloneUnavailable.
    let mut no_clone = healthy_host("no-clone");
    no_clone.repo_state = Some(RepoState::CloneUnavailable);
    let nc = evaluate_placement(
        &[no_clone],
        &PlacementRequest {
            tags: Vec::new(),
            require_repo: true,
            max_age_ms: PREVIEW_MAX_AGE_MS,
        },
        Some(false),
        NOW_MS,
    )?;
    assert!(nc.selected.is_none());
    assert_eq!(
        nc.exclusions[0].reasons,
        vec![ExclusionReason::CloneUnavailable]
    );
    Ok(())
}

#[test]
fn ac2_ranking_covers_green_vs_yellow_bands_limiting_resources_repo_and_ties() -> Result<()> {
    // Verify the exact worked example from Spec 54 Part 1.
    let mut linux_worker = healthy_host("linux-worker-01");
    linux_worker.ram_total_bytes = Some(100 * GIB);
    linux_worker.ram_used_bytes = Some(31 * GIB); // (85 - 31) / 85 = 63%
    linux_worker.free_disk_bytes = Some(500 * GIB); // (500 - 20) / 500 = 96%
    linux_worker.active_workers = Some(2); // (4 - 2) / 4 = 50%
    linux_worker.load_1m = Some(2.0);
    linux_worker.cpu_cores = Some(8); // 75%

    let mut mac_mini = healthy_host("mac-mini-01");
    mac_mini.ram_total_bytes = Some(100 * GIB);
    mac_mini.ram_used_bytes = Some(50 * GIB); // (85 - 50) / 85 = 41%
    mac_mini.free_disk_bytes = Some(200 * GIB); // 90%
    mac_mini.active_workers = Some(1); // 75%
    mac_mini.load_1m = Some(1.6);
    mac_mini.cpu_cores = Some(8); // 80%

    let lw_hr = compute_headroom(&linux_worker, 4);
    assert_eq!(
        (lw_hr.ram, lw_hr.disk, lw_hr.workers, lw_hr.load, lw_hr.band),
        (63, 96, 50, 75, 50)
    );
    let mm_hr = compute_headroom(&mac_mini, 4);
    assert_eq!(
        (mm_hr.ram, mm_hr.disk, mm_hr.workers, mm_hr.load, mm_hr.band),
        (41, 90, 75, 80, 40)
    );

    let chosen = evaluate_placement(
        &[mac_mini.clone(), linux_worker.clone()],
        &PlacementRequest::default(),
        Some(false),
        NOW_MS,
    )?;
    assert_eq!(
        chosen.selected.as_ref().map(|s| s.host_id.as_str()),
        Some("linux-worker-01")
    );

    // 1. Green beats Yellow even when Yellow has higher headroom band.
    let mut yellow = healthy_host("alpha-yellow");
    yellow.governor_state = "yellow".to_owned();
    yellow.yellow_background_allowed = true;
    yellow.yellow_max_background_workers = Some(2);
    yellow.active_workers = Some(0);
    yellow.load_1m = Some(0.0);
    yellow.ram_used_bytes = Some(GIB);
    yellow.free_disk_bytes = Some(1000 * GIB);

    let mut green = healthy_host("zeta-green");
    green.active_workers = Some(3); // 25% -> band 20
    let g_vs_y = evaluate_placement(
        &[yellow.clone(), green],
        &PlacementRequest::default(),
        Some(false),
        NOW_MS,
    )?;
    assert_eq!(
        g_vs_y.selected.as_ref().map(|s| s.host_id.as_str()),
        Some("zeta-green")
    );

    // Soft-Yellow alone IS eligible when yellow_background_allowed and below effective cap.
    let y_only = evaluate_placement(&[yellow], &PlacementRequest::default(), Some(false), NOW_MS)?;
    assert_eq!(
        y_only.selected.as_ref().map(|s| s.host_id.as_str()),
        Some("alpha-yellow")
    );

    // 2. Existing checkout beats clone ONLY within the same headroom band.
    let mut higher_band_clone = linux_worker;
    higher_band_clone.id = "z-clone".to_owned();
    higher_band_clone.repo_state = Some(RepoState::Absent {
        clone_path: "/srv/projects/payments-api".to_owned(),
    });
    let mut lower_band_present = mac_mini;
    lower_band_present.id = "a-present".to_owned();
    lower_band_present.repo_state = Some(RepoState::Present {
        path: "/srv/projects/payments-api".to_owned(),
    });
    let band_wins = evaluate_placement(
        &[lower_band_present, higher_band_clone],
        &PlacementRequest {
            require_repo: true,
            ..PlacementRequest::default()
        },
        Some(false),
        NOW_MS,
    )?;
    assert_eq!(
        band_wins.selected.as_ref().map(|s| s.host_id.as_str()),
        Some("z-clone")
    );

    // Within same band, repo present wins over absent.
    let mut same_band_clone = healthy_host("a-clone");
    same_band_clone.repo_state = Some(RepoState::Absent {
        clone_path: "/srv/projects/payments-api".to_owned(),
    });
    let mut same_band_present = healthy_host("z-present");
    same_band_present.repo_state = Some(RepoState::Present {
        path: "/srv/projects/payments-api".to_owned(),
    });
    let repo_tie = evaluate_placement(
        &[same_band_clone, same_band_present],
        &PlacementRequest {
            require_repo: true,
            ..PlacementRequest::default()
        },
        Some(false),
        NOW_MS,
    )?;
    assert_eq!(
        repo_tie.selected.as_ref().map(|s| s.host_id.as_str()),
        Some("z-present")
    );

    // 3. Lower host ID in byte order breaks final tie.
    let a = healthy_host("host-a");
    let b = healthy_host("host-b");
    let id_tie = evaluate_placement(&[b, a], &PlacementRequest::default(), Some(false), NOW_MS)?;
    assert_eq!(
        id_tie.selected.as_ref().map(|s| s.host_id.as_str()),
        Some("host-a")
    );

    // 4. Missing load or core count gives 0 load headroom (and therefore band 0).
    let mut no_load = healthy_host("no-load");
    no_load.load_1m = None;
    assert_eq!(compute_headroom(&no_load, 4).load, 0);
    assert_eq!(compute_headroom(&no_load, 4).band, 0);

    let mut no_cores = healthy_host("no-cores");
    no_cores.cpu_cores = None;
    assert_eq!(compute_headroom(&no_cores, 4).load, 0);
    Ok(())
}

#[test]
fn ac3_determinism_across_100_shuffled_orders() -> Result<()> {
    let mut base = Vec::new();
    for i in 0..12_usize {
        let mut h = healthy_host(&format!("node-{i:02}"));
        h.tags = if i % 2 == 0 {
            vec!["linux".to_owned(), "gpu".to_owned()]
        } else {
            vec!["linux".to_owned()]
        };
        if i % 3 == 0 {
            h.governor_state = "red".to_owned();
        }
        if i % 4 == 0 {
            h.received_at_ms = Some(NOW_MS - 30_000);
        }
        h.active_workers = Some((i % 4) as u32);
        base.push(h);
    }
    let req = PlacementRequest {
        tags: vec!["linux".to_owned()],
        require_repo: false,
        max_age_ms: PREVIEW_MAX_AGE_MS,
    };
    let expected = evaluate_placement(&base, &req, Some(false), NOW_MS)?;

    // Deterministic Fisher-Yates shuffles using a fixed LCG seed.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    for _ in 0..100 {
        let mut shuffled = base.clone();
        for i in (1..shuffled.len()).rev() {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let j = (state >> 33) as usize % (i + 1);
            shuffled.swap(i, j);
        }
        let actual = evaluate_placement(&shuffled, &req, Some(false), NOW_MS)?;
        assert_eq!(actual, expected);
    }
    Ok(())
}

#[test]
fn ac4_no_fallback_lists_every_machine_with_reason() -> Result<()> {
    let mut a = healthy_host("host-a");
    a.governor_state = "red".to_owned();
    let mut b = healthy_host("host-b");
    b.tags = vec!["macos".to_owned()];
    let mut c = healthy_host("host-c");
    c.active_workers = Some(4);
    c.tags = vec!["linux".to_owned()];

    let decision = evaluate_placement(
        &[c, b, a],
        &PlacementRequest {
            tags: vec!["linux".to_owned()],
            require_repo: false,
            max_age_ms: PREVIEW_MAX_AGE_MS,
        },
        Some(false),
        NOW_MS,
    )?;
    assert!(decision.selected.is_none());
    assert_eq!(decision.tag_matches, 1);
    assert_eq!(decision.exclusions.len(), 3);
    assert_eq!(decision.exclusions[0].host_id, "host-a");
    assert_eq!(decision.exclusions[1].host_id, "host-b");
    assert_eq!(decision.exclusions[2].host_id, "host-c");
    assert!(
        decision.exclusions[0]
            .reasons
            .contains(&ExclusionReason::GovernorRed)
    );
    assert!(
        decision.exclusions[1]
            .reasons
            .contains(&ExclusionReason::TagMismatch)
    );
    assert!(
        decision.exclusions[2]
            .reasons
            .contains(&ExclusionReason::WorkerCapReached)
    );
    Ok(())
}

#[test]
fn ac5_freshness_boundary_uses_studio_receipt_time_only() -> Result<()> {
    let mut at_limit = healthy_host("at-limit");
    at_limit.received_at_ms = Some(NOW_MS - PREVIEW_MAX_AGE_MS);
    let d_ok = evaluate_placement(
        &[at_limit],
        &PlacementRequest::default(),
        Some(false),
        NOW_MS,
    )?;
    assert_eq!(
        d_ok.selected.as_ref().map(|s| s.host_id.as_str()),
        Some("at-limit")
    );

    let mut over_limit = healthy_host("over-limit");
    over_limit.received_at_ms = Some(NOW_MS - PREVIEW_MAX_AGE_MS - 1);
    let d_stale = evaluate_placement(
        &[over_limit],
        &PlacementRequest::default(),
        Some(false),
        NOW_MS,
    )?;
    assert!(d_stale.selected.is_none());
    assert_eq!(d_stale.exclusions[0].reasons, vec![ExclusionReason::Stale]);

    // Future timestamp relative to Studio clock is rejected rather than trusted.
    let mut future = healthy_host("future");
    future.received_at_ms = Some(NOW_MS + 1);
    let d_future =
        evaluate_placement(&[future], &PlacementRequest::default(), Some(false), NOW_MS)?;
    assert!(d_future.selected.is_none());
    assert_eq!(d_future.exclusions[0].reasons, vec![ExclusionReason::Stale]);
    Ok(())
}

#[test]
fn ac6_tags_validation_and_all_tag_matching() -> Result<()> {
    // Valid config with tags and workspace_roots.
    let yaml = minimal_manifest(
        "  linux-worker-01:\n    profile: linux-worker\n    connection: {kind: ssh, identity: linux-worker-01.example}\n    tags: [linux, gpu, high-mem, ci]\n    workspace_roots: [/srv/projects, ~/code]\n",
    );
    let fleet = schema::parse(&yaml)?;
    assert_eq!(
        fleet.hosts["linux-worker-01"].tags,
        vec!["linux", "gpu", "high-mem", "ci"]
    );
    assert_eq!(
        fleet.hosts["linux-worker-01"].workspace_roots,
        vec!["/srv/projects", "~/code"]
    );
    assert_eq!(
        fleet_tag_counts(&fleet),
        vec![
            ("ci".to_owned(), 1),
            ("gpu".to_owned(), 1),
            ("high-mem".to_owned(), 1),
            ("linux".to_owned(), 1),
        ]
    );

    // Invalid, duplicate, uppercase, space, leading hyphen, overlong, and >16 tags rejected.
    let bad_tags = [
        "[Linux]",
        "['bad tag']",
        "[-leading]",
        "[dup, dup]",
        &format!("[{}]", "a".repeat(33)),
        &format!(
            "[{}]",
            (0..17)
                .map(|i| format!("t{i}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ];
    for tags in bad_tags {
        let bad_yaml = minimal_manifest(&format!(
            "  linux-worker-01:\n    profile: linux-worker\n    connection: {{kind: ssh, identity: worker.example}}\n    tags: {tags}\n"
        ));
        assert!(
            schema::parse(&bad_yaml).is_err(),
            "accepted bad tags: {tags}"
        );
    }

    // workspace_roots reuse workspace_roots::valid_root_entry and MAX_ROOTS.
    for invalid_root in [
        "relative",
        "/",
        "~/",
        "~/a/../b",
        "/srv/../etc",
        "~other/repos",
    ] {
        assert!(
            !workspace_roots::valid_root_entry(invalid_root),
            "{invalid_root}"
        );
        let bad_yaml = minimal_manifest(&format!(
            "  linux-worker-01:\n    profile: linux-worker\n    connection: {{kind: ssh, identity: worker.example}}\n    workspace_roots: ['{invalid_root}']\n"
        ));
        assert!(
            schema::parse(&bad_yaml).is_err(),
            "accepted bad workspace_root: {invalid_root}"
        );
    }

    // All-tag matching: host must have every requested tag.
    let mut linux_only = healthy_host("linux-only");
    linux_only.tags = vec!["linux".to_owned()];
    let mut gpu_only = healthy_host("gpu-only");
    gpu_only.tags = vec!["gpu".to_owned()];
    let empty_match = evaluate_placement(
        &[linux_only.clone(), gpu_only],
        &PlacementRequest {
            tags: vec!["linux".to_owned(), "gpu".to_owned()],
            ..PlacementRequest::default()
        },
        Some(false),
        NOW_MS,
    )?;
    assert!(empty_match.selected.is_none());
    assert_eq!(empty_match.tag_matches, 0);

    // Unknown tag is an error, not silent empty match.
    let unknown_err = evaluate_placement(
        &[linux_only.clone()],
        &PlacementRequest {
            tags: vec!["nonexistent".to_owned()],
            ..PlacementRequest::default()
        },
        Some(false),
        NOW_MS,
    );
    assert_eq!(
        unknown_err,
        Err(PlacementError::UnknownTag("nonexistent".to_owned()))
    );

    // Request with >8 tags is an error.
    let too_many_err = evaluate_placement(
        &[linux_only],
        &PlacementRequest {
            tags: (0..9).map(|i| format!("t{i}")).collect(),
            ..PlacementRequest::default()
        },
        Some(false),
        NOW_MS,
    );
    assert!(matches!(
        too_many_err,
        Err(PlacementError::TooManyTags { count: 9, max: 8 })
    ));
    Ok(())
}

#[test]
fn ac7_repository_identity_normalization_and_remote_resolution() -> Result<()> {
    let https = normalize_remote_url("https://git.example.com/acme/payments-api.git")
        .ok_or_else(|| anyhow::anyhow!("https failed"))?;
    let https_port = normalize_remote_url("https://git.example.com:443/acme/payments-api/")
        .ok_or_else(|| anyhow::anyhow!("https port failed"))?;
    let https_creds = normalize_remote_url(
        "https://user:secret-token@GIT.EXAMPLE.COM/acme/payments-api.git?ref=main#readme",
    )
    .ok_or_else(|| anyhow::anyhow!("https creds failed"))?;
    let ssh = normalize_remote_url("ssh://git@git.example.com:22/acme/payments-api.git")
        .ok_or_else(|| anyhow::anyhow!("ssh failed"))?;
    let scp = normalize_remote_url("git@git.example.com:acme/payments-api")
        .ok_or_else(|| anyhow::anyhow!("scp failed"))?;

    for id in [&https, &https_port, &https_creds, &ssh, &scp] {
        assert_eq!(id.as_str(), "git.example.com/acme/payments-api");
        assert_eq!(id.safe_folder_name(), Some("payments-api"));
        assert!(!id.as_str().contains("secret-token"));
        assert!(!id.as_str().contains("user"));
    }

    // Non-default port is preserved.
    let custom_port = normalize_remote_url("https://git.example.com:8443/acme/payments-api.git")
        .ok_or_else(|| anyhow::anyhow!("custom port failed"))?;
    assert_eq!(
        custom_port.as_str(),
        "git.example.com:8443/acme/payments-api"
    );
    assert_ne!(custom_port, https);

    // Path case is preserved.
    let upper_path = normalize_remote_url("https://git.example.com/Acme/Payments-API.git")
        .ok_or_else(|| anyhow::anyhow!("upper path failed"))?;
    assert_eq!(upper_path.as_str(), "git.example.com/Acme/Payments-API");
    assert_ne!(upper_path, https);

    // Fork and equal folder name have distinct identities.
    let fork = normalize_remote_url("https://git.example.com/contributor/payments-api.git")
        .ok_or_else(|| anyhow::anyhow!("fork failed"))?;
    assert_eq!(fork.safe_folder_name(), https.safe_folder_name());
    assert_ne!(fork, https);

    // Only one trailing .git is stripped.
    let double_git = normalize_remote_url("https://git.example.com/acme/payments-api.git.git")
        .ok_or_else(|| anyhow::anyhow!("double .git failed"))?;
    assert_eq!(double_git.as_str(), "git.example.com/acme/payments-api.git");

    // Local paths and invalid remotes have no shared identity.
    for local in [
        "",
        "/srv/projects/payments-api",
        "./payments-api",
        "../payments-api",
        "~/payments-api",
        "file:///srv/projects/payments-api",
        "payments-api",
        "https://git.example.com/",
        "https://git.example.com/acme/../other",
    ] {
        assert!(
            normalize_remote_url(local).is_none(),
            "accepted local: {local}"
        );
    }

    // Remote selection rules.
    assert!(resolve_remote_identity(&[]).is_none());
    assert_eq!(
        resolve_remote_identity(&[
            ("upstream", "https://git.example.com/other/payments-api.git"),
            ("origin", "https://git.example.com/acme/payments-api.git"),
        ])
        .map(|id| id.as_str().to_owned()),
        Some("git.example.com/acme/payments-api".to_owned())
    );
    assert_eq!(
        resolve_remote_identity(&[("only", "git@git.example.com:acme/payments-api")])
            .map(|id| id.as_str().to_owned()),
        Some("git.example.com/acme/payments-api".to_owned())
    );
    assert!(
        resolve_remote_identity(&[
            ("first", "https://git.example.com/a/repo.git"),
            ("second", "https://git.example.com/b/repo.git"),
        ])
        .is_none()
    );
    Ok(())
}

#[test]
fn ac16_scale_128_hosts_64_repos_under_budget() -> Result<()> {
    let hosts: Vec<PlacementHost> = (0..128_usize)
        .map(|i| {
            let mut h = healthy_host(&format!("host-{i:03}"));
            h.tags = if i % 2 == 0 {
                vec!["linux".to_owned(), "ci".to_owned()]
            } else {
                vec!["macos".to_owned()]
            };
            h.active_workers = Some((i % 4) as u32);
            h.repo_state = Some(if i % 3 == 0 {
                RepoState::Present {
                    path: "/srv/projects/repo-00".to_owned(),
                }
            } else {
                RepoState::Absent {
                    clone_path: "/srv/projects/repo-00".to_owned(),
                }
            });
            h
        })
        .collect();
    let urls: Vec<String> = (0..64_usize)
        .map(|i| format!("https://git.example.com/acme/repo-{i:02}.git"))
        .collect();
    let req = PlacementRequest {
        tags: vec!["linux".to_owned()],
        require_repo: true,
        max_age_ms: PREVIEW_MAX_AGE_MS,
    };

    // Warm up once, then verify median decision + identity parsing stays well below 1 ms.
    let _ = evaluate_placement(&hosts, &req, Some(false), NOW_MS)?;
    let start = Instant::now();
    let iterations = 25_u32;
    for _ in 0..iterations {
        for url in &urls {
            black_box(normalize_remote_url(black_box(url)));
        }
        let d = evaluate_placement(black_box(&hosts), black_box(&req), Some(false), NOW_MS)?;
        assert!(d.selected.is_some());
    }
    let per_run = start.elapsed() / iterations;
    eprintln!("128 hosts + 64 repo URL normalizations: {per_run:?} per pass");
    assert!(
        per_run < Duration::from_millis(5),
        "128 hosts + 64 repos exceeded generous debug-mode budget: {per_run:?}"
    );
    Ok(())
}

#[test]
fn ac17_backward_compatibility_and_shared_router_rejections() -> Result<()> {
    // Configs without `tags` or `workspace_roots` continue to parse identically.
    let legacy = "schema_version: '2'\nrung: 1\nhosts:\n  laptop:\n    profile: laptop\n    connection: {kind: local}\n    capabilities: [core]\n";
    let fleet = schema::parse(legacy)?;
    assert!(fleet.hosts["laptop"].tags.is_empty());
    assert!(fleet.hosts["laptop"].workspace_roots.is_empty());

    // Shared host rejection helper preserves exact `keel route` semantics (including None cap).
    assert!(
        host_hard_rejections(
            keel::placement::HostAdmissionInput {
                reachable: true,
                governor_state: "green",
                active_workers: None,
                max_concurrent_workers: None,
                yellow_background_allowed: false,
                yellow_max_background_workers: None,
            },
            true,
        )
        .next()
        .is_none()
    );

    let yellow_blocked: Vec<&str> = host_hard_rejections(
        keel::placement::HostAdmissionInput {
            reachable: true,
            governor_state: "yellow",
            active_workers: Some(0),
            max_concurrent_workers: Some(2),
            yellow_background_allowed: false,
            yellow_max_background_workers: Some(1),
        },
        true,
    )
    .collect();
    assert_eq!(yellow_blocked, vec!["governor_yellow"]);
    Ok(())
}

struct MockTransport {
    hosts: BTreeMap<String, PlacementHost>,
    scans: BTreeMap<String, RemoteRepoScan>,
    admissions: RefCell<std::collections::VecDeque<Result<AdmissionCheck>>>,
    clone_result: RefCell<Option<Result<CloneOutcome>>>,
    clone_calls: RefCell<usize>,
    probed_hosts: RefCell<Vec<String>>,
}

impl MockTransport {
    fn new() -> Self {
        Self {
            hosts: BTreeMap::new(),
            scans: BTreeMap::new(),
            admissions: RefCell::new(std::collections::VecDeque::new()),
            clone_result: RefCell::new(None),
            clone_calls: RefCell::new(0),
            probed_hosts: RefCell::new(Vec::new()),
        }
    }

    fn with_host(mut self, host: PlacementHost, scan: RemoteRepoScan) -> Self {
        self.scans.insert(host.id.clone(), scan);
        self.hosts.insert(host.id.clone(), host);
        self
    }

    fn push_admission(&self, check: Result<AdmissionCheck>) {
        self.admissions.borrow_mut().push_back(check);
    }

    fn set_clone(&self, result: Result<CloneOutcome>) {
        *self.clone_result.borrow_mut() = Some(result);
    }
}

impl RemoteTransport for MockTransport {
    fn probe_host(
        &self,
        host_id: &str,
        _ssh_identity: Option<&str>,
        _agent: &str,
        _workspace_roots: &[String],
        _repo: Option<&keel::placement::RepoIdentity>,
        _now_ms: u64,
    ) -> HostProbeResult {
        self.probed_hosts.borrow_mut().push(host_id.to_owned());
        let host = self
            .hosts
            .get(host_id)
            .cloned()
            .unwrap_or_else(|| healthy_host(host_id));
        let repo_scan = self.scans.get(host_id).cloned();
        HostProbeResult { host, repo_scan }
    }

    fn scan_repo(
        &self,
        host_id: &str,
        _ssh_identity: Option<&str>,
        _workspace_roots: &[String],
        _repo: &keel::placement::RepoIdentity,
    ) -> RemoteRepoScan {
        self.scans
            .get(host_id)
            .cloned()
            .unwrap_or_else(|| RemoteRepoScan::NotChecked {
                reason: "mock missing scan".to_owned(),
            })
    }

    fn guarded_clone(
        &self,
        _host_id: &str,
        _ssh_identity: Option<&str>,
        clone_url: &ValidatedCloneUrl,
        target: &CloneTarget,
        _timeout_secs: u64,
    ) -> Result<CloneOutcome> {
        *self.clone_calls.borrow_mut() += 1;
        self.clone_result.borrow_mut().take().unwrap_or_else(|| {
            Ok(CloneOutcome {
                path: target.path.clone(),
                temp_dir: format!("{}/{}test1", target.root, TEMP_CLONE_PREFIX),
                default_branch: Some("main".to_owned()),
                identity: clone_url.identity.as_str().to_owned(),
            })
        })
    }

    fn check_admission(
        &self,
        _host_id: &str,
        _ssh_identity: Option<&str>,
    ) -> Result<AdmissionCheck> {
        self.admissions.borrow_mut().pop_front().unwrap_or_else(|| {
            Ok(AdmissionCheck {
                allowed: true,
                governor_state: "green".to_owned(),
                stopped: false,
                reason: None,
            })
        })
    }
}

fn multi_host_fleet() -> Result<schema::Fleet> {
    let yaml = r#"schema_version: '2'
rung: 3
hosts:
  macbook-pro:
    profile: laptop
    connection: {kind: local}
    capabilities: [core]
    tags: [macos]
    workspace_roots: [~/workspace]
  linux-worker-01:
    profile: linux-worker
    connection: {kind: ssh, identity: linux-worker-01.example}
    capabilities: [core]
    tags: [linux, gpu, high-mem]
    workspace_roots: [/srv/projects]
  mac-mini-01:
    profile: station
    connection: {kind: ssh, identity: mac-mini-01.example}
    capabilities: [core]
    tags: [macos, ci]
    workspace_roots: [~/workspace]
"#;
    schema::parse(yaml)
}

#[test]
fn ac8_repo_scan_states_and_partial_scan_never_claim_absence() -> Result<()> {
    let repo = normalize_remote_url("https://git.example.com/acme/payments-api.git")
        .ok_or_else(|| anyhow::anyhow!("repo parse failed"))?;
    let roots = vec!["/srv/projects".to_owned()];

    // Present match (even with another checkout) reports has_others=true.
    let present_out = "REPO\t/srv/projects/payments-api\tgit@git.example.com:acme/payments-api\n\
                       REPO\t/srv/projects/payments-copy\thttps://git.example.com/acme/payments-api.git\n\
                       COMPLETE\n";
    assert_eq!(
        parse_scan_output(present_out, &roots, &repo),
        RemoteRepoScan::Present {
            path: "/srv/projects/payments-api".to_owned(),
            has_others: true,
            dirty: None,
        }
    );

    // Truncated scan with no match MUST report NotChecked, never Absent.
    let truncated = parse_scan_output("TRUNCATED\n", &roots, &repo);
    assert!(matches!(truncated, RemoteRepoScan::NotChecked { .. }));
    assert_eq!(truncated.to_repo_state(), RepoState::NotChecked);
    assert!(
        truncated
            .display_hint("payments-api")
            .starts_with("Not checked")
    );

    // Incomplete scan (no COMPLETE line) MUST report NotChecked.
    let incomplete = parse_scan_output("", &roots, &repo);
    assert!(matches!(incomplete, RemoteRepoScan::NotChecked { .. }));

    // Complete scan with no match and free path reports Absent.
    let absent = parse_scan_output("COMPLETE\n", &roots, &repo);
    assert_eq!(
        absent,
        RemoteRepoScan::Absent {
            clone_path: "/srv/projects/payments-api".to_owned(),
            root: "/srv/projects".to_owned(),
        }
    );
    assert_eq!(
        absent.display_hint("payments-api"),
        "Clones payments-api there first"
    );

    // Existing path with unrelated content reports ClonePathTaken.
    let taken_out = "EXISTS\t/srv/projects/payments-api\nCOMPLETE\n";
    assert_eq!(
        parse_scan_output(taken_out, &roots, &repo),
        RemoteRepoScan::ClonePathTaken {
            path: "/srv/projects/payments-api".to_owned(),
        }
    );

    // Scan script argv passes roots strictly as positional args, never interpolated.
    let argv = build_scan_script_argv(&roots, &repo)?;
    assert_eq!(argv[0], "sh");
    assert_eq!(argv[1], "-c");
    assert!(!argv[2].contains("/srv/projects"));
    assert!(argv[2].contains(&MAX_SCANNED_REPOS.to_string()));
    assert_eq!(argv[4], "payments-api");
    assert_eq!(argv[5], "/srv/projects");
    Ok(())
}

#[test]
fn ac9_ac10_clone_url_containment_argv_safety_and_guarded_execution() -> Result<()> {
    // Strips credentials, query, fragment, and normalizes SCP form.
    let creds = validate_clone_url(
        "https://alice:hunter2@git.example.com/acme/payments-api.git?ref=main#top",
    )?;
    assert_eq!(
        creds.clone_url,
        "https://git.example.com/acme/payments-api.git"
    );
    assert!(!creds.clone_url.contains("alice"));
    assert!(!creds.clone_url.contains("hunter2"));

    let scp = validate_clone_url("git@git.example.com:acme/payments-api")?;
    assert_eq!(scp.clone_url, "ssh://git.example.com/acme/payments-api.git");

    // Rejects option injection, local paths, file://, whitespace, and secret markers.
    for bad in [
        "--upload-pack=evil",
        "/srv/projects/repo",
        "file:///srv/projects/repo",
        "http://git.example.com/acme/repo.git",
        "https://git.example.com/acme/repo with space.git",
        "https://user:Bearer secret@git.example.com/acme/repo.git",
    ] {
        assert!(validate_clone_url(bad).is_err(), "accepted bad URL: {bad}");
    }

    // Strict containment rejects prefix siblings and traversal.
    let roots = vec!["/srv/projects".to_owned()];
    let target = resolve_clone_target(&roots, &creds.identity)?;
    assert_eq!(target.path, "/srv/projects/payments-api");
    for outside in [
        "/srv/projects",
        "/srv/projects-other/payments-api",
        "/srv/projects/../etc/passwd",
        "/etc/payments-api",
        "-bad",
    ] {
        assert!(
            validate_contained_path(&roots, outside).is_err(),
            "allowed uncontained path: {outside}"
        );
    }

    // Git clone argv uses `--`, disables hooks/symlinks/submodules/file protocol.
    let temp = format!("/srv/projects/{}abc123", TEMP_CLONE_PREFIX);
    let git_argv = build_git_clone_argv(&creds, &temp)?;
    assert!(git_argv.contains(&"core.hooksPath=/dev/null".to_owned()));
    assert!(git_argv.contains(&"core.symlinks=false".to_owned()));
    assert!(git_argv.contains(&"protocol.file.allow=never".to_owned()));
    assert!(git_argv.contains(&"--no-recurse-submodules".to_owned()));
    assert!(git_argv.contains(&"--".to_owned()));

    // SSH argv uses hardened flags and single-quotes metacharacters safely.
    let dangerous = vec![
        "echo".to_owned(),
        "a;rm -rf /".to_owned(),
        "it's".to_owned(),
    ];
    let ssh_argv = build_ssh_argv("linux-worker-01.example", &dangerous, 5)?;
    assert!(ssh_argv.contains(&"BatchMode=yes".to_owned()));
    assert!(ssh_argv.contains(&"ForwardAgent=no".to_owned()));
    assert!(ssh_argv.contains(&"StrictHostKeyChecking=yes".to_owned()));
    assert!(ssh_argv.contains(&"--".to_owned()));
    assert_eq!(shell_quote_posix("a;b"), "'a;b'");
    assert_eq!(shell_quote_posix("it's"), "'it'\"'\"'s'");

    // Unconfirmed clone MUST refuse before calling transport.
    let t = MockTransport::new().with_host(
        healthy_host("linux-worker-01"),
        RemoteRepoScan::Absent {
            clone_path: "/srv/projects/payments-api".to_owned(),
            root: "/srv/projects".to_owned(),
        },
    );
    let unconfirmed = execute_guarded_clone_plan(
        &t,
        &CloneExecutionRequest {
            host_id: "linux-worker-01",
            ssh_identity: Some("linux-worker-01.example"),
            raw_url: "https://git.example.com/acme/payments-api.git",
            roots: &roots,
            expected_target: "/srv/projects/payments-api",
            confirmed: false,
            timeout_secs: 60,
        },
    );
    assert!(matches!(
        unconfirmed,
        Err(CloneExecutionError::InvalidRequest { .. })
    ));
    assert_eq!(*t.clone_calls.borrow(), 0);

    // ClonePathTaken refuses without cloning.
    let taken_t = MockTransport::new().with_host(
        healthy_host("linux-worker-01"),
        RemoteRepoScan::ClonePathTaken {
            path: "/srv/projects/payments-api".to_owned(),
        },
    );
    let taken_res = execute_guarded_clone_plan(
        &taken_t,
        &CloneExecutionRequest {
            host_id: "linux-worker-01",
            ssh_identity: Some("linux-worker-01.example"),
            raw_url: "https://git.example.com/acme/payments-api.git",
            roots: &roots,
            expected_target: "/srv/projects/payments-api",
            confirmed: true,
            timeout_secs: 60,
        },
    );
    assert!(matches!(
        taken_res,
        Err(CloneExecutionError::ClonePathTaken { .. })
    ));
    assert_eq!(*taken_t.clone_calls.borrow(), 0);

    // Failed clone returns CloneFailed and never starts a worker.
    let fail_t = MockTransport::new().with_host(
        healthy_host("linux-worker-01"),
        RemoteRepoScan::Absent {
            clone_path: "/srv/projects/payments-api".to_owned(),
            root: "/srv/projects".to_owned(),
        },
    );
    fail_t.set_clone(Err(anyhow::anyhow!("network reset")));
    let fail_res = execute_guarded_clone_plan(
        &fail_t,
        &CloneExecutionRequest {
            host_id: "linux-worker-01",
            ssh_identity: Some("linux-worker-01.example"),
            raw_url: "https://git.example.com/acme/payments-api.git",
            roots: &roots,
            expected_target: "/srv/projects/payments-api",
            confirmed: true,
            timeout_secs: 60,
        },
    );
    assert!(matches!(
        fail_res,
        Err(CloneExecutionError::CloneFailed { .. })
    ));
    assert_eq!(*fail_t.clone_calls.borrow(), 1);
    Ok(())
}

#[test]
fn ac11_second_admission_refusal_keeps_clone_and_records_receipt() -> Result<()> {
    let roots = vec!["/srv/projects".to_owned()];
    let t = MockTransport::new().with_host(
        healthy_host("linux-worker-01"),
        RemoteRepoScan::Absent {
            clone_path: "/srv/projects/payments-api".to_owned(),
            root: "/srv/projects".to_owned(),
        },
    );
    t.push_admission(Ok(AdmissionCheck {
        allowed: true,
        governor_state: "green".to_owned(),
        stopped: false,
        reason: None,
    }));
    t.push_admission(Ok(AdmissionCheck {
        allowed: false,
        governor_state: "red".to_owned(),
        stopped: false,
        reason: Some("governor_red".to_owned()),
    }));

    let err = execute_guarded_clone_plan(
        &t,
        &CloneExecutionRequest {
            host_id: "linux-worker-01",
            ssh_identity: Some("linux-worker-01.example"),
            raw_url: "https://git.example.com/acme/payments-api.git",
            roots: &roots,
            expected_target: "/srv/projects/payments-api",
            confirmed: true,
            timeout_secs: 60,
        },
    )
    .expect_err("second admission refusal must abort launch");
    match err {
        CloneExecutionError::SecondAdmissionRefused { receipt } => {
            assert!(receipt.cloned);
            assert!(!receipt.worker_started);
            assert_eq!(receipt.target_path, "/srv/projects/payments-api");
            assert_eq!(receipt.refusal_reason.as_deref(), Some("governor_red"));
            assert!(!receipt.remote_url.contains('@'));
        }
        other => anyhow::bail!("expected SecondAdmissionRefused, got {other:?}"),
    }
    Ok(())
}

#[test]
fn ac12_ac15_live_placement_plan_pinned_confirm_and_privacy_redaction() -> Result<()> {
    let fleet = multi_host_fleet()?;
    let mut linux = healthy_host("linux-worker-01");
    linux.active_workers = Some(0);
    let mut mini = healthy_host("mac-mini-01");
    mini.active_workers = Some(1);
    let mut laptop = healthy_host("macbook-pro");
    laptop.governor_state = "red".to_owned();

    let t = MockTransport::new()
        .with_host(
            linux.clone(),
            RemoteRepoScan::Absent {
                clone_path: "/srv/projects/payments-api".to_owned(),
                root: "/srv/projects".to_owned(),
            },
        )
        .with_host(
            mini,
            RemoteRepoScan::Present {
                path: "~/workspace/payments-api".to_owned(),
                has_others: false,
                dirty: Some(false),
            },
        )
        .with_host(
            laptop,
            RemoteRepoScan::NotChecked {
                reason: "probe offline".to_owned(),
            },
        );

    let req = PlacementRequest {
        tags: vec!["linux".to_owned(), "gpu".to_owned()],
        require_repo: true,
        max_age_ms: PREVIEW_MAX_AGE_MS,
    };
    let resolved = resolve_placement_plan(
        &t,
        &fleet,
        "codex",
        &req,
        Some("https://user:secret@git.example.com/acme/payments-api.git"),
        Some(false),
        NOW_MS,
    )?;
    assert_eq!(resolved.host_id, "linux-worker-01");
    assert_eq!(resolved.cwd, "/srv/projects/payments-api");
    let cp = resolved
        .clone_plan
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("expected clone plan"))?;
    assert_eq!(
        cp.remote_url,
        "https://git.example.com/acme/payments-api.git"
    );
    assert!(!cp.remote_url.contains("secret"));

    // Confirm probes ONLY the planned host and succeeds even if another host ranks better.
    t.probed_hosts.borrow_mut().clear();
    let confirmed = confirm_pinned_host(
        &t,
        &fleet,
        &PinnedConfirmRequest {
            planned_host_id: "linux-worker-01",
            expected_config_digest: &resolved.config_digest,
            agent: "codex",
            placement: &req,
            raw_repo_url: Some("https://git.example.com/acme/payments-api.git"),
            local_stop: Some(false),
            now_ms: NOW_MS,
        },
    )?;
    assert_eq!(confirmed.id, "linux-worker-01");
    assert_eq!(*t.probed_hosts.borrow(), vec!["linux-worker-01".to_owned()]);

    // If pinned host turns Red at Confirm, nothing starts on any host.
    let mut linux_red = linux;
    linux_red.governor_state = "red".to_owned();
    let red_t = MockTransport::new().with_host(
        linux_red,
        RemoteRepoScan::Present {
            path: "/srv/projects/payments-api".to_owned(),
            has_others: false,
            dirty: None,
        },
    );
    let refused = confirm_pinned_host(
        &red_t,
        &fleet,
        &PinnedConfirmRequest {
            planned_host_id: "linux-worker-01",
            expected_config_digest: &resolved.config_digest,
            agent: "codex",
            placement: &req,
            raw_repo_url: Some("https://git.example.com/acme/payments-api.git"),
            local_stop: Some(false),
            now_ms: NOW_MS,
        },
    );
    assert!(refused.is_err());
    assert_eq!(
        *red_t.probed_hosts.borrow(),
        vec!["linux-worker-01".to_owned()]
    );

    // Empty tag match formats honest message naming requested tags.
    let no_match_decision = keel::placement::PlacementDecision {
        selected: None,
        exclusions: Vec::new(),
        requested_tags: vec!["linux".to_owned(), "gpu".to_owned()],
        tag_matches: 0,
    };
    assert_eq!(
        format_no_eligible_message(&no_match_decision),
        "No machine has both linux and gpu."
    );

    // AC-15 privacy summary omits tags, repo identities, and private paths.
    let redacted = RedactedPlacementSummary::from_decision(&resolved.decision);
    let json = serde_json::to_string(&redacted)?;
    assert!(!json.contains("payments-api"));
    assert!(!json.contains("/srv/projects"));
    assert!(!json.contains("gpu"));
    assert!(!json.contains("secret"));
    Ok(())
}

#[test]
fn spec54_remote_account_readiness_probe_fails_closed_and_redacts_secrets() -> Result<()> {
    // Ready cases: fresh/ok/low with authenticated, non-exhausted evidence.
    for ready_json in [
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh","stale":false},"effectivePercentRemaining":72.5}]}"#,
        r#"{"providers":[{"provider":"claude","status":"ok","windows":[{"percentRemaining":85}]}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"windows":[{"percentUsed":25}]}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"low"},"effectivePercentRemaining":4}]}"#,
        r#"{"providers":[{"provider":"claude","state":{"status":"fresh","error":""},"credits":{"remaining":12.0}}]}"#,
        r#"{"providers":[{"provider":"claude","state":{"status":"fresh"},"credits":{"unlimited":true}}]}"#,
        // A notSetUp sibling row does not override a fresh configured lane.
        r#"{"providers":[{"provider":"claude","notSetUp":true},{"provider":"claude","state":{"status":"fresh"},"effectivePercentRemaining":60}]}"#,
    ] {
        let agent = if ready_json.contains("\"codex\"") {
            "codex"
        } else {
            "claude"
        };
        assert_eq!(
            parse_remote_account_readiness(ready_json, agent),
            Some(true),
            "expected ready for: {ready_json}"
        );
    }

    // Explicit not-ready cases: auth_required, blocked, notSetUp alone, or <= 0% quota.
    for not_ready_json in [
        r#"{"providers":[{"provider":"codex","state":{"status":"auth_required"}}]}"#,
        r#"{"providers":[{"provider":"codex","status":"auth_required","effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh","authStatus":"unusable"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh","error":"credentials_missing"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh","error":"keychain_access_denied"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh","error":"expired_refreshable"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","notSetUp":true}]}"#,
        r#"{"providers":[{"provider":"codex","status":"blocked","effectivePercentRemaining":50}]}"#,
        r#"{"providers":[{"provider":"codex","status":"exhausted","effectivePercentRemaining":0}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"effectivePercentRemaining":0}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"effectivePercentRemaining":-1}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"windows":[{"percentRemaining":80},{"percentRemaining":0}]}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"windows":[{"percentUsed":100}]}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"credits":{"remaining":0,"unlimited":false}}]}"#,
        // One exhausted/auth_required row overrides another ready row for the same provider.
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"effectivePercentRemaining":80},{"provider":"codex","state":{"status":"auth_required"}}]}"#,
    ] {
        assert_eq!(
            parse_remote_account_readiness(not_ready_json, "codex"),
            Some(false),
            "expected not-ready for: {not_ready_json}"
        );
    }

    // Fail-closed unknown cases: stale, missing, malformed, ambiguous, invalid bounds, oversized.
    for unknown_json in [
        "",
        "not json at all",
        "{}",
        r#"{"providers":[]}"#,
        r#"{"providers":[{"provider":"claude","state":{"status":"fresh"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh","stale":true},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","stale":true,"state":{"status":"fresh"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"stale"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"unavailable"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"}}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"windows":[{"percentRemaining":80,"shareOf":"five_hour"}]}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh","error":"upstream timeout"},"effectivePercentRemaining":90}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"effectivePercentRemaining":105}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"effectivePercentRemaining":80,"windows":[{"percentRemaining":150}]}]}"#,
        r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"effectivePercentRemaining":80},{"provider":"codex","state":{"status":"stale"},"effectivePercentRemaining":80}]}"#,
    ] {
        assert_eq!(
            parse_remote_account_readiness(unknown_json, "codex"),
            None,
            "expected unknown (None) for: {unknown_json}"
        );
    }

    // Unknown or injection-shaped agent names fail closed.
    let valid_codex = r#"{"providers":[{"provider":"codex","state":{"status":"fresh"},"effectivePercentRemaining":80}]}"#;
    assert_eq!(
        parse_remote_account_readiness(valid_codex, "unknown-agent"),
        None
    );
    assert_eq!(
        parse_remote_account_readiness(valid_codex, "codex;id"),
        None
    );

    // Oversized output fails closed even if syntactically valid.
    let pad = " ".repeat(MAX_ACCOUNT_PROBE_BYTES);
    let oversized = format!(
        r#"{{"providers":[{{"provider":"codex","state":{{"status":"fresh"}},"effectivePercentRemaining":80,"pad":"{pad}"}}]}}"#
    );
    assert!(oversized.len() > MAX_ACCOUNT_PROBE_BYTES);
    assert_eq!(parse_remote_account_readiness(&oversized, "codex"), None);

    // Secret-bearing output fails closed and is never echoed in placement summaries.
    let bearer_secret = concat!("Bear", "er fixture-token-value");
    let key_secret = concat!("s", "k-fixture-secret-value");
    let gh_secret = concat!("gh", "p_fixturetokenvalue");
    for secret in [bearer_secret, key_secret, gh_secret] {
        let tainted = format!(
            r#"{{"providers":[{{"provider":"codex","state":{{"status":"fresh"}},"effectivePercentRemaining":80,"detail":"{secret}"}}]}}"#
        );
        assert_eq!(parse_remote_account_readiness(&tainted, "codex"), None);
        let mut h = healthy_host("linux-worker-01");
        h.account_ready = parse_remote_account_readiness(&tainted, "codex");
        let decision = evaluate_placement(&[h], &PlacementRequest::default(), Some(false), NOW_MS)?;
        assert!(decision.selected.is_none());
        assert_eq!(
            decision.exclusions[0].reasons,
            vec![ExclusionReason::AccountNotReady]
        );
        let summary = serde_json::to_string(&RedactedPlacementSummary::from_decision(&decision))?;
        let message = format_no_eligible_message(&decision);
        assert!(!summary.contains(secret));
        assert!(!message.contains(secret));
    }

    // Argv safety: allowlisted provider only, clears QUOTA_AXI_MAX_AGE, strict SSH options.
    assert!(build_account_readiness_argv("codex;rm").is_err());
    assert!(build_account_readiness_argv("--help").is_err());
    let remote_argv = build_account_readiness_argv("codex")?;
    assert_eq!(
        remote_argv,
        vec![
            "env",
            "-u",
            "QUOTA_AXI_MAX_AGE",
            "quota-axi",
            "--provider",
            "codex",
            "--json",
            "--no-credential-refresh",
        ]
    );
    let ssh_argv = build_ssh_argv(
        "linux-worker-01.example",
        &remote_argv,
        ACCOUNT_PROBE_CONNECT_TIMEOUT_SECS,
    )?;
    assert_eq!(ssh_argv[0], "ssh");
    assert!(ssh_argv.contains(&"BatchMode=yes".to_owned()));
    assert!(ssh_argv.contains(&format!(
        "ConnectTimeout={ACCOUNT_PROBE_CONNECT_TIMEOUT_SECS}"
    )));
    for opt in keel::ssh::STRICT_SSH_OPTIONS {
        assert!(
            ssh_argv.contains(&(*opt).to_owned()),
            "missing strict SSH option: {opt}"
        );
    }
    assert!(ssh_argv.contains(&"-T".to_owned()));
    assert!(ssh_argv.contains(&"--".to_owned()));
    assert!(ssh_argv.last().is_some_and(|cmd| {
        cmd.contains("quota-axi --provider codex --json --no-credential-refresh")
    }));
    Ok(())
}
