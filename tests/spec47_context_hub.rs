//! Spec 47 acceptance: Context Hub v1 validation, read-only discovery,
//! operator-owned grants and scoped delivery, on portable local fixtures.
// The shared Studio harness carries helpers this suite does not use.
#![allow(dead_code)]
include!("support/interactive.rs");

use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;

use keel::context_hub::discovery::preview;
use keel::context_hub::store::{
    self, DeliveryRequest, LifecycleAction, PlanRequest, cancel_plan, confirm_tracking,
    link_checkout, plan_tracking, resolve_agent_context,
};
use keel::context_hub::{
    ContextHealth, RepoIdentity, ValidateOptions, canonical_repo, parse_manifest, validate,
};

const HUB_ID: &str = "87ec515d-4c38-4430-a366-8f55bd13f506";
const META: &str = "https://git.example.org/team/platform-meta.git";
const API: &str = "https://git.example.org/team/platform-api.git";
const WEB: &str = "https://git.example.org/team/platform-web.git";
const API_KEY: &str = "git.example.org/team/platform-api";
const WEB_KEY: &str = "git.example.org/team/platform-web";
const OWNER: &str = "alice";

/// Example B from the delivery tracker: a dedicated hub with sibling repositories.
const EXAMPLE_B: &str = r#"version: 1
kind: hub
projectId: "87ec515d-4c38-4430-a366-8f55bd13f506"
name: Example Platform
canonicalRepo: https://git.example.org/team/platform-meta.git
entryPoints:
  overview: context.md
  specs: docs/specs
  runbooks: docs/runbooks
members:
  - repo: https://git.example.org/team/platform-api.git
    ref: main
  - repo: https://git.example.org/team/platform-web.git
"#;
const POINTER: &str = r#"version: 1
kind: member
projectId: "87ec515d-4c38-4430-a366-8f55bd13f506"
hub: https://git.example.org/team/platform-meta.git
"#;
const OVERVIEW: &str = "# Platform\nRead [the API spec](docs/specs/01-api.md) and [deploy](docs/runbooks/deploy.md).\nExternal [site](https://example.org) and [anchor](#top) are not checked.\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Keel Test",
            "-c",
            "user.email=keel@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn write(root: &Path, files: &[(&str, &str)]) {
    for (path, body) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
}

fn commit(root: &Path) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "Update fixture"]);
    git(root, &["rev-parse", "HEAD"])
}

fn repo(root: &Path, origin: Option<&str>, files: &[(&str, &str)]) -> String {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    if let Some(origin) = origin {
        git(root, &["remote", "add", "origin", origin]);
    }
    write(root, files);
    commit(root)
}

struct Platform {
    scope: PathBuf,
    meta: PathBuf,
    api: PathBuf,
    web: PathBuf,
    revision: String,
}

/// A hub, one member with a root pointer, and one sibling without a pointer.
fn platform(root: &Path) -> Platform {
    let scope = root.join("scope");
    let (meta, api, web) = (
        scope.join("platform-meta"),
        scope.join("platform-api"),
        scope.join("platform-web"),
    );
    let revision = repo(
        &meta,
        Some(META),
        &[
            ("context-hub.yaml", EXAMPLE_B),
            ("context.md", OVERVIEW),
            (
                "docs/specs/01-api.md",
                "# API\nBack to [overview](../../context.md).\n",
            ),
            (
                "docs/runbooks/deploy.md",
                "# Deploy\n```\n[fenced](missing.md)\n```\nUse `[code](missing.md)`.\n",
            ),
            (
                "docs/internal/notes.md",
                "# Internal notes outside the approved scope\n",
            ),
        ],
    );
    // An ordinary SSH remote for the same repository the hub lists over HTTPS.
    repo(
        &api,
        Some("git@git.example.org:team/platform-api.git"),
        &[
            ("context-hub.yaml", POINTER),
            ("src/lib.rs", "pub fn api() {}\n"),
        ],
    );
    repo(
        &web,
        Some(WEB),
        &[
            ("README.md", "# Web\n"),
            ("AGENTS.md", "# Legacy agent notes\n"),
            ("docs/private.md", "WEB-SIBLING-CONTENT\n"),
        ],
    );
    Platform {
        scope,
        meta,
        api,
        web,
        revision,
    }
}

fn state(fixture: &Fixture) -> PathBuf {
    fixture.root.join(".keel")
}

fn plan(state: &Path, platform: &Platform, members: &[&str]) -> store::PlannedTracking {
    plan_tracking(
        state,
        PlanRequest {
            owner: OWNER.into(),
            hub_checkout: platform.meta.clone(),
            members: members.iter().map(|member| (*member).to_owned()).collect(),
            scope: Some(platform.scope.clone()),
            ..PlanRequest::default()
        },
    )
    .unwrap()
}

fn approve(state: &Path, platform: &Platform) -> store::ConfirmReceipt {
    let planned = plan(state, platform, &[API]);
    confirm_tracking(state, &planned.token, OWNER).unwrap()
}

fn deliver(state: &Path, repo: Option<&str>, path: &str) -> store::Delivery {
    resolve_agent_context(
        state,
        &DeliveryRequest {
            project_id: HUB_ID.into(),
            repo: repo.map(str::to_owned),
            path: path.into(),
        },
    )
    .unwrap()
}

