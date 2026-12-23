#![cfg(feature = "ui")]
#![allow(dead_code)]

use std::path::Path;

use anyhow::{Context, Result};
use keel::dispatch::sha256;

include!("support/interactive.rs");

fn get(addr: SocketAddr, path: &str) -> Value {
    let response = request(addr, "GET", path, &local(addr), &[], None);
    assert_eq!(response.code, 200, "GET {path}: {:?}", response.body);
    response.body
}

const SKILL: &str = "# Design skill\nWrite the answer.\n";
const POLICY: &str = "# Policy\nStay in the worktree.\n";
const AGENT: &str = r#"#!/bin/sh
if [ "$KEEL_EXPERIMENT_ARM" = on ] || [ -f "$CLAUDE_CONFIG_DIR/skills/design-skill/SKILL.md" ]; then
  echo ok > answer.txt
fi
echo '{"cost_microdollars":250,"retries":1,"tool_calls":3}'
"#;

fn init_experiment_workspace(root: &Path, name: &str) -> Result<(PathBuf, String)> {
    let ws = root.join("workspace").join(name);
    let repo = ws.join("repo");
    fs::create_dir_all(repo.join("scripts"))?;
    let verify = repo.join("scripts/verify.sh");
    fs::write(&verify, "#!/bin/sh\n[ \"$(cat answer.txt)\" = ok ]\n")?;
    fs::set_permissions(&verify, fs::Permissions::from_mode(0o755))?;
    fs::write(repo.join("answer.txt"), "todo\n")?;
    fs::write(repo.join("AGENTS.md"), "# Sample\n")?;
    fs::write(repo.join("Cargo.toml"), "[package]\nname = \"sample\"\n")?;

    let run = |args: &[&str]| -> Result<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "-c",
                "user.name=Keel Test",
                "-c",
                "user.email=keel@example.com",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()?;
        anyhow::ensure!(out.status.success(), "git {args:?} failed: {out:?}");
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    run(&["init", "--quiet", "--initial-branch=main"])?;
    run(&["add", "."])?;
    run(&["commit", "--quiet", "-m", "init"])?;
    let commit = run(&["rev-parse", "HEAD"])?;

    fs::write(ws.join("policy.md"), POLICY)?;
    fs::write(ws.join("skill.md"), SKILL)?;
    let agent = ws.join("agent.sh");
    fs::write(&agent, AGENT)?;
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755))?;

    let case = json!({
        "frozen_case_sha256": "a".repeat(64),
        "required": [{"id": "policy", "sha256": sha256(POLICY.as_bytes())}],
        "optional": [{"id": "design-skill", "sha256": sha256(SKILL.as_bytes())}],
        "vary": "design-skill",
        "seed": 42,
        "pairs": 3,
        "max_microdollars_per_attempt": 1000,
        "l0_lines_saved": 12,
        "repo_ref": {"path": repo, "commit": commit},
        "prompt": "Write the answer.",
        "verifier": ["./scripts/verify.sh"],
        "agent_command": [agent],
        "components": {"policy": "policy.md", "design-skill": "skill.md"}
    });
    fs::write(ws.join("case.json"), serde_json::to_vec_pretty(&case)?)?;

    let side = |model: &str, policy: &str| {
        json!({
            "provider": "example",
            "model_revision": model,
            "harness_build": "stub-1",
            "effort_policy_sha256": sha256(policy.as_bytes())
        })
    };
    let suite = json!({
        "version": 1,
        "synthetic": true,
        "seed": 7,
        "pairs": 3,
        "max_microdollars_per_attempt": 1000,
        "baseline": side("model-a", POLICY),
        "challenger": side("model-b", SKILL),
        "cases": [{"id": "answer", "sha256": "b".repeat(64)}],
        "case_specs": {
            "answer": {
                "repo_ref": {"path": ws.join("repo"), "commit": commit},
                "prompt": "Write the answer.",
                "verifier": ["./scripts/verify.sh"],
                "agent_command": [ws.join("agent.sh")],
                "components": {"policy": "policy.md", "design-skill": "skill.md"}
            }
        }
    });
    fs::write(ws.join("suite.json"), serde_json::to_vec_pretty(&suite)?)?;
    Ok((ws, commit))
}

