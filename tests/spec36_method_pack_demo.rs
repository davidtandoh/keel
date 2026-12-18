#![cfg(feature = "ui")]
#![expect(
    dead_code,
    reason = "the shared Studio fixture includes an unused CLI stub"
)]

include!("support/interactive.rs");

use std::os::unix::fs::symlink;

fn get(addr: SocketAddr, path: &str) -> Value {
    let reply = request(addr, "GET", path, &local(addr), &[], None);
    assert_eq!(reply.code, 200, "{path}: {}", reply.body);
    reply.body
}

fn plan(addr: SocketAddr, key: &str, id: &str, params: Value) -> Value {
    let reply = local_post(
        addr,
        "/api/actions/plan",
        key,
        &json!({"action_id":id,"params":params}),
    );
    assert_eq!(reply.code, 200, "{id}: {}", reply.body);
    assert_eq!(reply.body["requires_confirm"], true);
    reply.body
}

fn confirm(addr: SocketAddr, key: &str, plan: &Value) -> Value {
    let reply = local_post(
        addr,
        "/api/actions/confirm",
        key,
        &json!({"plan_id":plan["plan_id"]}),
    );
    assert_eq!(reply.code, 200);
    assert_eq!(reply.body["action_id"], plan["action_id"]);
    reply.body
}