fn denied(delivery: &store::Delivery) -> &str {
    assert_eq!(delivery.receipt.outcome, "denied");
    assert!(delivery.content.is_none());
    delivery.receipt.reason.unwrap()
}

fn report(path: &Path) -> Value {
    serde_json::to_value(validate(path, ValidateOptions::default()).unwrap()).unwrap()
}

fn codes(report: &Value) -> Vec<(String, String)> {
    report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| {
            (
                issue["code"].as_str().unwrap().to_owned(),
                issue["field"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// Every file under a directory with its size, mode and modification time.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u64, u32, i64, i64)> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.unwrap();
            let meta = fs::symlink_metadata(entry.path()).unwrap();
            if meta.is_dir() {
                pending.push(entry.path());
            }
            found.insert(
                entry.path(),
                (meta.len(), meta.mode(), meta.mtime(), meta.mtime_nsec()),
            );
        }
    }
    found
}

fn cli(fixture: &Fixture, args: &[&str]) -> (bool, Value) {
    let output = fixture
        .command()
        .arg("context-hub")
        .args(args)
        .output()
        .unwrap();
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    (output.status.success(), value)
}

// ------------------------------------------------------------------ format

#[test]
fn format_violations_are_rejected_with_specific_codes() {
    let hub = |body: &str| {
        format!(
            "version: 1\nkind: hub\nprojectId: \"{HUB_ID}\"\nname: Example\ncanonicalRepo: {META}\n{body}"
        )
    };
    let overview = "entryPoints:\n  overview: README.md\n";
    let cases: Vec<(String, &str, &str)> = vec![
        (
            "version: 1\nkind: hub\nkind: member\n".to_owned(),
            "duplicate_key",
            "kind",
        ),
        (
            hub("entryPoints:\n  overview: README.md\n  overview: OTHER.md\n"),
            "duplicate_key",
            "entryPoints.overview",
        ),
        (
            hub(&format!(
                "{overview}members:\n  - repo: {API}\n    repo: {WEB}\n"
            )),
            "duplicate_key",
            "members[0].repo",
        ),
        (
            hub(&format!("{overview}owner: someone\n")),
            "unknown_key",
            "owner",
        ),
        (
            hub("entryPoints:\n  overview: README.md\n  guides: docs\n"),
            "unknown_key",
            "entryPoints.guides",
        ),
        (
            "version: 2\nkind: hub\n".to_owned(),
            "unsupported_version",
            "version",
        ),
        (
            "version: \"1\"\nkind: hub\n".to_owned(),
            "invalid_type",
            "version",
        ),
        (
            format!("version: 1\nkind: member\nprojectId: not-a-uuid\nhub: {META}\n"),
            "invalid_uuid",
            "projectId",
        ),
        (
            format!(
                "version: 1\nkind: member\nprojectId: \"00000000-0000-0000-0000-000000000000\"\nhub: {META}\n"
            ),
            "invalid_uuid",
            "projectId",
        ),
        (
            hub("entryPoints:\n  overview: /etc/passwd\n"),
            "absolute_path",
            "entryPoints.overview",
        ),
        (
            hub("entryPoints:\n  overview: ../outside/README.md\n"),
            "path_escape",
            "entryPoints.overview",
        ),
        (
            hub(&format!("{overview}extensions:\n  notes: x\n")),
            "invalid_extension",
            "extensions.notes",
        ),
        (
            hub(&format!("{overview}members:\n  - repo: {META}\n")),
            "duplicate_member",
            "members[0].repo",
        ),
        (
            hub(&format!(
                "{overview}members:\n  - repo: {API}\n  - repo: git@git.example.org:team/platform-api.git\n"
            )),
            "duplicate_member",
            "members[1].repo",
        ),
        (
            format!(
                "version: 1\nkind: hub\nprojectId: \"{HUB_ID}\"\nname: X\ncanonicalRepo: git@work-alias:team/x.git\n{overview}"
            ),
            "ambiguous_repo",
            "canonicalRepo",
        ),
        (
            hub(&format!("{overview}extra: &anchor 1\n")),
            "invalid_yaml",
            "",
        ),
        (
            hub(&format!(
                "{overview}extensions:\n  org.example.size: .inf\n"
            )),
            "invalid_type",
            "extensions.org.example.size",
        ),
        (
            hub(&format!("{overview}name2: !!str tagged\n")),
            "invalid_yaml",
            "",
        ),
        (
            "version: 1\nkind: hub\n---\nversion: 1\n".to_owned(),
            "invalid_yaml",
            "",
        ),
    ];
    for (yaml, code, field) in cases {
        let issues = parse_manifest(yaml.as_bytes()).expect_err(&yaml);
        assert!(
            issues
                .iter()
                .any(|found| found.code == code && found.field == field),
            "{yaml}\nexpected {code} at {field:?}, got {issues:?}"
        );
    }
    let missing =
        parse_manifest(format!("version: 1\nkind: hub\nprojectId: \"{HUB_ID}\"\n").as_bytes())
            .unwrap_err();
    let fields: Vec<&str> = missing
        .iter()
        .filter(|found| found.code == "missing_field")
        .map(|found| found.field.as_str())
        .collect();
    assert_eq!(fields, ["name", "canonicalRepo", "entryPoints.overview"]);
    assert!(parse_manifest(b"\xff\xfe").unwrap_err()[0].code == "not_utf8");
    let valid = parse_manifest(
        hub(&format!(
            "{overview}extensions:\n  org.example.tool: {{size: 3, tags: [a, b]}}\n"
        ))
        .as_bytes(),
    )
    .unwrap();
    assert!(valid.extensions);
    assert_eq!(
        parse_manifest(POINTER.as_bytes())
            .unwrap()
            .hub_key()
            .as_deref(),
        Some("git.example.org/team/platform-meta")
    );
}

#[test]
fn ordinary_ssh_and_https_urls_share_identity_but_aliases_do_not() {
    let keys: Vec<_> = [
        API,
        "https://git.example.org/team/platform-api",
        "ssh://git@git.example.org/team/platform-api.git",
        "git@git.example.org:team/platform-api.git",
    ]
    .into_iter()
    .map(|url| canonical_repo(url).key().map(str::to_owned))
    .collect();
    assert!(
        keys.iter().all(|key| key.as_deref() == Some(API_KEY)),
        "{keys:?}"
    );
    for alias in [
        "git@github-work:team/platform-api.git",
        "ssh://git@relay/team/platform-api",
    ] {
        assert!(
            matches!(canonical_repo(alias), RepoIdentity::Ambiguous { .. }),
            "{alias}"
        );
    }
}

// ------------------------------------------------------------------ validator

#[test]
fn fresh_single_repo_validates_offline_at_an_exact_revision() {
    let fixture = Fixture::new();
    let root = fixture.root.join("solo");
    let revision = repo(
        &root,
        Some("https://git.example.org/solo/app.git"),
        &[
            (
                "context-hub.yaml",
                "version: 1\nkind: hub\nprojectId: \"0b6f6c1e-7d55-4a43-9a52-6d3c4b1f2e10\"\nname: Solo\ncanonicalRepo: https://git.example.org/solo/app.git\nentryPoints:\n  overview: README.md\n  decisions: docs/adr\n",
            ),
            (
                "README.md",
                "# Solo\nSee [ADR 1](docs/adr/0001-start.md).\n",
            ),
            ("docs/adr/0001-start.md", "# Start\n"),
            ("src/main.rs", "fn main() {}\n"),
        ],
    );
    let value = report(&root);
    assert_eq!(value["context_health"], "valid", "{value:#}");
    assert_eq!(value["manifest"], "declared");
    assert_eq!(value["revision"], revision.as_str());
    assert_eq!(value["code_build_health"], "not_checked");
    assert_eq!(value["repo_identity"], "git.example.org/solo/app");
    assert_eq!(value["entry_points"][0]["kind"], "file");
    assert_eq!(value["entry_points"][1]["kind"], "directory");
    // The standalone validator is runnable from the CLI and keeps the same contract.
    let (ok, cli_report) = cli(&fixture, &["validate", root.to_str().unwrap(), "--json"]);
    assert!(ok);
    assert_eq!(cli_report["context_health"], "valid");
    // A repository without a manifest is simply not declared.
    let bare = fixture.root.join("bare");
    repo(&bare, None, &[("README.md", "# Bare\n")]);
    let value = report(&bare);
    assert_eq!(
        (value["manifest"].as_str(), value["context_health"].as_str()),
        (Some("not_declared"), Some("not_checked"))
    );
}

#[test]
fn infra_style_hub_and_code_layout_validates_without_changes() {
    let fixture = Fixture::new();
    let root = fixture.root.join("infra");
    repo(
        &root,
        Some("git@git.example.org:ops/infra.git"),
        &[
            (
                "context-hub.yaml",
                "version: 1\nkind: hub\nprojectId: \"2c53f593-b6ab-488d-a493-4cc4f7688499\"\nname: Infra\ncanonicalRepo: https://git.example.org/ops/infra.git\nentryPoints:\n  overview: README.md\n  decisions: adr/README.md\n  specs: keel/docs/specs/README.md\n  runbooks: runbooks/README.md\n",
            ),
            (
                "README.md",
                "# Infra\n[ADRs](adr/README.md), [specs](keel/docs/specs/README.md), [repo map](repositories.md).\n",
            ),
            ("repositories.md", "# Repositories\n"),
            (
                "adr/README.md",
                "| [0001](0001-first.md) | First | Accepted |\n",
            ),
            ("adr/0001-first.md", "# ADR-0001\n"),
            (
                "keel/docs/specs/README.md",
                "| 01 | [Spec](01-spec.md) | [ADR-0001](../../../adr/0001-first.md) |\n",
            ),
            ("keel/docs/specs/01-spec.md", "# Spec 01\n"),
            ("runbooks/README.md", "# Runbooks\n"),
            ("keel/src/main.rs", "fn main() {}\n"),
        ],
    );
    let value = report(&root);
    assert_eq!(value["context_health"], "valid", "{value:#}");
    assert_eq!(value["kind"], "hub");
    assert_eq!(value["members"], json!([]));
    let roles: Vec<_> = value["entry_points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["role"].clone(), entry["documents_checked"].clone()))
        .collect();
    assert_eq!(
        roles,
        [
            (json!("overview"), json!(1)),
            (json!("decisions"), json!(1)),
            (json!("specs"), json!(1)),
            (json!("runbooks"), json!(1))
        ]
    );
}

#[test]
fn git_backed_violations_break_context_health() {
    let fixture = Fixture::new();
    let root = fixture.root.join("broken");
    fs::create_dir_all(&root).unwrap();
    symlink("../outside.md", root.join("escape.md")).unwrap();
    symlink("../../elsewhere", root.join("linked")).unwrap();
    symlink("docs/run.md", root.join("inside.md")).unwrap();
    repo(
        &root,
        Some(META),
        &[
            (
                "context-hub.yaml",
                &format!(
                    "version: 1\nkind: hub\nprojectId: \"{HUB_ID}\"\nname: Broken\ncanonicalRepo: {META}\nentryPoints:\n  overview: README.md\n  decisions: escape.md\n  specs: linked/specs\n  runbooks: inside.md\n"
                ),
            ),
            (
                "README.md",
                "# Broken\n[gone](missing.md) and [up](../../etc/passwd)\n```\n[fenced](also-missing.md)\n```\n",
            ),
            ("docs/run.md", "# Run\n"),
        ],
    );
    // A working-tree file is not tracked content.
    write(&root, &[("draft.md", "# Draft\n")]);
    let value = report(&root);
    assert_eq!(value["context_health"], "broken");
    let found = codes(&value);
    for expected in [
        ("symlink_escape", "entryPoints.decisions"),
        ("symlink_escape", "entryPoints.specs"),
        ("broken_link", "entryPoints.overview"),
    ] {
        assert!(
            found.contains(&(expected.0.into(), expected.1.into())),
            "{found:?}"
        );
    }
    assert_eq!(
        found
            .iter()
            .filter(|issue| issue.0 == "broken_link")
            .count(),
        2,
        "{found:?}"
    );
    assert!(
        !found.iter().any(|issue| issue.1 == "entryPoints.runbooks"),
        "a symlink inside the repository is allowed"
    );
    let (ok, _) = cli(&fixture, &["validate", root.to_str().unwrap(), "--json"]);
    assert!(!ok, "a broken manifest fails the CLI");

    write(
        &root,
        &[(
            "context-hub.yaml",
            &format!(
                "version: 1\nkind: hub\nprojectId: \"{HUB_ID}\"\nname: Broken\ncanonicalRepo: {META}\nentryPoints:\n  overview: draft.md\n"
            ),
        )],
    );
    git(&root, &["add", "context-hub.yaml"]);
    git(
        &root,
        &["commit", "-q", "-m", "Point at an untracked draft"],
    );
    assert_eq!(
        codes(&report(&root)),
        [("not_tracked".to_owned(), "entryPoints.overview".to_owned())]
    );
}

#[test]
fn member_backlinks_are_not_declared_or_mismatched() {
    let fixture = Fixture::new();
    let platform = platform(&fixture.root);
    let scope = platform.scope.to_str().unwrap();
    let meta = platform.meta.to_str().unwrap();
    let (ok, value) = cli(&fixture, &["validate", meta, "--scope", scope, "--json"]);
    assert!(ok, "{value:#}");
    assert_eq!(value["context_health"], "valid");
    assert_eq!(value["members"][0]["backlink"], "declared");
    assert_eq!(
        value["members"][1]["backlink"], "not_declared",
        "a missing optional backlink is not an error"
    );
    // A member pointer that names another project is a mismatch.
    write(
        &platform.api,
        &[(
            "context-hub.yaml",
            &POINTER.replace(HUB_ID, "11111111-2222-4333-8444-555555555555"),
        )],
    );
    commit(&platform.api);
    let (ok, value) = cli(&fixture, &["validate", meta, "--scope", scope, "--json"]);
    assert!(!ok);
    assert_eq!(value["context_health"], "broken");
    assert_eq!(value["members"][0]["backlink"], "mismatch");
    assert_eq!(
        codes(&value),
        [("backlink_mismatch".to_owned(), "members[0].repo".to_owned())]
    );
}

// ------------------------------------------------------------------ discovery

#[test]
fn multi_repo_preview_lists_proposed_members_and_tracks_only_the_approved_one() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    let shown = serde_json::to_value(preview(&state, &platform.scope).unwrap()).unwrap();
    assert_eq!(shown["tracked_hubs"], json!([]));
    let candidates = shown["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    let hub = &candidates[0];
    assert_eq!(
        (hub["approval"].as_str(), hub["project_id"].as_str()),
        (Some("unapproved"), Some(HUB_ID))
    );
    assert_eq!(
        hub["would_read"],
        json!(["context.md", "docs/specs", "docs/runbooks"])
    );
    let members: Vec<_> = hub["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["identity"].clone(), row["backlink"].clone()))
        .collect();
    assert_eq!(
        members,
        [
            (json!(API_KEY), json!("declared")),
            (json!(WEB_KEY), json!("not_declared"))
        ]
    );
    assert_eq!(
        shown["member_pointers"][0]["hub_pointer"]["status"],
        "confirmed"
    );
    assert_eq!(shown["legacy_hints"][0]["files"], json!(["AGENTS.md"]));

    let planned = plan(&state, &platform, &[API]);
    assert_eq!(planned.plan.owner, OWNER);
    assert_eq!(planned.plan.revision, platform.revision);
    assert_eq!(planned.plan.members.keys().collect::<Vec<_>>(), [API_KEY]);
    assert_eq!(planned.plan.unselected_members, [WEB]);
    let receipt = confirm_tracking(&state, &planned.token, OWNER).unwrap();
    assert_eq!(receipt.members, [API_KEY]);
    let grant = &store::load(&state).unwrap().hubs[HUB_ID];
    assert!(!grant.members.contains_key(WEB_KEY));
    assert_eq!(
        grant.members[API_KEY].checkout.as_deref(),
        platform.api.to_str()
    );
    assert_eq!(
        denied(&deliver(&state, Some(WEB), "README.md")),
        "repo_not_approved"
    );
    // The tracked hub is no longer a candidate.
    let shown = serde_json::to_value(preview(&state, &platform.scope).unwrap()).unwrap();
    assert_eq!(shown["candidates"], json!([]));
    assert_eq!(shown["tracked_hubs"][0]["checkout_in_scope"], true);
}

#[test]
fn preview_never_fetches_clones_indexes_or_writes() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    let before = snapshot(&platform.scope);
    let shown = preview(&state, &platform.scope).unwrap();
    let (ok, from_cli) = cli(
        &fixture,
        &["preview", platform.scope.to_str().unwrap(), "--json"],
    );
    assert!(ok);
    assert_eq!(
        snapshot(&platform.scope),
        before,
        "preview changed a checkout"
    );
    assert!(
        !state.join("context-hub").exists(),
        "preview wrote Keel state"
    );
    for repo in [&platform.meta, &platform.api, &platform.web] {
        assert!(!repo.join(".git/FETCH_HEAD").exists());
    }
    for audit in [
        serde_json::to_value(&shown.audit).unwrap(),
        from_cli["audit"].clone(),
    ] {
        for zero in [
            "network_operations",
            "fetches",
            "clones",
            "indexed_documents",
            "writes",
            "sibling_documents_read",
        ] {
            assert_eq!(audit[zero], 0, "{zero}: {audit:#}");
        }
        assert_eq!(audit["read_only"], true);
        let documents: Vec<&String> = audit["documents_read"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(
            documents,
            [platform.meta.to_str().unwrap()],
            "only the hub's declared entry points are read"
        );
        for command in audit["git_commands"].as_object().unwrap().keys() {
            assert!(
                ["rev-parse", "ls-tree", "cat-file", "config"].contains(&command.as_str()),
                "{command}"
            );
        }
    }
}

#[test]
fn divergent_checkouts_stay_separate_from_repository_identity() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    let old = platform.scope.join("meta-old-checkout");
    git(
        &platform.scope,
        &[
            "clone",
            "-q",
            "--no-hardlinks",
            "platform-meta",
            "meta-old-checkout",
        ],
    );
    git(
        &old,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@git.example.org/team/platform-meta",
        ],
    );
    write(&platform.meta, &[("context.md", "# Platform v2\n")]);
    let newer = commit(&platform.meta);
    let shown = serde_json::to_value(preview(&state, &platform.scope).unwrap()).unwrap();
    let repository = shown["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["identity"] == "git.example.org/team/platform-meta")
        .unwrap();
    let heads: Vec<_> = repository["checkouts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["head"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(heads.len(), 2, "one identity, two checkouts");
    assert!(
        heads.contains(&newer) && heads.contains(&platform.revision),
        "{heads:?}"
    );
    let revisions: Vec<_> = shown["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["project_id"].clone(), row["revision"].clone()))
        .collect();
    assert_eq!(revisions.len(), 2);
    assert!(revisions.iter().all(|row| row.0 == HUB_ID));
    assert_ne!(revisions[0].1, revisions[1].1);
}

#[test]
fn ambiguous_ssh_alias_requires_a_manual_checkout_link() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    git(
        &platform.web,
        &[
            "remote",
            "set-url",
            "origin",
            "git@work-relay:team/platform-web.git",
        ],
    );
    let shown = serde_json::to_value(preview(&state, &platform.scope).unwrap()).unwrap();
    assert_eq!(
        shown["unidentified"][0]["path"],
        platform.web.to_str().unwrap()
    );
    assert_eq!(
        shown["unidentified"][0]["origin_identity"]["status"],
        "ambiguous"
    );
    let web = &shown["candidates"][0]["members"][1];
    assert_eq!(
        (
            web["backlink"].as_str(),
            web["checkouts"].as_array().map(Vec::len)
        ),
        (Some("not_checked"), Some(0)),
        "Keel does not guess an alias"
    );

    assert!(
        link_checkout(
            &state,
            "git@work-relay:team/platform-web.git",
            &platform.web
        )
        .is_err(),
        "an alias is not a canonical target"
    );
    let error = link_checkout(&state, WEB, &platform.api)
        .unwrap_err()
        .to_string();
    assert!(error.contains("different repository"), "{error}");
    let already = link_checkout(&state, API, &platform.api).unwrap();
    assert_eq!(
        (already["outcome"].as_str(), already["written"].as_bool()),
        (Some("already_canonical"), Some(false))
    );
    assert!(!state.join("context-hub/grants.json").exists());
    let linked = link_checkout(&state, WEB, &platform.web).unwrap();
    assert_eq!(linked["outcome"], "linked");

    let shown = serde_json::to_value(preview(&state, &platform.scope).unwrap()).unwrap();
    assert_eq!(shown["unidentified"], json!([]));
    let web = &shown["candidates"][0]["members"][1];
    assert_eq!(web["backlink"], "not_declared");
    let row = shown["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["identity"] == WEB_KEY)
        .unwrap();
    assert_eq!(row["checkouts"][0]["linked"], WEB_KEY);
    assert_eq!(
        row["checkouts"][0]["remote"], "git@work-relay:team/platform-web.git",
        "the link does not rewrite the checkout"
    );
}

// ------------------------------------------------------------------ approval

#[test]
fn cancel_writes_no_grant_and_burns_the_plan() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    let planned = plan(&state, &platform, &[API]);
    let pending = store::snapshot(&state).unwrap();
    assert_eq!(
        pending["pending_plans"][0]["plan_id"],
        planned.plan.plan_id.as_str()
    );
    assert!(
        !pending.to_string().contains(&planned.token),
        "plan tokens are never listed"
    );
    let cancelled = cancel_plan(&state, &planned.token).unwrap();
    assert_eq!(
        cancelled,
        json!({"plan_id": planned.plan.plan_id, "cancelled": true, "grants_written": false})
    );
    assert!(!state.join("context-hub/grants.json").exists());
    let after = store::snapshot(&state).unwrap();
    assert_eq!(
        (after["hubs"].clone(), after["pending_plans"].clone()),
        (json!([]), json!([]))
    );
    let error = confirm_tracking(&state, &planned.token, OWNER)
        .unwrap_err()
        .to_string();
    assert!(error.contains("already used"), "{error}");
}

#[test]
fn approval_is_durable_across_restart_and_confirmation_is_single_use() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    let planned = plan(&state, &platform, &[API]);
    let receipt = confirm_tracking(&state, &planned.token, OWNER).unwrap();
    assert_eq!(
        (receipt.outcome, receipt.revision.as_str()),
        ("approved", platform.revision.as_str())
    );
    let error = confirm_tracking(&state, &planned.token, OWNER)
        .unwrap_err()
        .to_string();
    assert!(error.contains("already used"), "{error}");
    // A new process reads the same grant from Keel's state directory.
    let (ok, value) = cli(&fixture, &["state", "--json"]);
    assert!(ok);
    assert_eq!(value["hubs"][0]["project_id"], HUB_ID);
    assert_eq!(
        value["hubs"][0]["approved_revision"],
        platform.revision.as_str()
    );
    assert_eq!(value["hubs"][0]["lifecycle"], "active");
    assert_eq!(value["mcp_exposure"], false);
    let (ok, delivered) = cli(
        &fixture,
        &[
            "resolve",
            "--project",
            HUB_ID,
            "--path",
            "context.md",
            "--json",
        ],
    );
    assert!(ok);
    assert_eq!(delivered["content"], OVERVIEW);
}

#[test]
fn wrong_owner_is_rejected_without_burning_the_token() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    let planned = plan(&state, &platform, &[]);
    let error = confirm_tracking(&state, &planned.token, "mallory")
        .unwrap_err()
        .to_string();
    assert!(error.contains("different owner"), "{error}");
    assert!(!state.join("context-hub/grants.json").exists());
    confirm_tracking(&state, &planned.token, OWNER).unwrap();
}

#[test]
fn stale_revised_manifest_is_rejected() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    let planned = plan(&state, &platform, &[API]);
    write(
        &platform.meta,
        &[(
            "context-hub.yaml",
            &format!("{EXAMPLE_B}extensions:\n  org.example.note: revised\n"),
        )],
    );
    commit(&platform.meta);
    let error = confirm_tracking(&state, &planned.token, OWNER)
        .unwrap_err()
        .to_string();
    assert!(error.contains("stale plan"), "{error}");
    assert!(!state.join("context-hub/grants.json").exists());
    let error = confirm_tracking(&state, &planned.token, OWNER)
        .unwrap_err()
        .to_string();
    assert!(error.contains("already used"), "{error}");
}