fn seed_local_skill_and_trace(root: &Path) -> Result<()> {
    let skill_dir = root.join(".claude/skills/design-skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: design-skill\ndescription: Keep layout clean\n---\nInstructions.\n",
    )?;

    let trace_dir = root.join(".gemini/antigravity-cli/brain/ag-trace-1/.system_generated/logs");
    fs::create_dir_all(&trace_dir)?;
    let secret = concat!("sk-", "fixture-secret-value");
    fs::write(
        trace_dir.join("transcript.jsonl"),
        format!(
            concat!(
                "{{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-16T07:59:00Z\",\"content\":\"Fix test with {0}\"}}\n",
                "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-12-16T07:59:05Z\",\"tool_calls\":[{{\"name\":\"edit\"}}]}}\n",
                "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-12-16T07:59:10Z\",\"tool_calls\":[{{\"name\":\"cargo_test\"}}]}}\n",
                "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-12-16T07:59:15Z\",\"tool_calls\":[{{\"name\":\"edit\"}}]}}\n",
                "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-12-16T07:59:20Z\",\"tool_calls\":[{{\"name\":\"cargo_test\"}}]}}\n"
            ),
            secret
        ),
    )?;
    Ok(())
}

fn mcp_exchange(fixture: &Fixture, requests: &[Value]) -> Result<Vec<Value>> {
    let mut cmd = fixture.command();
    cmd.arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    {
        let stdin = child.stdin.as_mut().context("stdin")?;
        for req in requests {
            writeln!(stdin, "{req}")?;
        }
    }
    let output = child.wait_with_output()?;
    anyhow::ensure!(output.status.success(), "mcp exited {:?}", output.status);
    let text = String::from_utf8(output.stdout)?;
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| Ok(serde_json::from_str::<Value>(line)?))
        .collect()
}

fn tool_payload(response: &Value) -> Result<Value> {
    anyhow::ensure!(
        response["result"]["isError"] == false,
        "unexpected MCP error: {response}"
    );
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .context("missing MCP text content")?;
    Ok(serde_json::from_str(text)?)
}