fn stop(mut child: Child) {
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

fn kit(f: &Fixture) -> PathBuf {
    let root = f.root.join("workspace/kit");
    for dir in [
        "global-instructions/rules",
        "skills/review",
        "hooks",
        "playbooks",
        "design-pack",
    ] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for (path, data) in [
        ("global-instructions/core.md", "# Core\nOne\nTwo\n"),
        (
            "global-instructions/rules/testing.md",
            "# Testing\nCheck boundaries",
        ),
        (
            "skills/review/SKILL.md",
            "---\nname: review\ndescription: Review a patch\n---\n",
        ),
        ("hooks/check.sh", "#!/bin/sh\nexit 1\n"),
        ("playbooks/release.md", "# Release\n"),
        ("design-pack/layout.md", "# Layout\n"),
    ] {
        fs::write(root.join(path), data).unwrap();
    }
    root
}

#[test]
fn pack_discovery_and_home_redaction() {
    let f = Fixture::new();
    let root = kit(&f);
    symlink(root.join("skills/review"), root.join("skills/linked")).unwrap();
    fs::write(root.join("playbooks/large.md"), vec![b'x'; 128 * 1024 + 1]).unwrap();
    let day0 = keel::setup_hub::inspect_state(None, Some(&f.root)).unwrap();
    let state = json!(day0);
    assert_eq!(state["display_config_path"], "~/.config/keel/fleet.yaml");
    let pack = &state["method"]["pack"];
    assert_eq!(pack["l0_line_budget"], 100);
    assert_eq!(pack["effective_kit_root"], "~/workspace/kit");
    assert_eq!(pack["truncated"], false);
    assert_eq!(pack["enable_quiet_craft"], false);
    let categories = pack["categories"].as_array().unwrap();
    assert_eq!(
        categories
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["rules", "skills", "playbooks", "design-pack", "hooks"]
    );
    assert!(categories.iter().all(|c| {
        c["assets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["installed"] == true)
    }));
    assert!(!pack.to_string().contains("linked"));
    assert!(!pack.to_string().contains("large"));
    assert_eq!(categories[0]["assets"][0]["l0_lines"], 3);
    assert_eq!(categories[1]["assets"][0]["summary"], "Review a patch");
    let outside = f.root.with_extension("other").join("fleet.yaml");
    let state = json!(keel::setup_hub::inspect_state(Some(&outside), Some(&f.root)).unwrap());
    assert_eq!(state["display_config_path"], state["config_path"]);
}

#[test]
fn demo_skips_even_startup_config_discovery() {
    let f = Fixture::new();
    let config = f.root.join(".config/keel");
    fs::create_dir_all(&config).unwrap();
    symlink(f.root.join("unreadable"), config.join("fleet.yaml")).unwrap();
    let out = f
        .command()
        .args(["ui", "--demo", "--once-json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let overview: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(overview["status"]["hosts"].as_array().unwrap().len(), 3);
}

const CONFIG: &str = "schema_version: '2'
rung: 1
hosts:
  local:
    profile: laptop
    connection: {kind: local}
method:
  kit_root: workspace/kit
  skill_roots: [~/extra]
";

fn configured(f: &Fixture) -> PathBuf {
    kit(f);
    fs::create_dir_all(f.root.join("extra/outline")).unwrap();
    fs::write(f.root.join("extra/outline/SKILL.md"), "# Outline").unwrap();
    let config = f.root.join("fleet.yaml");
    fs::write(&config, CONFIG).unwrap();
    config
}

fn selection(ids: &[&str]) -> Value {
    json!({"selected_assets":ids,"enable_quiet_craft":false})
}

#[test]
fn pack_plan_is_bound_to_sources_and_writes_only_the_reviewed_manifest() {
    let f = Fixture::new();
    let config = configured(&f);
    let (server, addr) = f.ui(&["--config", "fleet.yaml"], None);
    let key = token(addr);
    let catalog = get(addr, "/api/actions");
    let schema = &catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action_id"] == "setup.method_pack")
        .unwrap()["schema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["selected_assets"]["maxItems"], 128);
    let initial = get(addr, "/api/setup/state");
    assert_eq!(initial["display_config_path"], "~/fleet.yaml");
    assert_eq!(
        initial["method"]["pack"]["categories"][1]["assets"][0]["id"],
        "skills-outline"
    );
    let p = plan(
        addr,
        &key,
        "setup.method_pack",
        selection(&["skills-outline", "rules-core"]),
    );
    assert_eq!(p["preview"]["estimated_l0_lines"], 4);
    assert_eq!(p["preview"]["estimated_l0_tokens"], 52);
    assert_eq!(p["preview_digest"].as_str().unwrap().len(), 64);
    let path = PathBuf::from(p["affected_paths"][0].as_str().unwrap());
    assert_eq!(path.parent(), Some(f.root.as_path()));
    assert!(!path.exists());
    assert_eq!(
        get(addr, "/api/setup/state")["method"]["pack"],
        initial["method"]["pack"]
    );
    let stale = plan(addr, &key, "setup.method_pack", selection(&[]));
    let receipt = confirm(addr, &key, &p);
    assert_eq!(receipt["status"], "succeeded", "{receipt}");
    assert_eq!(
        get(addr, "/api/receipts")["receipts"][0]["receipt_id"],
        receipt["receipt_id"]
    );
    assert_eq!(confirm(addr, &key, &stale)["status"], "failed");
    assert_eq!(
        local_post(
            addr,
            "/api/actions/confirm",
            &key,
            &json!({"plan_id":p["plan_id"]})
        )
        .code,
        409
    );
    let written = fs::read_to_string(&path).unwrap();
    assert_eq!(written, p["preview"]["rendered_yaml"]);
    assert_eq!(
        keel::dispatch::sha256(written.as_bytes()),
        p["preview"]["expected_yaml_sha256"]
    );
    let after = get(addr, "/api/setup/state");
    assert_eq!(after["method"]["pack"]["estimated_l0_lines"], 4);
    let other = json!({"kit_root":"~/workspace/kit","selected_assets":["skills-review","design-pack-quiet-craft"],"enable_quiet_craft":true});
    let change = plan(addr, &key, "setup.method_pack", other.clone());
    fs::write(
        f.root.join("workspace/kit/skills/review/SKILL.md"),
        "Different skill",
    )
    .unwrap();
    assert_eq!(confirm(addr, &key, &change)["status"], "failed");
    assert_eq!(fs::read_to_string(&path).unwrap(), written);
    let change = plan(addr, &key, "setup.method_pack", other.clone());
    fs::write(&config, format!("{CONFIG}\n# Fleet changed\n")).unwrap();
    assert_eq!(confirm(addr, &key, &change)["status"], "failed");
    let change = plan(addr, &key, "setup.method_pack", other);
    assert_eq!(confirm(addr, &key, &change)["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(keel::managed_fs::backup_path(&path).unwrap()).unwrap(),
        written
    );
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        format!("{CONFIG}\n# Fleet changed\n")
    );
    let after = get(addr, "/api/setup/state");
    assert_eq!(after["method"]["pack"]["estimated_l0_lines"], 5);
    assert_eq!(after["method"]["pack"]["enable_quiet_craft"], true);
    stop(server);
}

#[test]
fn saved_pack_root_and_selected_assets_drive_setup_and_preview() {
    let f = Fixture::new();
    configured(&f);
    let root = f.root.join("alternate/design-pack");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("quiet-craft.md"), "# Quiet Craft").unwrap();
    fs::write(root.join("other.md"), "# Other").unwrap();
    let (server, addr) = f.ui(&["--config", "fleet.yaml"], None);
    let key = token(addr);
    for enabled in [true, false] {
        let mut params = selection(&["design-pack-other"]);
        if enabled {
            params["kit_root"] = json!("~/alternate");
            params["selected_assets"] = json!(["design-pack-other", "design-pack-quiet-craft"]);
        }
        // A stale second checkbox must not change the selected assets or cost.
        params["enable_quiet_craft"] = json!(!enabled);
        let p = plan(addr, &key, "setup.method_pack", params);
        let lines = if enabled { 8 } else { 4 };
        assert_eq!(p["preview"]["estimated_l0_lines"], lines);
        let yaml: Value =
            serde_yaml_ng::from_str(p["preview"]["rendered_yaml"].as_str().unwrap()).unwrap();
        assert_eq!(yaml["enable_quiet_craft"], enabled);
        assert_eq!(confirm(addr, &key, &p)["status"], "succeeded");
        let method = &get(addr, "/api/setup/state")["method"];
        assert_eq!(method["kit_root"], "workspace/kit");
        let pack = &method["pack"];
        assert_eq!(pack["effective_kit_root"], "~/alternate");
        assert_eq!(pack["enable_quiet_craft"], enabled);
        assert_eq!(pack["estimated_l0_lines"], lines);
        assert_eq!(pack["estimated_l0_tokens"], lines * 13);
        let assets = pack["categories"][3]["assets"].as_array().unwrap();
        assert_eq!(assets[1]["id"], "design-pack-quiet-craft");
        assert_eq!(assets[1]["selected"], enabled);
    }
    stop(server);
}

#[test]
fn pack_rejects_unsafe_or_ambiguous_inputs_and_link_substitution() {
    let f = Fixture::new();
    configured(&f);
    symlink(f.root.join("workspace/kit"), f.root.join("alias")).unwrap();
    let credential = "local-fixture".repeat(2);
    let (server, addr) = f.ui(
        &["--config", "fleet.yaml", "--allow-tailnet-actions"],
        Some(&credential),
    );
    let key = token(addr);
    for params in [
        selection(&["unknown"]),
        selection(&["../rules"]),
        selection(&["rules-core", "rules-core"]),
        selection(&[&"z".repeat(65)]),
        selection(&["rules-core"; 129]),
        json!({"selected_assets":[],"enable_quiet_craft":true,"extra":true}),
        json!({"kit_root":"~/alias","selected_assets":[],"enable_quiet_craft":false}),
        json!({"kit_root":null,"selected_assets":[],"enable_quiet_craft":true}),
        json!({"kit_root":"../","selected_assets":[],"enable_quiet_craft":false}),
    ] {
        let reply = local_post(
            addr,
            "/api/actions/plan",
            &key,
            &json!({"action_id":"setup.method_pack","params":params}),
        );
        assert_eq!(reply.code, 400, "{params}");
    }
    let forwarded = |endpoint, body: Value| {
        request(
            addr,
            "POST",
            endpoint,
            "studio.example.ts.net",
            &[("Authorization", &format!("Bearer {credential}"))],
            Some(&body),
        )
    };
    assert_eq!(
        forwarded(
            "/api/actions/plan",
            json!({"action_id":"setup.method_pack","params":selection(&[])})
        )
        .code,
        403
    );
    let p = plan(addr, &key, "setup.method_pack", selection(&["rules-core"]));
    assert_eq!(
        forwarded("/api/actions/confirm", json!({"plan_id":p["plan_id"]})).code,
        403
    );
    let target = p["affected_paths"][0].as_str().unwrap();
    symlink(f.root.join("untouched"), target).unwrap();
    assert_eq!(confirm(addr, &key, &p)["status"], "failed");
    assert!(!f.root.join("untouched").exists());
    assert!(fs::symlink_metadata(target).unwrap().is_symlink());
    stop(server);
}

#[test]
fn bounded_pack_discovery_and_budget_warning() {
    let f = Fixture::new();
    let config = configured(&f);
    let root = f.root.join("workspace/kit");
    fs::write(root.join("global-instructions/core.md"), "x\n".repeat(101)).unwrap();
    fs::write(root.join("rules.md"), "ignored").unwrap();
    for i in (0..150).rev() {
        fs::write(root.join(format!("skills/item-{i:03}.md")), "# Skill").unwrap();
    }
    let state = keel::setup_hub::inspect_state(Some(&config), Some(&f.root)).unwrap();
    let pack = state.method.pack;
    assert_eq!(json!(pack)["truncated"], true);
    let skills = &pack.categories[1].assets;
    for (i, skill) in skills.iter().enumerate() {
        assert_eq!(skill.id, format!("skills-item-{i:03}"));
    }
    let assets: Vec<_> = pack.categories.iter().flat_map(|c| &c.assets).collect();
    assert_eq!(assets.len(), 128);
    assert!(assets.iter().any(|a| a.id == "design-pack-quiet-craft"));
    assert_eq!(
        pack.estimated_l0_lines,
        assets
            .iter()
            .filter(|a| a.selected)
            .map(|a| a.l0_lines)
            .sum::<usize>()
    );
    assert_eq!(pack.estimated_l0_tokens, pack.estimated_l0_lines * 13);
    let (server, addr) = f.ui(&["--config", config.to_str().unwrap()], None);
    let plan = plan(
        addr,
        &token(addr),
        "setup.method_pack",
        selection(&["rules-core"]),
    );
    stop(server);
    let preview = &plan["preview"];
    assert_eq!(preview["estimated_l0_lines"], 101);
    assert!(!preview["warnings"].as_array().unwrap().is_empty());
}

#[test]
fn truncated_inventory_preserves_unseen_saved_ids_only_for_the_same_kit() {
    let f = Fixture::new();
    configured(&f);
    let (server, addr) = f.ui(&["--config", "fleet.yaml"], None);
    let key = token(addr);
    let save = |params| {
        let p = plan(addr, &key, "setup.method_pack", params);
        assert_eq!(confirm(addr, &key, &p)["status"], "succeeded");
        serde_yaml_ng::from_str::<Value>(p["preview"]["rendered_yaml"].as_str().unwrap()).unwrap()
    };
    save(selection(&["skills-review", "rules-core"]));
    let skills = f.root.join("workspace/kit/skills");
    for i in 0..150 {
        fs::write(skills.join(format!("a{i}.md")), "# Skill").unwrap();
    }
    let state = get(addr, "/api/setup/state");
    let pack = &state["method"]["pack"];
    assert_eq!(pack["truncated"], true);
    assert_eq!(pack["unseen_selected_assets"], json!(["skills-review"]));
    let mut edit = selection(&["hooks-check"]);
    edit["kit_root"] = json!("~/workspace/kit");
    assert_eq!(
        save(edit)["selected_assets"],
        json!(["hooks-check", "skills-review"])
    );
    let forged = local_post(
        addr,
        "/api/actions/plan",
        &key,
        &json!({
            "action_id":"setup.method_pack", "params":selection(&["skills-unknown"])
        }),
    );
    assert_eq!(forged.code, 400);
    fs::rename(&skills, f.root.join("hidden")).unwrap();
    fs::create_dir_all(&skills).unwrap();
    fs::rename(f.root.join("hidden/review"), skills.join("review")).unwrap();
    let restored = get(addr, "/api/setup/state");
    let pack = &restored["method"]["pack"];
    assert_eq!(pack["truncated"], false);
    assert!(
        pack["categories"][1]["assets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "skills-review" && a["selected"] == true)
    );
    let mut other = selection(&[]);
    other["kit_root"] = json!("~/other");
    fs::create_dir_all(f.root.join("other")).unwrap();
    fs::rename(f.root.join("hidden"), f.root.join("other/skills")).unwrap();
    assert_eq!(save(other)["selected_assets"], json!([]));
    stop(server);
}

#[test]
fn automatic_kit_selection_sorts_before_limiting_workspace_candidates() {
    let f = Fixture::new();
    for i in (0..300).rev() {
        fs::write(f.root.join(format!("workspace/z{i}")), "").unwrap();
    }
    kit(&f);
    let state = keel::setup_hub::inspect_state(None, Some(&f.root)).unwrap();
    assert_eq!(
        state.method.pack.effective_kit_root.as_deref(),
        Some("~/workspace/kit")
    );
}

#[test]
fn directory_overflow_never_returns_an_arbitrary_prefix() {
    let f = Fixture::new();
    let config = configured(&f);
    let skills = f.root.join("workspace/kit/skills");
    let inventory = || {
        keel::setup_hub::inspect_state(Some(&config), Some(&f.root))
            .unwrap()
            .method
            .pack
    };
    // One existing review skill plus 1,023 non-assets fit the metadata limit.
    for i in 0..1023 {
        fs::write(skills.join(format!("ignored-{i}")), "").unwrap();
    }
    let complete = inventory();
    assert!(!complete.truncated);
    assert!(
        complete.categories[1]
            .assets
            .iter()
            .any(|a| a.id == "skills-review")
    );
    fs::write(skills.join("one-more"), "").unwrap();
    let partial = inventory();
    assert!(partial.truncated);
    assert_eq!(partial.categories[1].assets.len(), 1);
    assert_eq!(partial.categories[1].assets[0].id, "skills-outline");
}

fn check_linux(addr: SocketAddr, amber: bool) {
    let overview = get(addr, "/api/overview");
    let status = get(addr, "/api/status")["status"].clone();
    assert_eq!(overview["status"], status);
    let linux = &status["hosts"][2];
    assert_eq!(linux["id"], "linux-box");
    assert_eq!(linux["health"], if amber { "amber" } else { "green" });
    assert_eq!(
        linux["data"]["metrics"]["swap_used_bytes"],
        (if amber { 3420 } else { 180 }) * keel::schema::MIB
    );
    let inspect = get(addr, "/api/inspect");
    assert_eq!(overview["inspect"], inspect["inspect"]);
    let bytes = &inspect["inspect"]["estimated_reclaimable_bytes"];
    assert_eq!(bytes.as_u64().unwrap() > 0, amber);
    assert_eq!(
        get(addr, "/api/housekeep?host=linux-box")["estimated_reclaimable_bytes"],
        *bytes
    );
}

#[test]
fn demo_project_checklists_and_tool_versions_match_the_inspectors() {
    let f = Fixture::new();
    let (server, addr) = f.ui(&["--demo"], None);
    let projects = get(addr, "/api/projects");
    assert_eq!(projects["hubs"], 1);
    for project in projects["projects"].as_array().unwrap() {
        let audit = &project["hub_audit"];
        let sections = audit["sections"].as_array().unwrap();
        assert_eq!(audit["missing_sections"], json!([]));
        assert_eq!(audit["placeholder_count"], 0);
        if project["kind"] == "context_hub" {
            assert_eq!(project["name"], "method-hub");
            assert!(!sections.is_empty());
            assert!(
                sections
                    .iter()
                    .all(|s| s["section"].is_string() && s["present"] == true)
            );
        } else {
            assert!(sections.is_empty());
            assert!(
                project["context_hub"]
                    .as_str()
                    .unwrap()
                    .contains("method-hub")
            );
        }
    }
    let overview = get(addr, "/api/overview");
    let matrix = &overview["tool_matrix"];
    for host in overview["status"]["hosts"].as_array().unwrap() {
        for (tool, entry) in host["data"]["tools"].as_object().unwrap() {
            assert_eq!(matrix[tool]["hosts"][host["id"].as_str().unwrap()], *entry);
        }
    }
    let advice = get(addr, "/api/advise");
    let fixes = advice["drift"]["tools"]["remediation"].as_array().unwrap();
    for (tool, version) in [("codex", "0.96.2"), ("kiro-cli", "1.9.4")] {
        assert_eq!(matrix[tool]["drift"], true);
        assert_eq!(matrix[tool]["hosts"]["linux-box"]["version"], version);
        assert!(fixes.iter().any(|fix| fix["tool"] == tool
            && fix["argv"] == json!(["keel", "component", "sync", "--config", "fleet.yaml"])));
    }
    stop(server);
}

#[test]
fn demo_search_hits_open_the_same_paginated_turns() {
    let f = Fixture::new();
    let (server, addr) = f.ui(&["--demo"], None);
    let recent = get(addr, "/api/sessions");
    for session in recent["recent"].as_array().unwrap() {
        let path = format!("/api/sessions/{}", session["session_id"].as_str().unwrap());
        let full = get(addr, &path);
        assert_eq!(full["status"], "ok");
        assert_eq!(full["id"], session["session_id"]);
        assert_eq!(full["total_turns"], session["turn_count"]);
        assert_eq!(full["from"], 0);
        assert_eq!(full["to"], 8);
        let turns = full["turns"].as_array().unwrap();
        assert_eq!(turns.len(), 8);
        let page = get(addr, &format!("{path}?from=5&to=45"));
        assert_eq!(page["from"], 5);
        assert_eq!(page["to"], 8);
        assert_eq!(page["turns"], json!(turns[5..]));
    }
    let result = get(addr, "/api/sessions/search?q=CARGO%20test&limit=1");
    let hits = result["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(hit["harness"], "codex");
    assert!(hit["snippet"].as_str().unwrap().contains("cargo test"));
    let id = hit["session_id"].as_str().unwrap();
    let index = hit["turn_index"].as_u64().unwrap();
    let page = get(
        addr,
        &format!("/api/sessions/{id}?from={index}&to={}", index + 1),
    );
    assert_eq!(page["turns"].as_array().unwrap().len(), 1);
    let turn = &page["turns"][0];
    assert_eq!(turn["index"], index);
    assert_eq!(turn["role"], hit["role"]);
    assert_eq!(turn["timestamp_utc"], hit["timestamp_utc"]);
    assert_eq!(turn["text"], hit["snippet"]);
    assert_eq!(
        get(addr, "/api/sessions/search?q=absent")["hits"],
        json!([])
    );
    stop(server);
}

#[test]
fn demo_quiet_craft_budget_follows_the_checked_assets() {
    let f = Fixture::new();
    let (server, addr) = f.ui(&["--demo"], None);
    let key = token(addr);
    let state = get(addr, "/api/setup/state");
    let selected: Vec<_> = state["method"]["pack"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|c| c["assets"].as_array().unwrap())
        .filter(|a| a["selected"] == true && a["id"] != "design-pack-quiet-craft")
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    let p = plan(
        addr,
        &key,
        "setup.method_pack",
        json!({
            "selected_assets":selected, "enable_quiet_craft":true
        }),
    );
    assert_eq!(p["preview"]["estimated_l0_lines"], 50);
    assert_eq!(p["preview"]["estimated_l0_tokens"], 650);
    assert_eq!(confirm(addr, &key, &p)["status"], "succeeded");
    let after = get(addr, "/api/setup/state");
    assert_eq!(after["method"]["pack"]["enable_quiet_craft"], false);
    assert_eq!(after["method"]["pack"]["estimated_l0_lines"], 50);
    stop(server);
}

#[test]
fn demo_security_plans_verify_recipes_and_update_only_memory() {
    let f = Fixture::new();
    let (server, addr) = f.ui(&["--demo"], None);
    let key = token(addr);
    let catalog = get(addr, "/api/actions");
    for id in ["security.scan", "security.watchdog", "security.bootstrap"] {
        assert!(
            catalog
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["action_id"] == id)
        );
    }
    let initial = get(addr, "/api/security");
    for (enable, interval) in [(false, 900), (true, 600)] {
        let before = get(addr, "/api/security");
        let p = plan(
            addr,
            &key,
            "security.watchdog",
            json!({"enable":enable,"interval_seconds":interval}),
        );
        assert_eq!(p["preview"]["enable"], enable);
        assert_eq!(
            p["preview"]["units"][0]["path"],
            before["watchdog"]["unit_path"]
        );
        assert_eq!(get(addr, "/api/security"), before);
        assert_eq!(confirm(addr, &key, &p)["status"], "succeeded");
        let after = get(addr, "/api/security?refresh=1");
        assert_eq!(after["watchdog"]["installed"], enable);
        assert_eq!(after["watchdog"]["interval_seconds"], interval);
    }
    let before = get(addr, "/api/security");
    let p = plan(addr, &key, "security.bootstrap", json!({"sensor":"lynis"}));
    assert_eq!(p["preview"]["operation"], "prerequisite_check");
    assert_eq!(p["preview"]["recipe"]["installed"], false);
    assert_eq!(
        p["preview"]["commands"][0],
        "command -v lynis || command -v brew"
    );
    assert_eq!(get(addr, "/api/security"), before);
    assert_eq!(confirm(addr, &key, &p)["status"], "succeeded");
    let report = get(addr, "/api/security");
    let checked = report["sensors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "lynis")
        .unwrap();
    assert_eq!(checked["installed"], false);
    assert_eq!(checked["prerequisites_met"], true);
    assert!(checked["verified_utc"].is_string());
    assert_eq!(
        plan(addr, &key, "security.scan", json!({}))["preview"],
        report
    );
    let missing = plan(addr, &key, "security.bootstrap", json!({"sensor":"falco"}));
    assert_eq!(missing["preview"]["recipe"]["prerequisites_met"], false);
    assert_eq!(confirm(addr, &key, &missing)["status"], "failed");
    for (id, params) in [
        (
            "security.watchdog",
            json!({"enable":true,"interval_seconds":299}),
        ),
        ("security.bootstrap", json!({"sensor":"unknown"})),
        (
            "security.bootstrap",
            json!({"sensor":"osquery","install":true}),
        ),
    ] {
        assert_eq!(
            local_post(
                addr,
                "/api/actions/plan",
                &key,
                &json!({"action_id":id,"params":params})
            )
            .code,
            400
        );
    }
    stop(server);
    assert!(!f.root.join(".keel").exists());
    assert!(!f.root.join("Library").exists());
    assert!(!f.root.join(".config").exists());
    let (server, addr) = f.ui(&["--demo"], None);
    assert_eq!(get(addr, "/api/security"), initial);
    stop(server);
}

#[test]
fn every_demo_route_is_repeatable_and_matches_studio() {
    let f = Fixture::new();
    let (server, addr) = f.ui(&["--demo", "--config", "unreadable.yaml"], None);
    let (second, other) = f.ui(&["--demo"], None);
    for path in [
        "shell",
        "status",
        "inspect",
        "overview",
        "hosts",
        "floor",
        "housekeep",
        "network",
        "workers",
        "workers/activity",
        "quota",
        "accounts",
        "coordinators",
        "decisions",
        "projects",
        "factories",
        "loops",
        "slo",
        "ci",
        "traces",
        "traces/trace-loop-01",
        "retro",
        "method",
        "method-evidence",
        "setup/state",
        "setup",
        "security",
        "tracing",
        "control",
        "sessions",
        "sessions/search?q=quota",
        "jobs",
        "front-door",
        "advise",
        "fleet-freshness",
        "adapters/health",
        "health",
        "actions",
        "receipts",
    ] {
        let path = format!("/api/{path}");
        let value = get(addr, &path);
        assert!(!value.is_null(), "{path}");
        assert_eq!(value, get(other, &path), "{path}");
        let text = value.to_string();
        assert!(!text.contains(f.root.to_str().unwrap()));
        assert!(!text.contains("unreadable.yaml"));
        assert!(!text.contains("private-marker"));
        assert!(text.len() < 128 * 1024);
    }
    for route in ["/api/method-evidence", "/api/housekeep"] {
        // Studio treats a top-level status string as failed evidence here.
        assert!(!get(addr, route)["status"].is_string());
    }
    assert!(
        get(addr, "/api/advise")["fleet_health"]["hosts"][2]["warnings"][0]["reason"].is_string()
    );
    let setup = get(addr, "/api/setup/state");
    assert_eq!(setup["display_config_path"], "~/.config/keel/fleet.yaml");
    assert_eq!(setup["method"]["pack"], get(addr, "/api/method")["pack"]);
    assert_eq!(setup["method"]["pack"]["estimated_l0_lines"], 54);
    assert_eq!(
        setup["method"]["pack"]["effective_kit_root"],
        setup["method"]["kit_root"]
    );
    assert_eq!(setup["method"]["pack"]["enable_quiet_craft"], true);
    let overview = get(addr, "/api/overview");
    let network = get(addr, "/api/network");
    for (idx, (host, profile)) in [
        ("macbook-pro", "laptop"),
        ("mac-mini", "station"),
        ("linux-box", "linux-worker"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(overview["hosts_meta"][host]["profile"], profile);
        assert_eq!(overview["status"]["hosts"][idx]["id"], host);
        assert_eq!(setup["hosts"][idx]["id"], host);
        let sample = &network["hosts"][idx]["data"]["latest"];
        assert_eq!(sample["gateway_mtu"], true);
        assert_eq!(sample["direct"], 2);
        assert_eq!(sample["relay"], 0);
        assert!(sample["rtt_ms"].as_u64().unwrap() < 50);
    }
    let roster = get(addr, "/api/workers");
    let workers = roster["workers"].as_array().unwrap();
    assert_eq!(workers.len(), 5);
    for w in workers {
        let path = format!(
            "/api/workers/activity?host={}&pid={}",
            w["host"].as_str().unwrap(),
            w["pid"]
        );
        let activity = get(addr, &path);
        assert_eq!(activity["pid"], w["pid"]);
        assert!(activity["events"].as_array().unwrap().len() >= 2);
    }
    let traces = get(addr, "/api/traces");
    assert_eq!(traces["analytics"]["loop_count"], 1);
    assert_eq!(
        traces["traces"][0]["summary_title"],
        "Fix cargo test retry loop"
    );
    let story = get(addr, "/api/traces/trace-loop-01");
    assert_eq!(story["loop_fingerprint"]["kind"], "alternating_cycle");
    assert_eq!(
        story["loop_fingerprint"]["cycle_tools"],
        json!(["edit", "cargo test"])
    );
    assert_eq!(story["steps"].as_array().unwrap().len(), 6);
    for row in traces["traces"].as_array().unwrap() {
        let story = get(
            addr,
            &format!("/api/traces/{}", row["trace_id"].as_str().unwrap()),
        );
        let steps = story["steps"].as_array().unwrap();
        for key in [
            "span_count",
            "tool_calls",
            "duration_ms",
            "loop_fingerprint",
            "state",
            "failing_tools",
        ] {
            assert_eq!(row[key], story[key], "{key}");
        }
        assert_eq!(row["span_count"], steps.len());
        assert_eq!(
            row["tool_calls"],
            steps.iter().filter(|s| s["kind"] == "tool").count()
        );
        assert_eq!(
            row["duration_ms"],
            steps
                .iter()
                .map(|s| s["duration_ms"].as_u64().unwrap())
                .sum::<u64>()
        );
        assert_eq!(
            row["state"],
            if steps.iter().any(|s| s["status"] == "error") {
                "ERROR"
            } else {
                "OK"
            }
        );
    }
    assert_eq!(
        get(addr, "/api/traces?project=gateway")["analytics"]["loop_count"],
        0
    );
    let security = get(addr, "/api/security?refresh=1");
    assert_eq!(security["posture"]["grade"], "clean");
    assert_eq!(security["posture"]["scanned_utc"], "2026-12-16T08:00:00Z");
    assert_eq!(security["watchdog"]["interval_seconds"], 900);
    assert_eq!(security["findings"], json!([]));
    stop(second);
    stop(server);
}

#[test]
fn demo_cleanup_pin_and_setup_are_disposable_and_single_use() {
    let f = Fixture::new();
    for dir in [".config/keel", ".ssh", ".codex", ".claude", ".keel"] {
        fs::create_dir_all(f.root.join(dir)).unwrap();
        fs::write(f.root.join(dir).join("private-marker"), "private-marker").unwrap();
    }
    let cfg = f.root.join(".config/keel/fleet.yaml");
    fs::write(&cfg, "private-marker").unwrap();
    let (server, addr) = f.ui(&["--demo"], None);
    let key = token(addr);
    let linux = json!({"host":"linux-box"});
    check_linux(addr, true);
    let dry = plan(addr, &key, "inspect.clean_preview", linux.clone());
    assert_eq!(confirm(addr, &key, &dry)["status"], "succeeded");
    check_linux(addr, true);
    let clean = plan(addr, &key, "inspect.clean", linux);
    check_linux(addr, true);
    let body = json!({"plan_id":clean["plan_id"]});
    let mut codes = std::thread::scope(|s| {
        let run = || local_post(addr, "/api/actions/confirm", &key, &body).code;
        let other = s.spawn(run);
        [run(), other.join().unwrap()]
    });
    codes.sort();
    assert_eq!(codes, [200, 409]);
    check_linux(addr, false);

    let before = get(addr, "/api/retro");
    assert_eq!(before["eval"]["total_cases"], 4);
    assert_eq!(before["ratchet"]["code_guard_pct"], 75);
    let pin = plan(
        addr,
        &key,
        "retro.pin_trace",
        json!({"trace_id":"trace-loop-01","reason":"trace_loop","skill":"test-repair"}),
    );
    assert_eq!(before, get(addr, "/api/retro"));
    assert_eq!(confirm(addr, &key, &pin)["status"], "succeeded");
    let after = get(addr, "/api/retro?refresh=1");
    assert_eq!(after["eval"]["total_cases"], 5);
    assert_eq!(after["findings_recent"][0]["trace_id"], "trace-loop-01");
    for (id, params) in [
        (
            "setup.tracing",
            json!({"primary_host":"macbook-pro","engine":"local","enabled_agents":["codex"]}),
        ),
        (
            "setup.schedules",
            json!({"presets":["backpass_review"],"replace":true}),
        ),
        ("setup.method", json!({"kit_root":"~/workspace/alternate"})),
        ("setup.method_pack", selection(&["rules-core"])),
        ("security.scan", json!({})),
    ] {
        let before = get(addr, "/api/setup/state");
        let preview = plan(addr, &key, id, params);
        assert_eq!(get(addr, "/api/setup/state"), before);
        if id.starts_with("setup.") {
            assert!(preview["preview"]["rendered_yaml"].is_string());
        }
        if id == "setup.schedules" {
            let unit = &preview["preview"]["schedule_previews"][0];
            assert_eq!(unit["recommended_platform"], "launchd");
            assert!(
                unit["launchd_plist"]
                    .as_str()
                    .unwrap()
                    .contains("backpass-review")
            );
        }
        assert_eq!(confirm(addr, &key, &preview)["status"], "succeeded");
    }
    let setup = get(addr, "/api/setup/state");
    assert_eq!(setup["tracing"]["engine"], "local");
    assert_eq!(setup["schedules"]["items"][0]["id"], "backpass-review");
    assert_eq!(setup["method"]["kit_root"], "~/workspace/alternate");
    assert_eq!(
        setup["method"]["pack"]["effective_kit_root"],
        "~/workspace/alternate"
    );
    assert_eq!(setup["method"]["pack"]["enable_quiet_craft"], false);
    assert_eq!(setup["method"]["pack"]["estimated_l0_lines"], 32);
    assert_eq!(
        get(addr, "/api/receipts")["receipts"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    assert_eq!(
        local_post(
            addr,
            "/api/actions/plan",
            &key,
            &json!({"action_id":"job.dispatch"})
        )
        .code,
        400
    );
    assert_ne!(
        local_post(addr, "/api/hosts/probe", &key, &json!({})).code,
        200
    );
    assert_eq!(
        request(addr, "GET", "/api/jobs/unseeded", &local(addr), &[], None).code,
        404
    );
    stop(server);
    assert_eq!(fs::read_to_string(cfg).unwrap(), "private-marker");
    for dir in [".ssh", ".codex", ".claude", ".keel"] {
        assert_eq!(fs::read_dir(f.root.join(dir)).unwrap().count(), 1);
    }
    assert_eq!(
        fs::read_dir(f.root.join(".config/keel")).unwrap().count(),
        2
    );
    let (server, addr) = f.ui(&["--demo", "--read-only"], None);
    check_linux(addr, true);
    assert_eq!(get(addr, "/api/retro"), before);
    assert_eq!(
        request(
            addr,
            "POST",
            "/api/actions/plan",
            &local(addr),
            &[],
            Some(&json!({}))
        )
        .code,
        405
    );
    stop(server);
}

#[test]
fn day_zero_detects_skills_and_saves_an_explicit_kit_without_creating_a_fleet() {
    let f = Fixture::new();
    let skill = f.root.join(".agents/skills/guard");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "# Guard").unwrap();
    let root = kit(&f);
    fs::write(
        root.join("global-instructions/core.md"),
        vec![b'x'; 128 * 1024],
    )
    .unwrap();
    let (server, addr) = f.ui(&[], None);
    let key = token(addr);
    let p = plan(
        addr,
        &key,
        "setup.method_pack",
        json!({
            "kit_root":"~/workspace/kit","selected_assets":["rules-core","skills-guard"],"enable_quiet_craft":false
        }),
    );
    assert_eq!(p["preview"]["estimated_l0_lines"], 2);
    assert_eq!(confirm(addr, &key, &p)["status"], "succeeded");
    assert!(!f.root.join(".config/keel/fleet.yaml").exists());
    let state = get(addr, "/api/setup/state");
    assert_eq!(state["method"]["pack"]["estimated_l0_lines"], 2);
    let empty = plan(addr, &key, "setup.method_pack", selection(&[]));
    assert_eq!(empty["preview"]["estimated_l0_tokens"], 0);
    assert_eq!(confirm(addr, &key, &empty)["status"], "succeeded");
    assert_eq!(
        get(addr, "/api/setup/state")["method"]["pack"]["estimated_l0_lines"],
        0
    );
    stop(server);
}

#[test]
fn selection_cannot_follow_a_linked_parent_or_a_replaced_skill() {
    let f = Fixture::new();
    let cfg = configured(&f);
    let (server, addr) = f.ui(&["--config", cfg.to_str().unwrap()], None);
    let key = token(addr);
    let p = plan(
        addr,
        &key,
        "setup.method_pack",
        selection(&["skills-outline"]),
    );
    fs::rename(f.root.join("extra"), f.root.join("actual")).unwrap();
    symlink(f.root.join("actual"), f.root.join("extra")).unwrap();
    assert_eq!(confirm(addr, &key, &p)["status"], "failed");
    assert!(!PathBuf::from(p["affected_paths"][0].as_str().unwrap()).exists());
    let state = get(addr, "/api/setup/state");
    assert!(!state["method"]["pack"].to_string().contains("outline"));
    stop(server);
}

#[test]
fn setup_round_trips_local_and_remote_exporters_until_explicitly_changed() {
    let f = Fixture::new();
    let config = f.root.join("fleet.yaml");
    fs::write(
        &config,
        "schema_version: '2'
rung: 3
hosts:
  local:
    profile: laptop
    connection: {kind: local}
  station:
    profile: station
    connection: {kind: ssh, identity: station}
  worker:
    profile: linux-worker
    connection: {kind: ssh, identity: worker}
  extra:
    profile: linux-worker
    connection: {kind: ssh, identity: extra}
topology:
  tracing:
    primary_host: station
    engine: keel-hub
    bind_mode: tailnet-only
    export_from: [local,worker]
",
    )
    .unwrap();
    let (server, addr) = f.ui(&["--config", "fleet.yaml"], None);
    let key = token(addr);
    let exporters = || get(addr, "/api/setup/state")["tracing"]["export_from"].clone();
    let save = |engine, ids| {
        let p = plan(
            addr,
            &key,
            "setup.tracing",
            json!({
                "primary_host":"station","engine":engine,"retention_max_gb":17,"export_from":ids
            }),
        );
        assert_eq!(confirm(addr, &key, &p)["status"], "succeeded");
    };
    assert_eq!(exporters(), json!(["local", "worker"]));
    let unrelated = plan(
        addr,
        &key,
        "setup.tracing",
        json!({
            "primary_host":"station","retention_max_gb":16
        }),
    );
    assert_eq!(confirm(addr, &key, &unrelated)["status"], "succeeded");
    assert_eq!(exporters(), json!(["local", "worker"]));
    save("keel-hub", exporters());
    assert_eq!(exporters(), json!(["local", "worker"]));
    let mut ids = exporters();
    ids.as_array_mut().unwrap().push(json!("extra"));
    save("keel-hub", ids);
    assert_eq!(exporters(), json!(["extra", "local", "worker"]));
    save("keel-hub", json!(["worker"]));
    assert_eq!(exporters(), json!(["worker"]));
    save("keel-hub", json!([]));
    assert_eq!(exporters(), json!([]));
    save("keel-hub", json!(["local", "worker"]));
    save("local", exporters());
    assert_eq!(exporters(), json!([]));
    stop(server);
}