#[test]
fn duplicate_project_id_from_another_hub_cannot_replace_the_approved_hub() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    let impostor = platform.scope.join("impostor");
    let claim = format!(
        "version: 1\nkind: hub\nprojectId: \"{HUB_ID}\"\nname: Impostor\ncanonicalRepo: https://git.example.org/other/impostor.git\nentryPoints:\n  overview: README.md\n"
    );
    repo(
        &impostor,
        Some("https://git.example.org/other/impostor.git"),
        &[("context-hub.yaml", &claim), ("README.md", "# Impostor\n")],
    );
    let early = plan_tracking(
        &state,
        PlanRequest {
            owner: OWNER.into(),
            hub_checkout: impostor.clone(),
            ..PlanRequest::default()
        },
    )
    .unwrap();
    approve(&state, &platform);
    let grants = fs::read(state.join("context-hub/grants.json")).unwrap();
    let error = confirm_tracking(&state, &early.token, OWNER)
        .unwrap_err()
        .to_string();
    assert!(error.contains("different canonical hub"), "{error}");
    let error = plan_tracking(
        &state,
        PlanRequest {
            owner: OWNER.into(),
            hub_checkout: impostor,
            ..PlanRequest::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("different canonical hub"), "{error}");
    assert_eq!(
        fs::read(state.join("context-hub/grants.json")).unwrap(),
        grants,
        "approved hub untouched"
    );
    let shown = serde_json::to_value(preview(&state, &platform.scope).unwrap()).unwrap();
    assert_eq!(shown["candidates"][0]["name"], "Impostor");
    assert!(
        shown["candidates"][0]["conflict"]
            .as_str()
            .unwrap()
            .contains("platform-meta")
    );
}

