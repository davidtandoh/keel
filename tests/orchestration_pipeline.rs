use keel::dispatch::{EnvelopeError, TaskEnvelope, sha256};
use keel::pipeline::{Mechanism, StagePipeline};
use keel::schema;

const FLEET: &str =
    "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n";

#[test]
fn sha256_matches_standard_vectors() {
    assert_eq!(
        sha256(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(
        sha256(b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"),
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
    );
}

#[test]
fn registry_resolves_defaults_and_custom_commands() {
    let fleet = schema::parse(&format!(
        "{FLEET}harnesses:\n  example: {{command: [example, run], provider: kiro, prompt_flag: '--input'}}\n  opencode: {{command: [opencode, run], provider: opencode-go}}\n"
    ))
    .unwrap();
    for name in ["agy", "opencode", "claude", "codex", "kiro", "grok"] {
        assert_eq!(fleet.resolve_harness(name).unwrap().command[0], name);
    }
    assert_eq!(
        fleet.resolve_harness("example").unwrap().command,
        ["example", "run"]
    );
    assert!(fleet.resolve_harness("missing").is_none());
    for (harness, provider) in [
        ("claude", "claude"),
        ("codex", "codex"),
        ("kiro", "kiro"),
        ("agy", "agy"),
        ("grok", "grok"),
        ("opencode", "opencode-go"),
        ("example", "kiro"),
    ] {
        let definition = keel::dispatch::resolve_harness(&fleet, harness).unwrap();
        assert_eq!(definition.provider.as_deref(), Some(provider), "{harness}");
    }
    let defaults = schema::parse(FLEET).unwrap();
    assert_eq!(
        keel::dispatch::resolve_harness(&defaults, "opencode"),
        Err("unknown_provider")
    );
}

#[test]
fn built_in_pipelines_validate() {
    let fleet = schema::parse(FLEET).unwrap();
    for mechanism in Mechanism::PRESETS {
        StagePipeline::resolve(mechanism, Some(&fleet), None)
            .unwrap()
            .validate()
            .unwrap();
    }
}

#[test]
fn markdown_digest_covers_exact_body_bytes() {
    let body = b"# Build\r\n\r\n  Keep whitespace.\r\n";
    let mut bytes = format!(
        "---\r\nschema_version: 1\r\nenvelope_id: demo\r\nrepo: .\r\nspec_sha256: {}\r\nacceptance_criteria: [Keep whitespace]\r\nwrite_scope: [src/**]\r\npreservation_globs: []\r\npriority: P1\r\npattern: verbatim_handoff\r\norigin: cli\r\n---\r\n",
        sha256(body)
    )
    .into_bytes();
    let frontmatter = std::str::from_utf8(&bytes).unwrap();
    for field in ["spec_path: external.md", "spec_path: null"] {
        let with_path = frontmatter.replace("repo: .", &format!("repo: .\r\n{field}"));
        let with_path = [with_path.as_bytes(), body].concat();
        assert!(matches!(
            TaskEnvelope::markdown(&with_path),
            Err(EnvelopeError::InvalidEnvelope)
        ));
    }
    bytes.extend(body);
    assert_eq!(TaskEnvelope::markdown(&bytes).unwrap().1, body);
    bytes.push(b' ');
    assert!(matches!(
        TaskEnvelope::markdown(&bytes),
        Err(EnvelopeError::EnvelopeTampered)
    ));
}

use keel::pipeline::{
    Effect, Event, Gate, GateAdapter, GateContext, GateOutcome, PatternInputs, PatternProfile,
    Phase, State, Work, detect_project_verify,
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "keel-pipeline-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root.canonicalize().unwrap());
        fs::create_dir(fixture.0.join("bin")).unwrap();
        fs::create_dir(fixture.0.join(".codex-test")).unwrap();
        fixture
    }

    fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.0.join(path), bytes).unwrap();
    }

    fn script(&self, path: &str, script: &str) -> String {
        self.write(path, format!("#!/bin/sh\nset -eu\n{script}\n"));
        let path = self.0.join(path);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path.to_str().unwrap().into()
    }

    fn run(&self, args: &[&str], success: bool) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .env_clear()
            .env("HOME", &self.0)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.0.join("bin").display()),
            )
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "{args:?}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn metrics(&self, workers: u32, swap: u64) {
        self.metrics_with_pressure(workers, swap, 0);
    }

    fn metrics_with_pressure(&self, workers: u32, swap: u64, psi: u8) {
        self.write("metrics", format!(
            "hostname\tfixture\nos\tLinux\narch\tx86_64\nram_total_bytes\t17179869184\nram_used_bytes\t8589934592\nfree_disk_bytes\t1073741824000\nload_1m\t0.1\ncpu_cores\t8\nactive_workers\t{workers}\npsi_some_avg10\t{psi}\nswap_used_bytes\t{swap}\n"
        ));
    }

    fn fleet(&self, preempt: bool) {
        self.write("fleet.yaml", format!(
            "{FLEET}agent_profiles:\n  - {{id: main, harness: codex, label: Main, config_dir: '~/.codex-test'}}\nci_budget: {{skip_ci_active: {preempt}}}\nharnesses:\n  demo: {{command: [demo, run], provider: codex}}\n"
        ));
    }

    fn probe(&self, percentage: u8, stale: bool) {
        self.script("bin/quota-axi", &format!(
            "printf '%s\\n' '{{\"providers\":[{{\"provider\":\"codex\",\"state\":{{\"status\":\"fresh\",\"stale\":{stale}}},\"windows\":[{{\"percentRemaining\":{percentage}}}]}}]}}'"
        ));
    }

    fn envelope(&self, origin: &str, priority: &str) {
        self.write("spec.md", b"# Original\n");
        self.write("task.json", serde_json::to_vec(&json!({
            "schema_version": 1, "envelope_id": "task", "repo": ".", "spec_path": "spec.md",
            "spec_sha256": sha256(b"# Original\n"), "acceptance_criteria": ["Keep this  exact."],
            "write_scope": ["src/**"], "preservation_globs": [".keel/**"], "priority": priority,
            "pattern": "builder_verifier", "origin": origin, "harness": "demo"
        })).unwrap());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn dispatch_cli_applies_only_eligible_envelopes_with_origin_parity() {
    let f = Fixture::new();
    f.script(
        "bin/sh",
        r#"case "$2" in *active_workers*) cat "$HOME/metrics" ;; *) exec /bin/sh "$@" ;; esac"#,
    );
    let args = [
        "dispatch",
        "--envelope",
        "task.json",
        "--config",
        "fleet.yaml",
        "--json",
    ];
    for (workers, swap, quota, stale, preempt, priority, reason) in [
        (
            0,
            (1_u64 << 30) + 1,
            80,
            false,
            false,
            "P2",
            "governor_yellow",
        ),
        (0, 1_u64 << 40, 80, false, true, "P2", "governor_red"),
        (0, 0, 39, false, true, "P2", "quota floor"),
        (0, 1_u64 << 40, 80, false, false, "P1", "governor_red"),
        (8, 0, 80, false, false, "P1", "worker_cap_reached"),
        (0, 0, 39, false, false, "P1", "quota floor"),
        (0, 0, 90, true, false, "P1", "quota floor"),
        (0, 0, 101, false, false, "P1", "quota floor"),
        (0, 0, 80, false, true, "P2", "preempted_ci_budget"),
        (0, 0, 80, false, true, "P3", "preempted_ci_budget"),
    ] {
        let psi = match reason {
            "governor_yellow" => 10,
            "governor_red" => 25,
            _ => 0,
        };
        f.metrics_with_pressure(workers, swap, psi);
        f.probe(quota, stale);
        f.fleet(preempt);
        let mut prior = None;
        for origin in ["firstmate", "cli", "ui"] {
            f.envelope(origin, priority);
            let mut receipt = f.run(&args, false);
            assert_eq!(receipt["origin"], origin, "{receipt}");
            assert!(
                receipt["admission"].to_string().contains(reason),
                "{receipt}"
            );
            receipt.as_object_mut().unwrap().remove("origin");
            assert!(prior.as_ref().is_none_or(|value| *value == receipt));
            prior = Some(receipt);
        }
    }
    assert!(!f.0.join(".keel").exists());
    f.envelope("cli", "P1");
    // Native pressure is quiet, so even a very large swap reading cannot hold dispatch.
    f.metrics(0, 1_u64 << 40);
    let dry = f.run(&args, true);
    assert_eq!(dry["applied"], false);
    assert_eq!(dry["harness"]["command"], json!(["demo", "run"]));
    assert!(!f.0.join(".keel").exists());

    let applied = f.run(&[args.as_slice(), &["--apply"]].concat(), true);
    assert_eq!(applied["applied"], true);
    let ledger = fs::read_to_string(f.0.join(".keel/events.jsonl")).unwrap();
    assert_eq!(
        ledger,
        format!("{}\n", serde_json::to_string(&applied).unwrap())
    );

    f.write("spec.md", b"# Altered\n");
    assert_eq!(f.run(&args, false)["code"], "EnvelopeTampered");
    assert_eq!(
        fs::read_to_string(f.0.join(".keel/events.jsonl")).unwrap(),
        ledger
    );
    f.write("task.json", vec![b'x'; keel::dispatch::MAX_SPEC_BYTES + 1]);
    assert!(
        f.run(&args, false)["error"]
            .as_str()
            .unwrap()
            .contains("2 MiB")
    );
}

#[test]
fn legacy_dispatch_arguments_are_rejected_before_launch() {
    let f = Fixture::new();
    for args in [
        &["dispatch", "--agent", "codex", "--apply"][..],
        &["dispatch", "--agent=codex", "--apply"][..],
        &["dispatch-job", "--agent", "codex", "--apply"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(args)
            .env("HOME", &f.0)
            .current_dir(&f.0)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(!f.0.join(".keel").exists());
    }
}

#[test]
fn dispatch_rejects_unrelated_quota_and_unknown_providers() {
    let f = Fixture::new();
    f.write("fleet.yaml", format!(
        "{FLEET}agent_profiles:\n  - {{id: main, harness: codex, label: Main, config_dir: '~/.codex-test'}}\nharnesses:\n  demo: {{command: [demo]}}\n  opencode: {{command: [opencode, run], provider: codex}}\n  invalid: {{command: [demo], provider: unknown}}\n"
    ));
    f.metrics(0, 0);
    f.probe(80, false);
    f.script(
        "bin/sh",
        r#"case "$2" in *active_workers*) cat "$HOME/metrics" ;; *) exec /bin/sh "$@" ;; esac"#,
    );
    f.envelope("cli", "P1");
    let mut task: Value =
        serde_json::from_slice(&fs::read(f.0.join("task.json")).unwrap()).unwrap();
    let args = [
        "dispatch",
        "--envelope",
        "task.json",
        "--config",
        "fleet.yaml",
    ];
    for (harness, reason) in [
        ("agy", "admission_denied"),
        ("kiro", "admission_denied"),
        ("grok", "admission_denied"),
        ("claude", "admission_denied"),
        ("demo", "unknown_provider"),
        ("invalid", "unknown_provider"),
        ("missing", "unknown_harness"),
    ] {
        task["harness"] = json!(harness);
        f.write("task.json", serde_json::to_vec(&task).unwrap());
        let receipt = f.run(&args, false);
        assert_eq!(receipt["reason"], reason, "{harness}: {receipt}");
        assert!(receipt["admission"]["provider"].is_null());
    }
    task["harness"] = json!("opencode");
    f.write("task.json", serde_json::to_vec(&task).unwrap());
    assert_eq!(f.run(&args, true)["admission"]["provider"], "codex");
}

#[test]
fn relative_repo_uses_envelope_directory_and_spec_stays_inside_repo() {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("tasks/project")).unwrap();
    f.envelope("cli", "P1");
    let mut task: Value =
        serde_json::from_slice(&fs::read(f.0.join("task.json")).unwrap()).unwrap();
    task["repo"] = json!("project");
    let path = f.0.join("tasks/task.json");
    let write_task = |task: &Value| f.write("tasks/task.json", serde_json::to_vec(task).unwrap());
    write_task(&task);
    f.write("tasks/project/spec.md", b"# Original\n");
    assert_eq!(
        TaskEnvelope::load(&path, false).unwrap().repo,
        f.0.join("tasks/project")
    );

    task["spec_path"] = json!("../spec.md");
    write_task(&task);
    assert_eq!(
        TaskEnvelope::load(&path, false),
        Err(EnvelopeError::InvalidEnvelope)
    );

    std::os::unix::fs::symlink("../../spec.md", f.0.join("tasks/project/link.md")).unwrap();
    task["spec_path"] = json!("link.md");
    write_task(&task);
    assert_eq!(
        TaskEnvelope::load(&path, false),
        Err(EnvelopeError::EnvelopeTampered)
    );

    std::os::unix::fs::symlink("..", f.0.join("tasks/project/linked-dir")).unwrap();
    task["spec_path"] = json!("linked-dir/project/spec.md");
    write_task(&task);
    assert_eq!(
        TaskEnvelope::load(&path, false),
        Err(EnvelopeError::EnvelopeTampered)
    );
}

#[test]
fn dispatch_accepts_markdown_positionally() {
    let f = Fixture::new();
    f.fleet(true);
    f.metrics(0, 0);
    f.probe(80, false);
    f.script(
        "bin/sh",
        r#"case "$2" in *active_workers*) cat "$HOME/metrics" ;; *) exec /bin/sh "$@" ;; esac"#,
    );
    let body = "# Exact body\n";
    f.write("task.md", format!(
        "---\nschema_version: 1\nenvelope_id: demo\nrepo: .\nspec_sha256: {}\nacceptance_criteria:\n  - |\n    Preserve these\n    lines.\nwrite_scope: [src/**]\npreservation_globs: []\npriority: P2\npattern: verbatim_handoff\norigin: cli\n---\n{body}",
        sha256(body.as_bytes())
    ));
    let markdown = fs::read_to_string(f.0.join("task.md")).unwrap();
    fs::create_dir_all(f.0.join("tasks/project")).unwrap();
    let markdown = markdown.replace("repo: .", "repo: project");
    f.write("tasks/task.md", &markdown);
    assert_eq!(
        TaskEnvelope::load(&f.0.join("tasks/task.md"), true)
            .unwrap()
            .repo,
        f.0.join("tasks/project")
    );
    let mut prior = None;
    for origin in ["firstmate", "cli", "ui"] {
        f.write(
            "tasks/task.md",
            markdown.replace("origin: cli", &format!("origin: {origin}")),
        );
        let mut receipt = f.run(
            &["dispatch", "tasks/task.md", "--config", "fleet.yaml"],
            false,
        );
        assert_eq!(receipt["admission"]["reason"], "preempted_ci_budget");
        assert_eq!(
            receipt.as_object_mut().unwrap().remove("origin").unwrap(),
            origin
        );
        assert!(prior.as_ref().is_none_or(|value| *value == receipt));
        prior = Some(receipt);
    }
}

fn pipeline(pattern: &str, extra: &str) -> StagePipeline {
    StagePipeline::parse(&format!(
        "name: custom\nstages:\n  - id: test\n    pattern: {pattern}\n{extra}    gate: {{type: command, run: [/bin/true]}}\n"
    ))
    .unwrap()
}

fn inputs() -> PatternInputs {
    PatternInputs {
        profiles: vec![
            PatternProfile {
                id: "claude".into(),
                vendor: "anthropic".into(),
            },
            PatternProfile {
                id: "codex".into(),
                vendor: "openai".into(),
            },
        ],
        lanes: vec![vec!["src".into()], vec!["tests".into()]],
    }
}

#[test]
fn builder_requires_an_opposite_vendor_and_reverifies_before_review() {
    let pipeline = pipeline("builder_verifier", "");
    let input = inputs();
    let (state, effects) = pipeline
        .step(State::default(), Event::Start, &input)
        .unwrap();
    assert_eq!(effects, [Effect::VerifySpec]);
    assert!(
        pipeline
            .step(
                state.clone(),
                Event::SpecVerified,
                &PatternInputs::default()
            )
            .is_err()
    );
    let mut same_vendor = inputs();
    same_vendor.profiles[1] = PatternProfile {
        id: "claude-secondary".into(),
        vendor: "anthropic".into(),
    };
    assert!(
        pipeline
            .step(state.clone(), Event::SpecVerified, &same_vendor)
            .is_err()
    );
    same_vendor.profiles.push(input.profiles[1].clone());
    let input = same_vendor;
    let (state, effects) = pipeline.step(state, Event::SpecVerified, &input).unwrap();
    assert_eq!(
        effects,
        [Effect::Run(vec![Work::Builder {
            profile: input.profiles[0].clone()
        }])]
    );
    let (state, effects) = pipeline.step(state, Event::WorkFinished, &input).unwrap();
    assert_eq!(effects, [Effect::VerifySpec]);
    let (tampered, _) = pipeline
        .step(state.clone(), Event::SpecTampered, &input)
        .unwrap();
    assert_eq!(tampered.phase(), Phase::AwaitingHuman);
    assert!(
        pipeline
            .step(tampered, Event::OperatorApproved, &input)
            .is_err()
    );
    let (state, effects) = pipeline.step(state, Event::SpecVerified, &input).unwrap();
    assert_eq!(
        effects,
        [Effect::Run(vec![Work::Verifier {
            profile: input.profiles[2].clone()
        }])]
    );
    assert_eq!(
        pipeline.step(state, Event::WorkFinished, &input).unwrap().1,
        [Effect::EvaluateGate]
    );
}

#[test]
fn fan_out_patterns_require_their_aggregation_step() {
    let input = inputs();
    for (pattern, count, combine, result) in [
        (
            "parallel_lanes",
            2,
            Effect::CheckLaneConflicts,
            Event::ConflictsChecked,
        ),
        (
            "best_of_n",
            2,
            Effect::EvaluateCandidates,
            Event::CandidatesScored(vec![1, 2]),
        ),
        (
            "model_council",
            2,
            Effect::SynthesizeCouncil,
            Event::CouncilSynthesized,
        ),
        (
            "specialist_reviewers",
            4,
            Effect::FreezeFindings,
            Event::FindingsFrozen { unresolved_high: 0 },
        ),
    ] {
        let pipeline = pipeline(pattern, "");
        let (state, _) = pipeline
            .step(State::default(), Event::Start, &input)
            .unwrap();
        let (state, effects) = pipeline.step(state, Event::SpecVerified, &input).unwrap();
        assert!(matches!(&effects[..], [Effect::Run(work)] if work.len() == count));
        let (state, effects) = pipeline.step(state, Event::WorkFinished, &input).unwrap();
        assert_eq!(effects, [combine]);
        if pattern == "specialist_reviewers" {
            let (waiting, effects) = pipeline
                .step(
                    state.clone(),
                    Event::FindingsFrozen { unresolved_high: 1 },
                    &input,
                )
                .unwrap();
            assert_eq!(waiting.phase(), Phase::AwaitingHuman);
            assert_eq!(effects, [Effect::NotifyOperator]);
            assert!(
                pipeline
                    .step(waiting, Event::OperatorApproved, &input)
                    .is_err()
            );
        }
        let (state, effects) = pipeline.step(state, result, &input).unwrap();
        let (state, effects) = if pattern == "best_of_n" {
            assert_eq!(effects, [Effect::PresentRanking(vec![1, 0])]);
            pipeline
                .step(state, Event::WinnerSelected(1), &input)
                .unwrap()
        } else {
            (state, effects)
        };
        assert_eq!(effects, [Effect::EvaluateGate]);
        let (state, _) = pipeline
            .step(state, Event::GateFinished(GateOutcome::Passed), &input)
            .unwrap();
        assert_eq!(state.phase(), Phase::Complete);
    }
}

#[test]
fn super_team_composes_patterns_and_opens_retry_circuit() {
    let pipeline = pipeline(
        "super_team",
        "    patterns: [verbatim_handoff, parallel_lanes]\n",
    );
    let input = inputs();
    let (mut state, _) = pipeline
        .step(State::default(), Event::Start, &input)
        .unwrap();
    for failure in 1..=3 {
        let (handoff, effects) = pipeline.step(state, Event::SpecVerified, &input).unwrap();
        assert_eq!(effects, [Effect::Run(vec![Work::Handoff])]);
        let (next, effects) = pipeline.step(handoff, Event::WorkFinished, &input).unwrap();
        assert_eq!(effects, [Effect::VerifySpec]);
        let (lanes, _) = pipeline.step(next, Event::SpecVerified, &input).unwrap();
        (state, _) = pipeline.step(lanes, Event::Failed, &input).unwrap();
        assert_eq!(state.failures(), failure);
    }
    assert_eq!(state.phase(), Phase::AwaitingHuman);
    assert!(
        pipeline
            .step(state.clone(), Event::OperatorApproved, &input)
            .is_err()
    );
    let (state, effects) = pipeline
        .step(state, Event::RetryAuthorized, &input)
        .unwrap();
    assert_eq!(state.failures(), 0);
    assert_eq!(effects, [Effect::VerifySpec]);
}

#[test]
fn custom_and_runtime_bounds_fail_closed() {
    let valid = "name: custom\nstages: [{id: build, pattern: parallel_lanes, gate: {type: command, run: [/bin/true]}}]\n";
    for invalid in [
        "max_stages: 17",
        "max_parallel_lanes: 7",
        "best_of_n: 5",
        "best_of_n: 1",
        "max_stage_retries: 4",
        "unknown_field: true",
        "name: duplicate",
    ] {
        assert!(
            StagePipeline::parse(&format!("{valid}{invalid}\n")).is_err(),
            "{invalid}"
        );
    }
    let pipeline = StagePipeline::parse(valid).unwrap();
    let mut input = inputs();
    let (state, _) = pipeline
        .step(State::default(), Event::Start, &input)
        .unwrap();
    input.lanes.push(vec!["src/nested".into()]);
    assert!(
        pipeline
            .step(state.clone(), Event::SpecVerified, &input)
            .is_err()
    );
    input.lanes = (0..7)
        .map(|index| vec![format!("lane{index}").into()])
        .collect();
    assert!(pipeline.step(state, Event::SpecVerified, &input).is_err());

    let f = Fixture::new();
    f.write(
        "fleet.yaml",
        format!(
            "{FLEET}pipeline:\n{}",
            valid
                .lines()
                .map(|line| format!("  {line}\n"))
                .collect::<String>()
        ),
    );
    assert_eq!(
        f.run(&["pipeline", "presets", "--json"], true)
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let command = [
        "pipeline",
        "inspect",
        "custom",
        "--config",
        "fleet.yaml",
        "--json",
    ];
    assert_eq!(
        f.run(&command, true)["stages"][0]["pattern"],
        "parallel_lanes"
    );
    fs::create_dir(f.0.join(".keel")).unwrap();
    f.write(
        ".keel/pipeline.yaml",
        valid.replace("parallel_lanes", "verbatim_handoff"),
    );
    assert_eq!(
        f.run(&command, true)["stages"][0]["pattern"],
        "parallel_lanes"
    );
    assert!(StagePipeline::resolve(Mechanism::KeelNative, None, Some(&f.0)).is_err());
}

#[test]
fn gate_adapters_record_canonical_receipts_and_guard_merges() {
    let f = Fixture::new();
    f.write("review.html", "<p>Review</p>");
    let publisher = [f.script("bin/publish", r#"test "$*" = '-- review.html'"#)];
    let validation = [f.script(
        "bin/validate",
        r#"
test "$*" = '--open-pr --merge-authority human_only'
printf '%s\n' 'diagnostic only' >&2
printf '%s\n' '{"passed":true,"merged":false,"pr_url":"https://forge.example/repo/pull/1"}'
"#,
    )];
    let context = GateContext {
        repo: &f.0,
        validation: Some(&validation),
        artifact_publish: Some(&publisher),
        review_artifact: Some(Path::new("review.html")),
        verify_cmd: None,
    };
    for (gate, outcome) in [
        (
            "{type: command, run: [/bin/sh, -c, 'printf ready']}",
            GateOutcome::Passed,
        ),
        (
            "{type: validation, open_pr: true, merge_authority: human_only}",
            GateOutcome::Passed,
        ),
        (
            "{type: artifact_review, publish_html: true, require_owner_signoff: true}",
            GateOutcome::AwaitingHuman,
        ),
        (
            "{type: human_approval, artifact: review.html}",
            GateOutcome::AwaitingHuman,
        ),
    ] {
        let gate: Gate = serde_yaml_ng::from_str(gate).unwrap();
        let receipt = gate.evaluate("check", &context).unwrap();
        assert_eq!(receipt.outcome, outcome, "{receipt:?}");
        receipt.record(&f.0).unwrap();
    }
    let ledger = fs::read_to_string(f.0.join(".keel/events.jsonl")).unwrap();
    assert_eq!(ledger.lines().count(), 4);
    for line in ledger.lines() {
        let data: Value = serde_json::from_str(line).unwrap();
        assert_eq!(data["event"], "stage_gate");
        assert_eq!(data["stage_id"], "check");
        assert_eq!(serde_json::to_string(&data).unwrap(), line);
    }
    f.write(".keel/events.jsonl", b"torn");
    let gate: Gate = serde_yaml_ng::from_str("{type: human_approval}").unwrap();
    assert!(
        gate.evaluate("check", &context)
            .unwrap()
            .record(&f.0)
            .is_err()
    );
    assert_eq!(fs::read(f.0.join(".keel/events.jsonl")).unwrap(), b"torn");
    assert!(
        serde_yaml_ng::from_str::<Gate>("{type: validation, merge_authority: automated}").is_err()
    );
    f.script(
        "bin/validate",
        r#"printf '%s\n' '{"passed":true,"merged":true}'"#,
    );
    let gate: Gate = serde_yaml_ng::from_str("{type: validation}").unwrap();
    assert_eq!(
        gate.evaluate("check", &context).unwrap().reason,
        "human_only_merge_violation"
    );
}

#[test]
fn earlier_gate_names_and_mechanism_ids_still_parse() {
    for (old, new) in [("no_mistakes", "validation"), ("lavish", "artifact_review")] {
        let gate: Gate = serde_yaml_ng::from_str(&format!("{{type: {old}}}")).unwrap();
        assert_eq!(serde_json::to_value(gate).unwrap()["type"], new);
    }
    for mechanism in Mechanism::PRESETS {
        let pipeline = StagePipeline::resolve(mechanism, None, None).unwrap();
        assert!(mechanism.matches(&pipeline.name));
        assert!(mechanism.matches(serde_json::to_value(mechanism).unwrap().as_str().unwrap()));
        assert!(!mechanism.matches("unknown"));
        let yaml = serde_yaml_ng::to_string(&pipeline).unwrap();
        assert!(!yaml.contains("cargo"), "{yaml}");
    }
}

#[test]
fn project_verify_prefers_the_configured_command_then_detects_one() {
    let f = Fixture::new();
    let repo = f.0.join("project");
    fs::create_dir(&repo).unwrap();
    let detect = || detect_project_verify(&repo).map(|argv| argv.join(" "));
    assert_eq!(
        detect().unwrap_err(),
        "project_verify_unconfigured_configure_verify_cmd"
    );
    let write = |name: &str, body: &str| fs::write(repo.join(name), body).unwrap();
    write(
        "package.json",
        r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
    );
    assert!(detect().is_err());
    write("package.json", r#"{"scripts":{"test":"vitest"}}"#);
    assert_eq!(detect().unwrap(), "npm run test");
    write("pnpm-lock.yaml", "");
    assert_eq!(detect().unwrap(), "pnpm run test");
    write("Cargo.toml", "");
    assert_eq!(
        detect().unwrap_err(),
        "project_verify_ambiguous_configure_verify_cmd"
    );
    write("Makefile", "check := 1\ntest: build\n");
    assert_eq!(detect().unwrap(), "make test");
    for name in ["package.json", "pnpm-lock.yaml", "Makefile"] {
        fs::remove_file(repo.join(name)).unwrap();
    }
    assert_eq!(detect().unwrap(), "cargo test");
    write("Cargo.lock", "");
    assert_eq!(detect().unwrap(), "cargo test --locked");
    for name in ["Cargo.toml", "Cargo.lock"] {
        fs::remove_file(repo.join(name)).unwrap();
    }
    write("pyproject.toml", "");
    assert_eq!(detect().unwrap(), "python3 -m pytest");
    fs::remove_file(repo.join("pyproject.toml")).unwrap();

    let gate: Gate = serde_yaml_ng::from_str("{type: project_verify}").unwrap();
    let mut context = GateContext {
        repo: &repo,
        validation: None,
        artifact_publish: None,
        review_artifact: None,
        verify_cmd: None,
    };
    let receipt = gate.evaluate("check", &context).unwrap();
    assert_eq!(receipt.outcome, GateOutcome::Failed);
    assert_eq!(
        receipt.reason,
        "project_verify_unconfigured_configure_verify_cmd"
    );
    context.verify_cmd = Some("test -d . && printf verified");
    let receipt = gate.evaluate("check", &context).unwrap();
    assert_eq!(receipt.outcome, GateOutcome::Passed, "{receipt:?}");
    context.verify_cmd = Some("exit 3");
    assert_eq!(gate.evaluate("check", &context).unwrap().exit_code, Some(3));
}

#[test]
fn command_gate_limits_output_and_kills_timed_out_group() {
    let f = Fixture::new();
    let context = GateContext {
        repo: &f.0,
        validation: None,
        artifact_publish: None,
        review_artifact: None,
        verify_cmd: None,
    };
    let cap = Gate::Command {
        run: [
            "/bin/sh",
            "-c",
            "head -c 150000 /dev/zero; head -c 150000 /dev/zero >&2",
        ]
        .map(str::to_owned)
        .to_vec(),
        timeout_secs: 5,
    };
    assert_eq!(
        cap.evaluate("check", &context).unwrap().reason,
        "command_output_limit"
    );
    let timeout = Gate::Command {
        run: ["/bin/sh", "-c", "trap '' TERM; exec /bin/sleep 60"]
            .map(str::to_owned)
            .to_vec(),
        timeout_secs: 1,
    };
    assert_eq!(
        timeout.evaluate("check", &context).unwrap().reason,
        "command_timed_out"
    );
}

#[test]
fn human_gate_requires_explicit_approval() {
    let pipeline = StagePipeline::parse("name: custom\nstages: [{id: spec, pattern: verbatim_handoff, gate: {type: human_approval}}]").unwrap();
    let input = inputs();
    let (state, _) = pipeline
        .step(State::default(), Event::Start, &input)
        .unwrap();
    let (state, _) = pipeline.step(state, Event::SpecVerified, &input).unwrap();
    let (state, _) = pipeline.step(state, Event::WorkFinished, &input).unwrap();
    assert!(
        pipeline
            .step(
                state.clone(),
                Event::GateFinished(GateOutcome::Passed),
                &input
            )
            .is_err()
    );
    let (state, effects) = pipeline
        .step(
            state,
            Event::GateFinished(GateOutcome::AwaitingHuman),
            &input,
        )
        .unwrap();
    assert_eq!(effects, [Effect::NotifyOperator]);
    assert_eq!(
        pipeline
            .step(state, Event::OperatorApproved, &input)
            .unwrap()
            .0
            .phase(),
        Phase::Complete
    );
}
