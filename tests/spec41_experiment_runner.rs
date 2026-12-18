//! Spec 41 offline contract: a local repository, a stub agent and a fixed verifier.
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Result, bail};
use keel::dispatch::sha256;
use keel::experiment::runner::{ExecutionContext, ReadinessCheck, component_digest};
use keel::proposals::{ExperimentDecision, ExperimentEvidence, create_experiment_proposal};
use keel::{benchmark, experiment};
use serde_json::{Value, json};

const SKILL: &str = "# Design skill\nWrite the answer.\n";
const POLICY: &str = "# Policy\nStay in the worktree.\n";
/// Records what the attempt can see, and solves the task only with the skill.
const AGENT: &str = r#"#!/bin/sh
log="@LOG@/$KEEL_EXPERIMENT_ARM-$$"
env > "$log.env"
ls "$CLAUDE_CONFIG_DIR/skills" "$CODEX_HOME/skills" "$XDG_CONFIG_HOME/agents/skills" > "$log.skills"
cat "$HOME/.keel-arm-manifest.json" > "$log.manifest"
pwd > "$log.pwd"
if [ -f "$CLAUDE_CONFIG_DIR/skills/design-skill/SKILL.md" ]; then echo ok > answer.txt; fi
"#;

struct Fixture {
    root: PathBuf,
    commit: String,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "keel-spec41-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for dir in ["repo/scripts", "log", "state"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let mut f = Self {
            root,
            commit: String::new(),
        };
        f.script(
            "repo/scripts/verify.sh",
            "#!/bin/sh\necho checked\n[ \"$(cat answer.txt)\" = ok ]\n",
        );
        f.write("repo/answer.txt", "todo\n");
        f.write("skill.md", SKILL);
        f.write("policy.md", POLICY);
        f.agent("");
        f.git(&["init", "--quiet"]);
        f.git(&["add", "."]);
        f.git(&["commit", "--quiet", "-m", "fixture"]);
        f.commit = f.git(&["rev-parse", "HEAD"]);
        f
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }

    fn script(&self, name: &str, text: &str) {
        self.write(name, text);
        fs::set_permissions(self.path(name), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn agent(&self, extra: &str) {
        let log = self.path("log");
        let text = format!("{AGENT}{extra}\n").replace("@LOG@", log.to_str().unwrap());
        self.script("agent.sh", &text);
    }

    fn git(&self, args: &[&str]) -> String {
        let run = Command::new("git")
            .arg("-C")
            .arg(self.path("repo"))
            .args(["-c", "user.name=fixture", "-c", "user.email=f@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(run.status.success(), "{run:?}");
        String::from_utf8(run.stdout).unwrap().trim().to_owned()
    }

    fn runner(&self) -> Value {
        json!({
            "repo_ref": {"path": self.path("repo"), "commit": self.commit},
            "prompt": "Write the answer.",
            "verifier": ["./scripts/verify.sh"],
            "agent_command": [self.path("agent.sh")],
        })
    }

    fn case(&self) -> Value {
        let mut case = self.runner();
        let more = json!({
            "frozen_case_sha256": "a".repeat(64),
            "required": [{"id": "policy", "sha256": sha256(POLICY.as_bytes())}],
            "optional": [{"id": "design-skill", "sha256": sha256(SKILL.as_bytes())}],
            "vary": "design-skill", "seed": 42, "pairs": 3,
            "max_microdollars_per_attempt": 1000, "l0_lines_saved": 12,
            // Relative sources start at the descriptor's directory.
            "components": {"policy": "policy.md", "design-skill": self.path("skill.md")},
        });
        for (key, value) in more.as_object().unwrap() {
            case[key] = value.clone();
        }
        case
    }

    fn suite(&self) -> Value {
        let side = |model: &str, policy: &str| {
            json!({"provider": "example", "model_revision": model, "harness_build": "stub-1",
                "effort_policy_sha256": sha256(policy.as_bytes())})
        };
        let mut spec = self.runner();
        spec["components"] =
            json!({"policy": self.path("policy.md"), "design-skill": self.path("skill.md")});
        json!({
            "version": 1, "synthetic": true, "seed": 7, "pairs": 3,
            "max_microdollars_per_attempt": 1000,
            "baseline": side("model-a", POLICY), "challenger": side("model-b", SKILL),
            "cases": [{"id": "answer", "sha256": "b".repeat(64)}],
            "case_specs": {"answer": spec},
        })
    }

    fn context<'a>(&self, ready: impl Fn() -> Result<ReadinessCheck> + 'a) -> ExecutionContext<'a> {
        ExecutionContext {
            state_dir: self.path("state"),
            check_readiness: Box::new(ready),
            redact: Box::new(|text| text.replace("fixture-token", "[REDACTED]")),
        }
    }

    fn run(&self, case: &Value, ctx: Option<&ExecutionContext<'_>>, apply: bool) -> Result<Value> {
        self.write("case.json", &case.to_string());
        let mut out = Vec::new();
        let code = experiment::Command::Run {
            case: self.path("case.json"),
            out: Some(self.path("results.json")),
            score_out: Some(self.path("score.json")),
            apply,
            dry_run: !apply,
            json: true,
        }
        .run_with_context(ctx, &mut out)?;
        receipt(code, &out)
    }

    fn run_suite(&self, suite: &Value) -> Result<Value> {
        self.write("suite.json", &suite.to_string());
        let mut out = Vec::new();
        let code = benchmark::Command::Run {
            suite: self.path("suite.json"),
            out: Some(self.path("results.json")),
            score_out: Some(self.path("score.json")),
            apply: true,
            dry_run: false,
            json: true,
        }
        .run_with_context(Some(&self.context(green)), &mut out)?;
        receipt(code, &out)
    }

    fn apply(&self, case: &Value) -> Value {
        self.run(case, Some(&self.context(green)), true).unwrap()
    }

    fn refused(&self, case: &Value, reason: &str) {
        let error = self
            .run(case, Some(&self.context(green)), true)
            .unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
        self.assert_untouched();
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_slice(&fs::read(self.path(name)).unwrap()).unwrap()
    }

    fn logs(&self, arm: &str, kind: &str) -> Vec<String> {
        fs::read_dir(self.path("log"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_str().unwrap();
                name.starts_with(&format!("{arm}-")) && name.ends_with(kind)
            })
            .map(|path| fs::read_to_string(path).unwrap())
            .collect()
    }

    /// No worker started and no evidence was written.
    fn assert_untouched(&self) {
        assert_eq!(fs::read_dir(self.path("log")).unwrap().count(), 0);
        assert!(!self.path("results.json").exists());
        assert!(!self.path("score.json").exists());
        self.assert_clean();
    }

    fn assert_clean(&self) {
        let scratch = self.path("state/experiment-tmp");
        if scratch.exists() {
            assert_eq!(fs::read_dir(scratch).unwrap().count(), 0);
        }
        assert_eq!(self.git(&["worktree", "list"]).lines().count(), 1);
        assert_eq!(self.git(&["status", "--porcelain"]), "");
    }

    fn propose(&self, decision: ExperimentDecision, apply: bool) -> Value {
        create_experiment_proposal(
            &self.path("proposals"),
            None,
            decision,
            "design-skill",
            ExperimentEvidence::Case {
                case_path: &self.path("case.json"),
                score_path: &self.path("score.json"),
            },
            12,
            apply,
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A run that stopped early must also fail its exit code.
fn receipt(code: ExitCode, out: &[u8]) -> Result<Value> {
    let receipt: Value = serde_json::from_slice(out)?;
    let expected = if receipt["status"] == "stopped" {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    };
    assert_eq!(format!("{code:?}"), format!("{expected:?}"));
    Ok(receipt)
}

fn ready(state: &str) -> ReadinessCheck {
    ReadinessCheck {
        governor_state: state.into(),
        allow_background_spawns: true,
        control_paused: false,
        control_block_new: false,
        reason: None,
    }
}

fn green() -> Result<ReadinessCheck> {
    Ok(ready("GREEN"))
}

#[test]
fn preview_starts_nothing_and_apply_needs_an_execution_context() {
    let f = Fixture::new();
    let preview = f.run(&f.case(), None, false).unwrap();
    assert_eq!(preview["status"], "preview");
    assert_eq!(preview["execution_authorized"], false);
    assert_eq!(preview["max_microdollars"], 6000);
    assert_eq!(preview["order"].as_array().unwrap().len(), 6);
    assert_eq!(
        preview["tasks"]["design-skill"]["verifier"],
        json!(["./scripts/verify.sh"])
    );
    assert_eq!(preview["arms"][0]["components"][0]["id"], "policy");
    assert_eq!(
        preview["arms"][0]["components"].as_array().unwrap().len(),
        1
    );
    f.assert_untouched();

    // The preview order is the planned order.
    let mut plan = Vec::new();
    let code = experiment::Command::Plan {
        case: f.path("case.json"),
        json: true,
    }
    .run(&mut plan)
    .unwrap();
    assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::SUCCESS));
    let plan: Value = serde_json::from_slice(&plan).unwrap();
    assert_eq!(preview["plan_sha256"], plan["plan_sha256"]);
    let planned: Vec<_> = plan["order"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|pair| pair.as_array().unwrap().clone())
        .collect();
    let previewed: Vec<_> = preview["order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|slot| slot["arm"].clone())
        .collect();
    assert_eq!(planned, previewed);

    let error = f.run(&f.case(), None, true).unwrap_err();
    assert!(error.to_string().contains("missing_execution_gate"));
    f.assert_untouched();
}

#[test]
fn legacy_descriptors_cannot_run() {
    let f = Fixture::new();
    let legacy: Value = serde_json::from_str(include_str!("../docs/experiment-case.json")).unwrap();
    f.refused(&legacy, "not runnable");
    let suite: Value =
        serde_json::from_str(include_str!("../examples/benchmarks/suite.json")).unwrap();
    assert!(
        f.run_suite(&suite)
            .unwrap_err()
            .to_string()
            .contains("not runnable")
    );
    f.assert_untouched();
}

#[test]
fn arms_are_isolated_scored_and_cleaned_up() {
    let f = Fixture::new();
    fs::create_dir(f.path("outside")).unwrap();
    f.write("outside/keep.txt", "keep");
    // Links, a pipe and unreadable directories must not block or redirect cleanup.
    let outside = f.path("outside");
    f.agent(&format!(
        "ln -s '{0}' \"$HOME/link\"\nln -s '{0}/keep.txt' \"$CODEX_HOME/file-link\"\n\
         mkfifo \"$HOME/pipe\"\nmkdir -p \"$HOME/locked/inner\"\nchmod 000 \"$HOME/locked\"\n\
         echo '{{\"cost_microdollars\":250,\"retries\":1,\"tool_calls\":4}}'",
        outside.display()
    ));
    let receipt = f.apply(&f.case());
    assert_eq!(receipt["status"], "completed", "{receipt:#}");
    assert_eq!(receipt["charged_microdollars"], 1500);
    assert_eq!(
        fs::read_to_string(f.path("outside/keep.txt")).unwrap(),
        "keep"
    );
    f.assert_clean();

    let (off, on) = (f.logs("off", "skills"), f.logs("on", "skills"));
    assert_eq!((off.len(), on.len()), (3, 3));
    assert!(off.iter().all(|s| !s.contains("design-skill")), "{off:?}");
    assert!(off.iter().all(|s| s.matches("policy").count() == 3));
    assert!(on.iter().all(|s| s.matches("design-skill").count() == 3));
    for manifest in f.logs("on", "manifest") {
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(
            manifest["components"],
            json!([
                {"id": "policy", "sha256": sha256(POLICY.as_bytes())},
                {"id": "design-skill", "sha256": sha256(SKILL.as_bytes())},
            ])
        );
    }
    let scratch = f.path("state/experiment-tmp");
    for env in f.logs("off", "env").iter().chain(&f.logs("on", "env")) {
        for line in env.lines().filter(|line| line.contains('=')) {
            let (key, value) = line.split_once('=').unwrap();
            let isolated = ["HOME", "XDG_CONFIG_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME"];
            if isolated.contains(&key) {
                assert!(Path::new(value).starts_with(&scratch), "{line}");
            } else {
                // The shell adds PWD, SHLVL, OLDPWD and _. Apple adds its encoding key.
                assert!(
                    key == "PATH"
                        || key == "TERM"
                        || key.starts_with("KEEL_EXPERIMENT_")
                        || ["PWD", "OLDPWD", "SHLVL", "_", "__CF_USER_TEXT_ENCODING"]
                            .contains(&key),
                    "inherited {key}"
                );
            }
        }
    }

    let score = f.json("score.json");
    for (key, expected) in [
        ("provenance", json!("ablation")),
        ("comparison", json!("ablation")),
        ("plan_sha256", receipt["plan_sha256"].clone()),
        ("sample_n", json!(3)),
        ("pass_rate_delta", json!(1.0)),
        ("retry_delta", json!(0.0)),
        ("l0_lines_saved", json!(12)),
        ("regressions", json!([])),
        ("complete", json!(true)),
    ] {
        assert_eq!(score[key], expected, "{key}");
    }
    assert_eq!(score["arm_a"]["accepted"], 0);
    assert_eq!(score["arm_b"]["accepted"], 3);
    assert_eq!(score["arm_b"]["planned"], 3);
    assert_eq!(score["arm_b"]["cost_microdollars"], 750);
    assert_eq!(score["cases"][0]["arm_b_accepted"], 3);
    for key in ["id", "title", "cli_command"] {
        assert!(score[key].is_string(), "{key}");
    }
    let results = f.json("results.json");
    assert_eq!(results["plan_sha256"], score["plan_sha256"]);
    assert_eq!(results["attempts"].as_array().unwrap().len(), 6);
    let results_text = fs::read_to_string(f.path("results.json")).unwrap();
    assert!(
        !results_text.contains(f.root.to_str().unwrap()),
        "results.json: {results_text}"
    );
    let mut scrubbed_score = score;
    let score_obj = scrubbed_score.as_object_mut().unwrap();
    assert_eq!(
        score_obj.remove("case_path").unwrap(),
        json!(f.path("case.json"))
    );
    assert_eq!(
        score_obj.remove("score_path").unwrap(),
        json!(f.path("score.json"))
    );
    assert_eq!(
        score_obj.remove("results_path").unwrap(),
        json!(f.path("results.json"))
    );
    let score_text = serde_json::to_string(&scrubbed_score).unwrap();
    assert!(
        !score_text.contains(f.root.to_str().unwrap()),
        "score.json: {score_text}"
    );

    // A second run never replaces evidence that was already paid for.
    let error = f.run(&f.case(), Some(&f.context(green)), true).unwrap_err();
    assert!(error.to_string().contains("output already exists"));
    assert_eq!(f.json("results.json"), results);
}

#[test]
fn component_pins_are_checked_before_and_during_a_run() {
    let f = Fixture::new();
    f.write("skill.md", "tampered");
    f.refused(&f.case(), "does not match its pin");
    fs::remove_file(f.path("skill.md")).unwrap();
    f.write("real.md", SKILL);
    symlink(f.path("real.md"), f.path("skill.md")).unwrap();
    f.refused(&f.case(), "component source must be a regular file");
    fs::remove_file(f.path("skill.md")).unwrap();
    f.refused(&f.case(), "component source is missing");

    // A change between attempts ends the run and keeps the earlier observation.
    f.write("skill.md", SKILL);
    f.agent(&format!(
        "echo changed > '{0}/skill.md'\necho changed > '{0}/policy.md'",
        f.root.display()
    ));
    let receipt = f.apply(&f.case());
    assert_eq!(receipt["status"], "stopped");
    assert_eq!(receipt["stopped_reason"], "setup_failed");
    assert_eq!(receipt["attempts_recorded"], 1);
    f.assert_clean();
    let withheld = f.propose(ExperimentDecision::Retire, true);
    assert_eq!(withheld["status"], "withheld");
    assert_eq!(withheld["reason"], "incomplete comparison");
    assert!(!f.path("proposals").exists());
}

#[test]
fn directory_components_use_the_framed_tree_digest() {
    let f = Fixture::new();
    fs::create_dir_all(f.path("tree/refs")).unwrap();
    f.write("tree/SKILL.md", "top");
    f.write("tree/refs/a.md", "nested");
    let digest = component_digest(&f.path("tree")).unwrap();
    assert_eq!(
        digest,
        sha256(b"F\0SKILL.md\x003\0topF\0refs/a.md\x006\0nested")
    );
    let mut case = f.case();
    case["optional"][0]["sha256"] = json!(digest);
    case["components"]["design-skill"] = json!(f.path("tree"));
    f.agent("cat \"$CODEX_HOME/skills/design-skill/refs/a.md\" > \"$log.nested\" 2>/dev/null");
    assert_eq!(f.apply(&case)["status"], "completed");
    assert_eq!(f.logs("on", "nested"), ["nested", "nested", "nested"]);
    assert_eq!(f.logs("off", "nested"), ["", "", ""]);

    symlink(f.path("policy.md"), f.path("tree/refs/link.md")).unwrap();
    assert!(component_digest(&f.path("tree")).is_err());
    fs::remove_file(f.path("tree/refs/link.md")).unwrap();
    for n in 0..126 {
        f.write(&format!("tree/refs/{n}.txt"), "");
    }
    // 126 files, one directory and two originals exceed the 128 entry limit.
    assert!(component_digest(&f.path("tree")).is_err());
    fs::remove_file(f.path("tree/refs/0.txt")).unwrap();
    assert!(component_digest(&f.path("tree")).is_ok());
}

#[test]
fn readiness_and_the_kill_switch_hold_every_attempt() {
    let f = Fixture::new();
    let hold = |check: fn() -> Result<ReadinessCheck>, reason: &str| {
        let error = f.run(&f.case(), Some(&f.context(check)), true).unwrap_err();
        assert!(error.to_string().contains(reason), "{error:#}");
        f.assert_untouched();
    };
    hold(|| Ok(ready("RED")), "governor_held");
    hold(|| Ok(ready("UNKNOWN")), "governor_held");
    hold(|| Ok(ready("unexpected")), "governor_held");
    hold(|| bail!("probe failed"), "governor_held");
    hold(
        || {
            Ok(ReadinessCheck {
                allow_background_spawns: false,
                ..ready("YELLOW")
            })
        },
        "governor_held",
    );
    hold(
        || {
            Ok(ReadinessCheck {
                control_paused: true,
                ..ready("GREEN")
            })
        },
        "control_stop_active",
    );
    hold(
        || {
            Ok(ReadinessCheck {
                control_block_new: true,
                ..ready("GREEN")
            })
        },
        "control_stop_active",
    );
    // The file wins even when the supplied check has not seen it.
    for control in [
        r#"{"paused":true,"block_new":false,"revoke_l3":false}"#,
        r#"{"paused":false,"block_new":true,"revoke_l3":false}"#,
        "{",
    ] {
        f.write("state/control.json", control);
        hold(green, "control_stop_active");
    }
    f.write(
        "state/control.json",
        r#"{"paused":false,"block_new":false,"revoke_l3":false}"#,
    );

    let calls = Cell::new(0);
    let ctx = f.context(|| {
        calls.set(calls.get() + 1);
        Ok(ready(if calls.get() > 2 { "RED" } else { "GREEN" }))
    });
    let receipt = f.run(&f.case(), Some(&ctx), true).unwrap();
    assert_eq!(receipt["stopped_reason"], "governor_held");
    assert_eq!(receipt["attempts_recorded"], 2);
    assert_eq!(f.json("score.json")["complete"], false);
    f.assert_clean();
}

#[test]
fn reported_spend_stops_the_run_at_the_ceiling() {
    for (cost, recorded) in [("4500", 2), ("5001", 1), ("-1", 1), ("\"free\"", 1)] {
        let f = Fixture::new();
        // Only the first attempt reports a cost. Others count as the full ceiling.
        f.agent(&format!(
            "[ -f '{0}/spent' ] || echo '{{\"cost_microdollars\":{cost}}}'\ntouch '{0}/spent'",
            f.root.display()
        ));
        let receipt = f.apply(&f.case());
        assert_eq!(receipt["stopped_reason"], "spend_ceiling_reached", "{cost}");
        assert_eq!(receipt["attempts_recorded"], recorded, "{cost}");
        f.assert_clean();
    }
}

#[test]
fn unsafe_descriptors_are_refused_before_any_attempt() {
    let f = Fixture::new();
    for verifier in [
        json!([]),
        json!([""]),
        json!(["sh", "-c", "true"]),
        json!(["bash", "-c", "true"]),
        json!(["zsh", "-c", "true"]),
        json!(["eval", "true"]),
        json!(["npm", "exec", "--", "sh", "-ec", "true"]),
        json!(["curl", "example.com"]),
        json!(["/bin/true"]),
        json!(["./../verify.sh"]),
        json!(["./scripts/../../verify.sh"]),
        json!(["./scripts/missing.sh"]),
    ] {
        let mut case = f.case();
        case["verifier"] = verifier.clone();
        assert!(
            f.run(&case, Some(&f.context(green)), true).is_err(),
            "{verifier}"
        );
        f.assert_untouched();
    }
    let secret = concat!("gh", "p_", "example");
    for (key, value) in [
        ("prompt", json!("")),
        ("prompt", json!("x".repeat(4001))),
        ("prompt", json!(format!("use {secret}"))),
        ("verifier_timeout_seconds", json!(0)),
        ("verifier_timeout_seconds", json!(601)),
        ("max_attempt_seconds", json!(0)),
        ("max_attempt_seconds", json!(1801)),
        ("agent_command", json!(["sh", "-c", "true"])),
        ("agent_command", json!(["agent", secret])),
        ("agent_command", Value::Null),
        ("components", json!({"design-skill": "skill.md"})),
        (
            "components",
            json!({"policy": "policy.md", "design-skill": "skill.md", "other": "skill.md"}),
        ),
        (
            "repo_ref",
            json!({"path": "https://example.com/repo", "commit": f.commit}),
        ),
        ("repo_ref", json!({"path": "repo", "commit": "HEAD"})),
        (
            "repo_ref",
            json!({"path": "repo", "commit": "0".repeat(40)}),
        ),
        // A directory inside a repository is not itself a repository.
        (
            "repo_ref",
            json!({"path": "repo/scripts", "commit": f.commit}),
        ),
        ("repo_ref", json!({"path": "log", "commit": f.commit})),
    ] {
        let mut case = f.case();
        case[key] = value.clone();
        assert!(
            f.run(&case, Some(&f.context(green)), true).is_err(),
            "{key} {value}"
        );
        f.assert_untouched();
    }
    // An escaped marker is invisible in the raw file but not in the decoded prompt.
    let text = f
        .case()
        .to_string()
        .replace("Write the answer.", "\\u0042earer value");
    f.write("case.json", &text);
    let error = experiment::Command::Plan {
        case: f.path("case.json"),
        json: true,
    }
    .run(&mut Vec::new())
    .unwrap_err();
    assert!(error.to_string().contains("possible secret"));
    // A component ID becomes a directory name.
    let mut case = f.case();
    case["optional"][0]["id"] = json!("..");
    case["vary"] = json!("..");
    case["components"] = json!({"policy": "policy.md", "..": "skill.md"});
    f.refused(&case, "invalid component identifier");
}

#[test]
fn timeouts_kill_the_process_group_and_stay_ungraded() {
    let f = Fixture::new();
    f.agent("sleep 60 &\necho $! > \"$log.pid\"\nwait");
    let mut case = f.case();
    case["max_attempt_seconds"] = json!(1);
    let receipt = f.apply(&case);
    assert_eq!(receipt["status"], "completed");
    for attempt in receipt["attempts"].as_array().unwrap() {
        assert_eq!(attempt["outcome"], "timeout");
        assert_eq!(attempt["failure"], "timeout");
    }
    let pids = [f.logs("off", "pid"), f.logs("on", "pid")].concat();
    assert_eq!(pids.len(), 6);
    for pid in pids {
        let alive = Command::new("/bin/kill")
            .args(["-0", pid.trim()])
            .output()
            .unwrap();
        assert!(!alive.status.success(), "{pid} survived");
    }
    f.assert_clean();
    assert_eq!(f.json("score.json")["pairs"]["inconclusive"], 3);
    assert_eq!(
        f.propose(ExperimentDecision::Retire, true)["status"],
        "withheld"
    );
}

#[test]
fn a_slow_verifier_times_out_and_agent_errors_are_not_graded() {
    let f = Fixture::new();
    f.script("repo/scripts/slow.sh", "#!/bin/sh\nexec sleep 60\n");
    f.git(&["add", "."]);
    f.git(&["commit", "--quiet", "-m", "slow"]);
    let mut case = f.case();
    case["repo_ref"]["commit"] = json!(f.git(&["rev-parse", "HEAD"]));
    case["verifier"] = json!(["./scripts/slow.sh"]);
    case["verifier_timeout_seconds"] = json!(1);
    f.agent("[ \"$KEEL_EXPERIMENT_ARM\" = on ] || { echo 'fixture-token failed' >&2; exit 3; }");
    let receipt = f.apply(&case);
    for attempt in receipt["attempts"].as_array().unwrap() {
        let (outcome, failure, summary) = if attempt["arm"] == "on" {
            ("timeout", "verifier_timeout", "")
        } else {
            ("infrastructure_error", "agent_error", "[REDACTED] failed")
        };
        assert_eq!(attempt["outcome"], outcome);
        assert_eq!(attempt["failure"], failure);
        assert_eq!(attempt["summary"], summary);
    }
    f.assert_clean();
}

#[test]
fn an_agent_cannot_pass_by_editing_the_verifier_or_damaging_its_worktree() {
    let f = Fixture::new();
    f.agent(
        "if [ \"$KEEL_EXPERIMENT_ARM\" = off ]; then\n\
         printf '#!/bin/sh\\nexit 0\\n' > scripts/verify.sh\nelse\nrm .git\nfi",
    );
    let receipt = f.apply(&f.case());
    assert_eq!(receipt["status"], "completed");
    for attempt in receipt["attempts"].as_array().unwrap() {
        if attempt["arm"] == "off" {
            assert_eq!(attempt["outcome"], "rejected");
            assert_eq!(attempt["failure"], "verifier_changed");
        } else {
            assert_eq!(attempt["outcome"], "accepted");
        }
    }
    f.assert_clean();
}

#[test]
fn captured_output_is_redacted_or_dropped() {
    let f = Fixture::new();
    let secret = concat!("gh", "p_", "0123456789");
    f.script(
        "repo/scripts/verify.sh",
        &format!("#!/bin/sh\necho \"$HOME fixture-token\"\n[ -f none ] || echo '{secret}'\n"),
    );
    f.git(&["commit", "--quiet", "-am", "noisy"]);
    let mut case = f.case();
    case["repo_ref"]["commit"] = json!(f.git(&["rev-parse", "HEAD"]));
    let receipt = f.apply(&case);
    assert_eq!(receipt["attempts"][0]["summary"], "[REDACTED]");
    for name in ["results.json", "score.json"] {
        let text = fs::read_to_string(f.path(name)).unwrap();
        assert!(!text.contains(secret) && !text.contains("fixture-token"));
    }
}

#[test]
fn ablation_scores_support_only_matching_proposals() {
    let f = Fixture::new();
    // Both arms pass, so the skill shows no lift.
    f.agent("echo ok > answer.txt");
    assert_eq!(f.apply(&f.case())["status"], "completed");
    assert_eq!(f.json("score.json")["pass_rate_delta"], 0.0);

    let preview = f.propose(ExperimentDecision::Retire, false);
    assert_eq!(preview["status"], "preview");
    assert!(!f.path("proposals").exists());
    let created = f.propose(ExperimentDecision::Retire, true);
    assert_eq!(created["status"], "created");
    assert_eq!(created["id"], preview["id"]);
    assert_eq!(
        f.propose(ExperimentDecision::Retire, true)["status"],
        "deduplicated"
    );
    let hash = created["proposal_hash"].as_str().unwrap();
    let record = f.json(&format!("proposals/{hash}.json"));
    assert_eq!(record["proposal_hash"], hash);
    assert_eq!(record["status"], "pending");
    assert_eq!(record["affected_items"], json!(["design-skill"]));
    assert_eq!(record["max_microdollars_per_attempt"], 1000);
    for key in ["baseline_sha256", "change_sha256", "evidence_digest"] {
        assert_eq!(record[key].as_str().unwrap().len(), 64, "{key}");
    }
    for key in ["origin", "risk_tier", "case", "summary"] {
        assert!(record[key].is_string(), "{key}");
    }
    let keep = f.propose(ExperimentDecision::Keep, true);
    assert_eq!(keep["status"], "created");
    assert_ne!(keep["id"], created["id"]);
    // A proposal never touches the component itself.
    assert_eq!(fs::read_to_string(f.path("skill.md")).unwrap(), SKILL);

    let score = f.json("score.json");
    for (pointer, value) in [
        ("/plan_sha256", json!("0".repeat(64))),
        ("/arm_b/accepted", json!(1)),
        ("/pass_rate_delta", json!(-1.0)),
        ("/attempts/0/outcome", json!("rejected")),
    ] {
        let mut tampered = score.clone();
        *tampered.pointer_mut(pointer).unwrap() = value;
        f.write("score.json", &tampered.to_string());
        let receipt = f.propose(ExperimentDecision::Retire, true);
        assert_eq!(receipt["status"], "withheld", "{pointer}");
    }
    // The same score cannot support a case whose plan has since changed.
    f.write("score.json", &score.to_string());
    let mut case = f.case();
    case["prompt"] = json!("Another task.");
    f.write("case.json", &case.to_string());
    assert_eq!(
        f.propose(ExperimentDecision::Retire, true)["reason"],
        "score does not match plan"
    );
    assert_eq!(fs::read_dir(f.path("proposals")).unwrap().count(), 2);
}

#[test]
fn benchmark_run_round_trips_through_score_and_proposals() {
    let f = Fixture::new();
    f.agent("cat \"$HOME/.keel-arm-manifest.json\" > /dev/null\necho \"$1 $2\" > \"$log.args\"");
    let mut suite = f.suite();
    suite["case_specs"]["answer"]["agent_command"] =
        json!([f.path("agent.sh"), "{model_revision}", "{prompt}"]);
    let receipt = f.run_suite(&suite).unwrap();
    assert_eq!(receipt["status"], "completed", "{receipt:#}");
    f.assert_clean();
    assert_eq!(f.logs("baseline", "args")[0], "model-a Write the answer.\n");
    assert_eq!(
        f.logs("challenger", "args")[0],
        "model-b Write the answer.\n"
    );

    let score = |ok: bool| {
        let run = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(["benchmark", "score", "--json", "--suite"])
            .arg(f.path("suite.json"))
            .arg("--results")
            .arg(f.path("results.json"))
            .output()
            .unwrap();
        assert_eq!(run.status.success(), ok, "{run:?}");
        run.stdout
    };
    let report: Value = serde_json::from_slice(&score(true)).unwrap();
    let mut saved = f.json("score.json");
    let obj = saved.as_object_mut().unwrap();
    assert_eq!(
        obj.remove("suite_path").unwrap(),
        json!(f.path("suite.json"))
    );
    assert_eq!(
        obj.remove("results_path").unwrap(),
        json!(f.path("results.json"))
    );
    assert_eq!(report, saved);
    assert_eq!(report["total"]["baseline"]["accepted"], 0);
    assert_eq!(report["total"]["challenger"]["accepted"], 3);
    assert_eq!(report["total"]["baseline"]["unverified"], 0);

    let store = f.path("proposals");
    let (suite_path, results_path) = (f.path("suite.json"), f.path("results.json"));
    let propose = |decision, component: &str, config: Option<&Path>, l0| {
        create_experiment_proposal(
            &store,
            config,
            decision,
            component,
            ExperimentEvidence::Suite {
                suite_path: &suite_path,
                results_path: &results_path,
            },
            l0,
            true,
        )
        .unwrap()
    };
    // The component helped, so retiring it needs a startup cost to trade against.
    let retire = ExperimentDecision::Retire;
    assert_eq!(
        propose(retire, "design-skill", None, 0)["status"],
        "withheld"
    );
    assert_eq!(propose(retire, "other", None, 5)["status"], "withheld");
    assert_eq!(
        propose(ExperimentDecision::Keep, "design-skill", None, 0)["status"],
        "created"
    );
    let config = f.path("config.json");
    f.write("config.json", r#"{"skills":["design-skill","policy"]}"#);
    let receipt = propose(retire, "design-skill", Some(&config), 5);
    assert_eq!(receipt["status"], "created", "{receipt}");
    let id = receipt["id"].as_str().unwrap();
    let record = f.json(&format!("proposals/{id}.json"));
    assert_eq!(record["change"]["target"], json!({"skills": ["policy"]}));
    // The stored record is an ordinary Spec 19 proposal.
    let status = Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["proposals", "status", "--json", "--id", id, "--store"])
        .arg(&store)
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        r#"{"skills":["design-skill","policy"]}"#
    );

    let mut results = f.json("results.json");
    results["plan_sha256"] = json!("0".repeat(64));
    f.write("results.json", &results.to_string());
    score(false);
    assert_eq!(
        propose(ExperimentDecision::Keep, "design-skill", None, 0)["status"],
        "withheld"
    );
}

#[test]
fn suites_refuse_unpinned_components_and_unknown_cases() {
    let f = Fixture::new();
    let mut suite = f.suite();
    suite["case_specs"]["other"] = suite["case_specs"]["answer"].clone();
    assert!(f.run_suite(&suite).is_err());
    f.write("skill.md", "tampered");
    let error = f.run_suite(&f.suite()).unwrap_err();
    assert!(error.to_string().contains("pinned effort policy"));
    f.assert_untouched();
}

#[test]
fn default_outputs_land_in_the_studio_evidence_directories() {
    let f = Fixture::new();
    f.write("case.json", &f.case().to_string());
    let mut out = Vec::new();
    let code = experiment::Command::Run {
        case: f.path("case.json"),
        out: None,
        score_out: None,
        apply: true,
        dry_run: false,
        json: true,
    }
    .run_with_context(Some(&f.context(green)), &mut out)
    .unwrap();
    let receipt = receipt(code, &out).unwrap();
    for (key, dir) in [("score", "experiments"), ("results", "experiment-runs")] {
        let path = Path::new(receipt[key].as_str().unwrap());
        assert_eq!(path.parent().unwrap(), f.path("state").join(dir));
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let proposal = create_experiment_proposal(
        &f.path("state/proposals"),
        None,
        ExperimentDecision::Keep,
        "design-skill",
        ExperimentEvidence::Case {
            case_path: &f.path("case.json"),
            score_path: Path::new(receipt["score"].as_str().unwrap()),
        },
        12,
        true,
    )
    .unwrap();
    assert_eq!(proposal["status"], "created");

    // Studio and the MCP summary share one evidence loader.
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "keel_proposals", "arguments": {}}});
    f.write("request", &format!("{request}\n"));
    let run = Command::new(env!("CARGO_BIN_EXE_keel"))
        .arg("mcp")
        .env("HOME", &f.root)
        .env("KEEL_EVIDENCE_DIR", f.path("state"))
        .stdin(fs::File::open(f.path("request")).unwrap())
        .output()
        .unwrap();
    let reply: Value = serde_json::from_slice(&run.stdout).unwrap();
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    let evidence: Value = serde_json::from_str(text).unwrap();
    assert_eq!(evidence["experiment_count"], 1, "{evidence}");
    assert_eq!(evidence["proposal_count"], 1);
    assert_eq!(evidence["by_status"]["pending"], 1);
}