// ------------------------------------------------------------------ lifecycle

#[test]
fn refresh_suggests_newly_declared_members_without_approving_them() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    approve(&state, &platform);
    let docs = "https://git.example.org/team/platform-docs.git";
    write(
        &platform.meta,
        &[(
            "context-hub.yaml",
            &format!("{EXAMPLE_B}  - repo: {docs}\n"),
        )],
    );
    let revised = commit(&platform.meta);
    let refreshed =
        store::lifecycle(&state, HUB_ID, LifecycleAction::Refresh, None, None, None).unwrap();
    assert_eq!(
        refreshed["suggested_members"],
        json!(["git.example.org/team/platform-docs"]),
        "a declined member is not suggested again"
    );
    assert_eq!(refreshed["approved_members"], json!([API_KEY]));
    assert_eq!(
        (
            refreshed["review_required"].as_bool(),
            refreshed["current_revision"].as_str()
        ),
        (Some(true), Some(revised.as_str()))
    );
    let grant = &store::load(&state).unwrap().hubs[HUB_ID];
    assert_eq!(grant.approved_revision, platform.revision);
    assert!(
        grant
            .suggested_members
            .contains_key("git.example.org/team/platform-docs")
    );
    assert!(
        !grant
            .members
            .contains_key("git.example.org/team/platform-docs")
    );
    assert_eq!(
        denied(&deliver(&state, Some(docs), "README.md")),
        "repo_not_approved"
    );
}