#[test]
fn spec40_mcp_read_propose_and_act_end_to_end() -> Result<()> {
    let fixture = Fixture::new();
    let (ws, _) = init_experiment_workspace(&fixture.root, "sample-app")?;
    seed_local_skill_and_trace(&fixture.root)?;

    let secret = concat!("sk-", "fixture-secret-value");
    let list_requests = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"keel_projects","arguments":{"limit":10}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"keel_skills","arguments":{"limit":20}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"keel_workers","arguments":{"limit":10}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"keel_traces_list","arguments":{"limit":10}}}),
    ];
    let list_responses = mcp_exchange(&fixture, &list_requests)?;
    assert_eq!(list_responses.len(), 6);

    // Verify annotations; the exact inventory is covered by hooks_mcp_init.
    let tools = list_responses[1]["result"]["tools"]
        .as_array()
        .context("tools array")?;
    for tool in tools {
        let name = tool["name"].as_str().context("tool name")?;
        let ro = !matches!(
            name,
            "keel_propose_decision"
                | "keel_propose_method_update"
                | "keel_action_plan"
                | "keel_action_apply"
        );
        assert_eq!(tool["annotations"]["readOnlyHint"], ro, "{name}");
        assert_eq!(
            tool["annotations"]["destructiveHint"],
            name == "keel_action_apply",
            "{name}"
        );
    }

    // Read band checks
    let projects = tool_payload(&list_responses[2])?;
    assert!(
        projects["projects"]
            .as_array()
            .context("projects")?
            .iter()
            .any(|p| p["name"] == "sample-app/repo")
    );
    assert!(
        !projects
            .to_string()
            .contains(fixture.root.to_str().unwrap_or(""))
    );

    let skills = tool_payload(&list_responses[3])?;
    assert!(
        skills["skills"]
            .as_array()
            .context("skills")?
            .iter()
            .any(|s| s["name"] == "design-skill")
    );
    assert!(skills["summary_counts"]["total"].as_u64().is_some());

    let workers = tool_payload(&list_responses[4])?;
    assert!(workers["lifecycle_counts"].is_object());
    assert!(workers["workers"].is_array());
    assert!(!workers.to_string().contains("\"pid\""));
    assert!(!workers.to_string().contains("current_action"));

    let traces_list = tool_payload(&list_responses[5])?;
    assert!(!traces_list.to_string().contains(secret));
    let trace_id = traces_list["traces"]
        .as_array()
        .context("traces")?
        .first()
        .and_then(|t| t["trace_id"].as_str())
        .context("trace_id")?
        .to_owned();

    let requests = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"keel_traces_show","arguments":{"id":trace_id}}}),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"keel_health_summary","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"keel_propose_decision","arguments":{"category":"fleet_health","title":"Review worker retries","summary":"Worker retried twice","host":"local","project":"sample-app"}}}),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"keel_propose_method_update","arguments":{"kind":"skill_retire","target":"design-skill","rationale":"Zero lift in ablation","suite":"suite.json"}}}),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"keel_propose_decision","arguments":{"category":"security","title":format!("Leak {secret}"),"summary":"bad"}}}),
        json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"keel_action_catalog","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"keel_action_plan","arguments":{"action_id":"security.scan","params":{}}}}),
    ];

    let responses = mcp_exchange(&fixture, &requests)?;
    assert_eq!(responses.len(), 8);

    let trace_show = tool_payload(&responses[1])?;
    assert_eq!(trace_show["trace_id"], trace_id);
    assert_eq!(trace_show["source_backend"], "local");
    assert!(trace_show["steps"].is_array());
    assert!(trace_show.get("headline").is_some());
    assert!(trace_show.get("loop_fingerprint").is_some());
    assert!(!trace_show.to_string().contains(secret));

    let health = tool_payload(&responses[2])?;
    assert!(health["governor"]["state"].is_string());
    assert!(health["control"]["paused"].is_boolean());
    assert!(health["open_decisions"]["total"].is_number());
    assert!(health["security_posture"]["grade"].is_string());

    // Propose band checks
    let dec_prop = tool_payload(&responses[3])?;
    assert_eq!(dec_prop["status"], "pending_review");
    assert_eq!(dec_prop["auto_applied"], false);
    assert_eq!(dec_prop["requires_human_approval"], true);
    assert_eq!(dec_prop["queue"], "decisions");

    let meth_prop = tool_payload(&responses[4])?;
    assert_eq!(meth_prop["status"], "pending_review");
    assert_eq!(meth_prop["auto_applied"], false);
    assert_eq!(meth_prop["queue"], "method_proposals");

    // Secret in proposal fails closed
    assert_eq!(responses[5]["result"]["isError"], true);

    // Act band catalog + plan
    let catalog = tool_payload(&responses[6])?;
    let actions = catalog["actions"].as_array().context("actions")?;
    assert!(actions.iter().any(|a| a["action_id"] == "experiment.run"));
    assert!(
        actions
            .iter()
            .any(|a| a["action_id"] == "experiment.propose")
    );
    assert!(
        actions
            .iter()
            .any(|a| a["action_id"] == "mcp.proposal_decide")
    );
    assert!(!actions.iter().any(|a| a["action_id"] == "network.sample"));

    let plan = tool_payload(&responses[7])?;
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["applied"], false);
    let plan_id = plan["plan_id"].as_str().context("plan_id")?;
    let digest = plan["digest"].as_str().context("digest")?;

    // Apply: false dry-run, then apply: true, then replay blocked
    let apply_requests = vec![
        json!({"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"keel_action_apply","arguments":{"plan_id":plan_id,"apply":false}}}),
        json!({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"keel_action_apply","arguments":{"plan_id":plan_id,"apply":true,"confirm_digest":digest}}}),
        json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"keel_action_apply","arguments":{"plan_id":plan_id,"apply":true,"confirm_digest":digest}}}),
        json!({"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"keel_action_plan","arguments":{"action_id":"experiment.run","params":{"kind":"experiment","path": ws.join("case.json")}}}}),
    ];
    let apply_responses = mcp_exchange(&fixture, &apply_requests)?;
    let dry = tool_payload(&apply_responses[0])?;
    assert_eq!(dry["applied"], false);
    let applied = tool_payload(&apply_responses[1])?;
    assert_eq!(applied["applied"], true);
    assert_eq!(applied["redacted"], true);
    assert_eq!(apply_responses[2]["result"]["isError"], true);
    assert!(
        apply_responses[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("grant_already_used")
    );

    // Readiness gate check: paused control.json blocks apply without consuming grant
    let cat_plan = tool_payload(&apply_responses[3])?;
    let cat_plan_id = cat_plan["plan_id"].as_str().context("cat_plan_id")?;
    let keel_dir = fixture.root.join(".keel");
    fs::create_dir_all(&keel_dir)?;
    fs::write(
        keel_dir.join("control.json"),
        r#"{"paused":true,"block_new":false,"revoke_l3":false}"#,
    )?;
    let gated = mcp_exchange(
        &fixture,
        &[
            json!({"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"keel_action_apply","arguments":{"plan_id":cat_plan_id,"apply":true}}}),
        ],
    )?;
    assert_eq!(gated[0]["result"]["isError"], true);
    assert!(
        gated[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("control_stop_active")
    );

    // Non-sk secret markers in proposals and nested action params fail closed before any write
    let count_files = |dir: &Path| -> usize {
        if dir.is_dir() {
            fs::read_dir(dir)
                .map(|entries| entries.count())
                .unwrap_or(0)
        } else {
            0
        }
    };
    let proposals_before = count_files(&keel_dir.join("mcp-proposals"));
    let plans_before = count_files(&keel_dir.join("plans"));
    let blocked_secrets = mcp_exchange(
        &fixture,
        &[
            json!({"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"keel_propose_decision","arguments":{"category":"security","title":"Secret leak","summary":concat!("gh","o_secret999 bearer token123 tskey-auth-999")}}}),
            json!({"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"keel_propose_method_update","arguments":{"kind":"skill_update","target":"design-skill","rationale":concat!("gh","o_abc123456789")}}}),
            json!({"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"keel_action_plan","arguments":{"action_id":"catalog.init","params":{"project":"sample-app/repo","system":"tskey-auth-123"}}}}),
        ],
    )?;
    assert_eq!(blocked_secrets.len(), 3);
    for resp in &blocked_secrets {
        assert_eq!(resp["result"]["isError"], true, "{resp}");
    }
    assert_eq!(
        count_files(&keel_dir.join("mcp-proposals")),
        proposals_before
    );
    assert_eq!(count_files(&keel_dir.join("plans")), plans_before);

    Ok(())
}

#[test]
fn spec41_cli_experiment_and_benchmark_run_with_live_context() -> Result<()> {
    let fixture = Fixture::new();
    let (ws, _) = init_experiment_workspace(&fixture.root, "ablation-app")?;
    let case_path = ws.join("case.json");
    let suite_path = ws.join("suite.json");

    // Dry-run does not execute attempts or write files
    let dry = fixture
        .command()
        .args(["experiment", "run", "--case"])
        .arg(&case_path)
        .args(["--dry-run", "--json"])
        .output()?;
    anyhow::ensure!(dry.status.success(), "dry-run failed: {dry:?}");
    let dry_json: Value = serde_json::from_slice(&dry.stdout)?;
    assert_eq!(dry_json["status"], "preview");
    assert_eq!(dry_json["execution_authorized"], false);

    // Live --apply executes with ExecutionContext wired in main.rs
    let exp_out = fixture.root.join(".keel/exp-results.json");
    let exp_score = fixture.root.join(".keel/exp-score.json");
    let run = fixture
        .command()
        .args(["experiment", "run", "--case"])
        .arg(&case_path)
        .arg("--out")
        .arg(&exp_out)
        .arg("--score-out")
        .arg(&exp_score)
        .args(["--apply", "--json"])
        .output()?;
    anyhow::ensure!(run.status.success(), "experiment apply failed: {run:?}");
    let run_json: Value = serde_json::from_slice(&run.stdout)?;
    assert_eq!(run_json["status"], "completed");
    assert!(exp_out.exists());
    assert!(exp_score.exists());

    // Benchmark suite --apply
    let bench_out = fixture.root.join(".keel/bench-results.json");
    let bench_score = fixture.root.join(".keel/bench-score.json");
    let bench = fixture
        .command()
        .args(["benchmark", "run", "--suite"])
        .arg(&suite_path)
        .arg("--out")
        .arg(&bench_out)
        .arg("--score-out")
        .arg(&bench_score)
        .args(["--apply", "--json"])
        .output()?;
    anyhow::ensure!(bench.status.success(), "benchmark apply failed: {bench:?}");
    let bench_json: Value = serde_json::from_slice(&bench.stdout)?;
    assert_eq!(bench_json["status"], "completed");
    assert!(bench_out.exists());
    assert!(bench_score.exists());

    // Control stop gate blocks CLI --apply before any attempt
    fs::write(
        fixture.root.join(".keel/control.json"),
        r#"{"paused":true,"block_new":false,"revoke_l3":false}"#,
    )?;
    let blocked = fixture
        .command()
        .args(["experiment", "run", "--case"])
        .arg(&case_path)
        .args(["--apply", "--json"])
        .output()?;
    anyhow::ensure!(!blocked.status.success(), "expected stop gate failure");
    assert!(String::from_utf8_lossy(&blocked.stdout).contains("control_stop_active"));

    Ok(())
}

#[test]
fn overflowing_proposal_inventory_is_visible_and_can_be_reduced_by_id() -> Result<()> {
    let fixture = Fixture::new();
    let health = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"keel_health_summary","arguments":{}}});
    let responses = mcp_exchange(
        &fixture,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"keel_propose_decision","arguments":{"category":"method","title":"Review","summary":"Evidence"}}}),
        ],
    )?;
    let proposal = tool_payload(&responses[0])?;
    let dir = fixture.root.join(".keel/mcp-proposals");
    // Older writers could leave more pending records than the review limit.
    for index in 0..128 {
        let id = format!("{index:064x}");
        let record = json!({"proposal_id":id,"tool":"keel_propose_decision","status":"pending_review","arguments":{"title":"Review"}});
        fs::write(dir.join(format!("{id}.json")), serde_json::to_vec(&record)?)?;
    }
    let (mut server, addr) = fixture.ui(&[], None);
    let decisions = get(addr, "/api/decisions");
    assert!(
        decisions["items"]
            .as_array()
            .context("items")?
            .iter()
            .any(|item| { item["id"] == "mcp_proposal_queue" && item["severity"] == "warning" })
    );
    for report in [decisions, get(addr, "/api/method-evidence")] {
        assert!(report["mcp_proposals"].is_null());
        assert!(report["mcp_proposals_error"].is_string());
    }
    let summary = mcp_exchange(&fixture, std::slice::from_ref(&health))?;
    assert_eq!(
        tool_payload(&summary[0])?["open_decisions"]["mcp_pending"],
        Value::Null
    );

    let csrf = token(addr);
    let plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id":"mcp.proposal_decide","params":{"proposal_id":proposal["proposal_id"],"approve":false}}),
    );
    assert_eq!(plan.code, 200, "{:?}", plan.body);
    let receipt = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id":plan.body["plan_id"]}),
    );
    assert_eq!(receipt.body["status"], "succeeded");
    let summary = mcp_exchange(&fixture, &[health])?;
    assert_eq!(
        tool_payload(&summary[0])?["open_decisions"]["mcp_pending"],
        128
    );
    drop(server.stdin.take());
    server.wait()?;
    Ok(())
}

#[test]
fn spec40_41_studio_actions_and_demo_mode_end_to_end() -> Result<()> {
    // 1. Live mode: MCP proposals -> Decisions/Method Evidence -> Actions plan/confirm
    let fixture = Fixture::new();
    let (ws, _) = init_experiment_workspace(&fixture.root, "studio-app")?;
    let suite_path = ws.join("suite.json");
    let case_path = ws.join("case.json");

    // Submit one decision proposal and one method proposal via MCP
    let props = mcp_exchange(
        &fixture,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"keel_propose_decision","arguments":{"category":"fleet_health","title":"Check studio queue","summary":"Pending review","host":"local","project":"studio-app"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"keel_propose_method_update","arguments":{"kind":"skill_retire","target":"design-skill","rationale":"Needs review"}}}),
        ],
    )?;
    let dec_id = tool_payload(&props[0])?["proposal_id"]
        .as_str()
        .context("dec_id")?
        .to_owned();

    let (mut server, addr) = fixture.ui(&[], None);
    let csrf = token(addr);

    let decisions = get(addr, "/api/decisions");
    assert!(
        decisions["mcp_proposals"]
            .as_array()
            .context("mcp_proposals")?
            .len()
            == 2
    );
    assert!(
        decisions["items"]
            .as_array()
            .context("items")?
            .iter()
            .any(|item| item["action_id"] == "mcp.proposal_decide")
    );

    let evidence_before = get(addr, "/api/method-evidence");
    assert_eq!(
        evidence_before["mcp_proposals"]
            .as_array()
            .context("method mcp_proposals")?
            .len(),
        2
    );

    // Decide MCP proposal via Studio plan/confirm without auto-applying
    let decide_plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "mcp.proposal_decide", "params": {"proposal_id": dec_id, "approve": true}}),
    );
    assert_eq!(decide_plan.code, 200, "{:?}", decide_plan.body);
    assert_eq!(decide_plan.body["tier"], "preview");
    let decide_confirm = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id": decide_plan.body["plan_id"]}),
    );
    assert_eq!(decide_confirm.code, 200, "{:?}", decide_confirm.body);
    assert_eq!(decide_confirm.body["status"], "succeeded");
    assert!(
        decide_confirm.body["output_preview"]
            .as_str()
            .unwrap_or("")
            .contains("\"auto_applied\":false")
    );

    let decisions_after = get(addr, "/api/decisions?refresh=1");
    assert_eq!(
        decisions_after["mcp_proposals"]
            .as_array()
            .context("mcp_proposals after")?
            .len(),
        1
    );

    // Path traversal rejected on experiment.run
    let bad_run = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "experiment.run", "params": {"kind": "experiment", "path": "../escape.json"}}),
    );
    assert_eq!(bad_run.code, 400);

    // Plan + confirm experiment.run
    let run_plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "experiment.run", "params": {"kind": "experiment", "path": case_path}}),
    );
    assert_eq!(run_plan.code, 200, "{:?}", run_plan.body);
    assert_eq!(run_plan.body["tier"], "confirm");
    assert_eq!(run_plan.body["preview"]["attempts"], 6);
    let run_confirm = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id": run_plan.body["plan_id"]}),
    );
    assert_eq!(run_confirm.code, 200, "{:?}", run_confirm.body);
    assert_eq!(run_confirm.body["status"], "succeeded");

    let run_receipt: Value = serde_json::from_str(
        run_confirm.body["output_preview"]
            .as_str()
            .context("run output_preview")?,
    )?;
    let expected_score_path = run_receipt["score"]
        .as_str()
        .context("score path")?
        .to_owned();

    // /api/method-evidence surfaces the scorecard fields including live paths for propose
    let evidence_after = get(addr, "/api/method-evidence?refresh=1");
    let exps = evidence_after["experiments"]
        .as_array()
        .context("experiments")?;
    assert!(!exps.is_empty());
    assert_eq!(exps[0]["l0_lines_saved"], 12);
    assert_eq!(exps[0]["pass_rate_delta"], 1.0);
    assert_eq!(exps[0]["retry_delta"], 0.0);
    assert_eq!(exps[0]["can_propose"], true);
    let exp_target_path = exps[0]["suite_path"]
        .as_str()
        .context("method-evidence suite_path")?
        .to_owned();
    let exp_results_path = exps[0]["results_path"]
        .as_str()
        .context("method-evidence results_path")?
        .to_owned();
    assert_eq!(PathBuf::from(&exp_target_path), case_path);
    assert_eq!(exp_results_path, expected_score_path);

    // Plan + confirm experiment.propose using paths straight from /api/method-evidence (never deletes skill.md)
    let prop_plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({
            "action_id": "experiment.propose",
            "params": {
                "decision": "keep",
                "component_id": "design-skill",
                "kind": "case",
                "target_path": exp_target_path,
                "results_path": exp_results_path,
                "l0_lines_saved": 12
            }
        }),
    );
    assert_eq!(prop_plan.code, 200, "{:?}", prop_plan.body);
    assert_eq!(prop_plan.body["tier"], "preview");
    let prop_confirm = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id": prop_plan.body["plan_id"]}),
    );
    assert_eq!(prop_confirm.code, 200, "{:?}", prop_confirm.body);
    assert_eq!(prop_confirm.body["status"], "succeeded");
    assert_eq!(fs::read_to_string(ws.join("skill.md"))?, SKILL);

    // Benchmark suite round-trip through /api/method-evidence -> experiment.propose
    let bench_plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({"action_id": "experiment.run", "params": {"kind": "benchmark", "path": suite_path}}),
    );
    assert_eq!(bench_plan.code, 200, "{:?}", bench_plan.body);
    let bench_confirm = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id": bench_plan.body["plan_id"]}),
    );
    assert_eq!(bench_confirm.code, 200, "{:?}", bench_confirm.body);
    assert_eq!(bench_confirm.body["status"], "succeeded");
    let bench_receipt: Value = serde_json::from_str(
        bench_confirm.body["output_preview"]
            .as_str()
            .context("bench output_preview")?,
    )?;
    let expected_bench_results = bench_receipt["results"]
        .as_str()
        .context("bench results path")?
        .to_owned();

    let evidence_bench = get(addr, "/api/method-evidence?refresh=1");
    let suite_exp = evidence_bench["experiments"]
        .as_array()
        .context("experiments after bench")?
        .iter()
        .find(|e| e["source_dir"] == "benchmarks")
        .context("benchmark scorecard entry")?;
    assert_eq!(suite_exp["can_propose"], true);
    let bench_target_path = suite_exp["suite_path"]
        .as_str()
        .context("bench suite_path")?;
    let bench_results_path = suite_exp["results_path"]
        .as_str()
        .context("bench results_path")?;
    assert_eq!(PathBuf::from(bench_target_path), suite_path);
    assert_eq!(bench_results_path, expected_bench_results);

    let suite_prop_plan = local_post(
        addr,
        "/api/actions/plan",
        &csrf,
        &json!({
            "action_id": "experiment.propose",
            "params": {
                "decision": "keep",
                "component_id": "design-skill",
                "kind": "suite",
                "target_path": bench_target_path,
                "results_path": bench_results_path,
                "l0_lines_saved": 12
            }
        }),
    );
    assert_eq!(suite_prop_plan.code, 200, "{:?}", suite_prop_plan.body);
    let suite_prop_confirm = local_post(
        addr,
        "/api/actions/confirm",
        &csrf,
        &json!({"plan_id": suite_prop_plan.body["plan_id"]}),
    );
    assert_eq!(
        suite_prop_confirm.code, 200,
        "{:?}",
        suite_prop_confirm.body
    );
    assert_eq!(suite_prop_confirm.body["status"], "succeeded");

    // Relative descriptor path resolves whether run from keel/ or repo root
    let sample_case = fs::read(&case_path)?;
    fs::create_dir_all(fixture.root.join("docs"))?;
    fs::write(fixture.root.join("docs/policy.md"), POLICY)?;
    fs::write(fixture.root.join("docs/skill.md"), SKILL)?;
    fs::write(fixture.root.join("docs/experiment-case.json"), &sample_case)?;
    fs::create_dir_all(fixture.root.join("keel/docs"))?;
    fs::write(fixture.root.join("keel/docs/policy.md"), POLICY)?;
    fs::write(fixture.root.join("keel/docs/skill.md"), SKILL)?;
    fs::write(
        fixture.root.join("keel/docs/nested-case.json"),
        &sample_case,
    )?;
    for rel in [
        "docs/experiment-case.json",
        "keel/docs/experiment-case.json",
        "docs/nested-case.json",
    ] {
        let rel_plan = local_post(
            addr,
            "/api/actions/plan",
            &csrf,
            &json!({"action_id": "experiment.run", "params": {"kind": "experiment", "path": rel}}),
        );
        assert_eq!(rel_plan.code, 200, "{rel}: {:?}", rel_plan.body);
    }

    let _ = server.kill();
    let _ = server.wait();

    // 2. Demo mode checks
    let demo_fixture = Fixture::new();
    let (mut demo_server, demo_addr) = demo_fixture.ui(&["--demo"], None);
    let demo_csrf = token(demo_addr);

    let demo_workers = get(demo_addr, "/api/workers");
    assert!(demo_workers["lifecycle_counts"].is_object());
    let lifecycles: Vec<&str> = demo_workers["workers"]
        .as_array()
        .context("demo workers")?
        .iter()
        .filter_map(|w| w["lifecycle"].as_str())
        .collect();
    for expected in [
        "working",
        "waiting",
        "starting",
        "needs_captain",
        "recovering",
    ] {
        assert!(lifecycles.contains(&expected), "missing {expected}");
    }
    let demo_activity = get(demo_addr, "/api/workers/activity?host=linux-box&pid=3101");
    assert_eq!(demo_activity["lifecycle"], "needs_captain");
    assert_eq!(demo_activity["project"], "keel");

    let demo_decisions = get(demo_addr, "/api/decisions");
    assert!(
        !demo_decisions["mcp_proposals"]
            .as_array()
            .context("demo mcp_proposals")?
            .is_empty()
    );

    let demo_evidence = get(demo_addr, "/api/method-evidence");
    let demo_exp = &demo_evidence["experiments"][0];
    assert_eq!(demo_exp["l0_lines_saved"], 12);
    assert!(demo_exp["pass_rate_delta"].is_number());
    assert!(demo_exp["retry_delta"].is_number());
    assert!(demo_exp["suite_path"].is_string());
    assert!(demo_exp["results_path"].is_string());
    assert_eq!(demo_exp["can_propose"], true);

    for (action_id, params) in [
        (
            "experiment.run",
            json!({"kind": "experiment", "path": "docs/experiment-case.json"}),
        ),
        (
            "experiment.propose",
            json!({"decision": "retire", "component_id": "test-repair", "kind": "suite", "target_path": "examples/benchmarks/suite.json", "results_path": "~/.keel/experiments/checks-score.json", "l0_lines_saved": 12}),
        ),
        (
            "mcp.proposal_decide",
            json!({"proposal_id": "1111111111111111111111111111111111111111111111111111111111111111", "approve": true}),
        ),
    ] {
        let plan = local_post(
            demo_addr,
            "/api/actions/plan",
            &demo_csrf,
            &json!({"action_id": action_id, "params": params}),
        );
        assert_eq!(plan.code, 200, "{action_id}: {:?}", plan.body);
        let confirm = local_post(
            demo_addr,
            "/api/actions/confirm",
            &demo_csrf,
            &json!({"plan_id": plan.body["plan_id"]}),
        );
        assert_eq!(confirm.code, 200, "{action_id}: {:?}", confirm.body);
        assert_eq!(confirm.body["status"], "succeeded");
    }

    let _ = demo_server.kill();
    let _ = demo_server.wait();
    Ok(())
}