#[test]
fn pause_and_untrack_stop_reads_without_deleting_local_content() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    approve(&state, &platform);
    let files = snapshot(&platform.meta);
    assert_eq!(
        deliver(&state, None, "context.md").receipt.outcome,
        "delivered"
    );
    let paused =
        store::lifecycle(&state, HUB_ID, LifecycleAction::Pause, None, None, None).unwrap();
    assert_eq!(
        paused["eligibility"],
        json!({"reads": false, "sync": false, "queue_index": false, "serve_cached": false})
    );
    assert_eq!(denied(&deliver(&state, None, "context.md")), "paused");
    assert!(store::lifecycle(&state, HUB_ID, LifecycleAction::Refresh, None, None, None).is_err());
    store::lifecycle(&state, HUB_ID, LifecycleAction::Resume, None, None, None).unwrap();
    assert_eq!(
        deliver(&state, None, "context.md").receipt.outcome,
        "delivered"
    );
    let untracked =
        store::lifecycle(&state, HUB_ID, LifecycleAction::Untrack, None, None, None).unwrap();
    assert_eq!(untracked["local_content_deleted"], false);
    assert_eq!(denied(&deliver(&state, None, "context.md")), "untracked");
    assert_eq!(
        snapshot(&platform.meta),
        files,
        "no local content was deleted"
    );
    assert_eq!(
        store::load(&state).unwrap().hubs[HUB_ID].lifecycle,
        store::Lifecycle::Untracked
    );
    let shown = serde_json::to_value(preview(&state, &platform.scope).unwrap()).unwrap();
    assert_eq!(
        shown["candidates"][0]["project_id"], HUB_ID,
        "an untracked hub can be reviewed again"
    );
}

#[test]
fn access_loss_stops_sync_and_suppresses_cached_content() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    approve(&state, &platform);
    assert_eq!(
        deliver(&state, None, "context.md").receipt.outcome,
        "delivered"
    );
    let lost = store::lifecycle(
        &state,
        HUB_ID,
        LifecycleAction::AccessLost,
        Some("repository access revoked"),
        Some(API),
        None,
    )
    .unwrap();
    assert_eq!(
        (
            lost["sync_stopped"].as_bool(),
            lost["cached_content_served"].as_bool()
        ),
        (Some(true), Some(false))
    );
    // The objects are still on disk, but revoked content is not served.
    assert!(platform.meta.join("context.md").exists());
    assert_eq!(denied(&deliver(&state, None, "context.md")), "access_lost");
    let error = store::lifecycle(&state, HUB_ID, LifecycleAction::Refresh, None, None, None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("access loss"), "{error}");
    let grant = &store::load(&state).unwrap().hubs[HUB_ID];
    assert_eq!(grant.context_health, ContextHealth::AccessLost);
    let access = grant.access.as_ref().unwrap();
    assert_eq!(
        (access.repo.as_str(), access.reason.as_str()),
        (API_KEY, "repository access revoked")
    );
    assert!(!grant.eligibility().sync && !grant.eligibility().serve_cached);
}

// ------------------------------------------------------------------ delivery

#[test]
fn scoped_delivery_serves_only_approved_entry_points_at_the_approved_revision() {
    let fixture = Fixture::new();
    let state = state(&fixture);
    let platform = platform(&fixture.root);
    approve(&state, &platform);
    // Later edits are not approved content.
    write(&platform.meta, &[("context.md", "# Unreviewed rewrite\n")]);
    commit(&platform.meta);
    let delivery = deliver(&state, None, "./context.md");
    assert_eq!(delivery.content.as_deref(), Some(OVERVIEW));
    let receipt = serde_json::to_value(&delivery.receipt).unwrap();
    assert_eq!(receipt["outcome"], "delivered");
    assert_eq!(receipt["revision"], platform.revision.as_str());
    assert_eq!(receipt["path"], "context.md");
    assert_eq!(receipt["bytes"], OVERVIEW.len());
    assert_eq!(
        receipt["sha256"],
        keel::dispatch::sha256(OVERVIEW.as_bytes()).as_str()
    );
    assert!(
        !receipt.to_string().contains("API spec"),
        "receipts never copy document content"
    );
    assert_eq!(
        deliver(&state, None, "docs/specs/01-api.md")
            .receipt
            .outcome,
        "delivered"
    );
    for (repo, path, reason) in [
        (None, "docs/internal/notes.md", "outside_document_scope"),
        (None, "context-hub.yaml", "outside_document_scope"),
        (
            None,
            "../platform-web/docs/private.md",
            "outside_document_scope",
        ),
        (None, "/etc/passwd", "outside_document_scope"),
        (None, "docs/specs", "not_a_file"),
        (Some(WEB), "docs/private.md", "repo_not_approved"),
        (Some(API), "src/lib.rs", "outside_document_scope"),
    ] {
        let delivery = deliver(&state, repo, path);
        assert_eq!(denied(&delivery), reason, "{repo:?} {path}");
        assert_eq!(
            delivery.receipt.revision.as_deref(),
            Some(platform.revision.as_str())
        );
    }
    let receipt = resolve_agent_context(
        &state,
        &DeliveryRequest {
            project_id: "11111111-2222-4333-8444-555555555555".into(),
            repo: None,
            path: "context.md".into(),
        },
    )
    .unwrap();
    assert_eq!(denied(&receipt), "not_tracked");
    // A narrower re-approval narrows the document scope.
    let narrow = plan_tracking(
        &state,
        PlanRequest {
            owner: OWNER.into(),
            hub_checkout: platform.meta,
            roles: Some(vec![keel::context_hub::Role::Overview]),
            ..PlanRequest::default()
        },
    )
    .unwrap();
    confirm_tracking(&state, &narrow.token, OWNER).unwrap();
    assert_eq!(
        denied(&deliver(&state, None, "docs/specs/01-api.md")),
        "outside_document_scope"
    );
}

// ------------------------------------------------------------------ Studio

#[cfg(feature = "ui")]
#[test]
fn studio_api_runs_the_approval_flow_for_the_local_operator_only() {
    let fixture = Fixture::new();
    let platform = platform(&fixture.root);
    let (mut ui, addr) = fixture.ui(&[], None);
    let host = local(addr);
    let token = token(addr);
    let cookie = format!("keel_token={token}");
    let state_request = |origin: (&str, &str)| {
        request(
            addr,
            "GET",
            "/api/context-hub/state",
            &host,
            &[origin, ("Cookie", &cookie), ("X-Keel-Token", &token)],
            None,
        )
    };
    let state = state_request(("Origin", &format!("http://{host}")));
    assert_eq!(state.code, 200);
    assert_eq!(
        (
            state.body["hubs"].clone(),
            state.body["mcp_exposure"].clone()
        ),
        (json!([]), json!(false))
    );
    let scope = json!({"scope": platform.scope});
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/context-hub/preview",
            &host,
            &[],
            Some(&scope)
        )
        .code,
        403
    );
    let shown = local_post(addr, "/api/context-hub/preview", &token, &scope);
    assert_eq!(shown.code, 200);
    assert_eq!(shown.body["candidates"][0]["project_id"], HUB_ID);
    let plan_body =
        json!({"hub_checkout": platform.meta, "members": [API], "scope": platform.scope});
    let first = local_post(addr, "/api/context-hub/plan", &token, &plan_body);
    assert_eq!(first.code, 200, "{:?}", first.body);
    let cancelled = local_post(
        addr,
        "/api/context-hub/cancel",
        &token,
        &json!({"token": first.body["token"]}),
    );
    assert_eq!(cancelled.body["cancelled"], true);
    let planned = local_post(addr, "/api/context-hub/plan", &token, &plan_body);
    let confirmed = local_post(
        addr,
        "/api/context-hub/confirm",
        &token,
        &json!({"token": planned.body["token"]}),
    );
    assert_eq!(confirmed.code, 200, "{:?}", confirmed.body);
    assert_eq!(confirmed.body["outcome"], "approved");
    let again = local_post(
        addr,
        "/api/context-hub/confirm",
        &token,
        &json!({"token": planned.body["token"]}),
    );
    assert_eq!(again.code, 400);
    assert!(
        again.body["error"]
            .as_str()
            .unwrap()
            .contains("already used")
    );
    let paused = local_post(
        addr,
        "/api/context-hub/lifecycle",
        &token,
        &json!({"project_id": HUB_ID, "action": "pause"}),
    );
    assert_eq!(paused.body["outcome"], "paused");
    let bad_link = local_post(
        addr,
        "/api/context-hub/link-checkout",
        &token,
        &json!({"repo": WEB, "checkout": platform.api}),
    );
    assert_eq!(bad_link.code, 400);
    assert_eq!(
        local_post(addr, "/api/context-hub/unknown", &token, &json!({})).code,
        400
    );
    let state = state_request(("Sec-Fetch-Site", "same-origin"));
    assert_eq!(state.code, 200);
    assert!(state.body["operator"].is_string());
    assert!(state.body["checkout_links"].is_object());
    assert_eq!(state.body["hubs"][0]["lifecycle"], "paused");
    drop(ui.stdin.take());
    assert!(ui.wait().unwrap().success());
}
