use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const AGY: &str = ".gemini/antigravity-cli/settings.json";
const GEMINI: &str = ".gemini/config/config.json";
const CLAUDE: &str = ".claude/settings.json";
const CODEX: &str = ".codex/config.toml";
const LINK: &str = "../../../.agents/skills/review";

fn put(home: &Path, path: &str, bytes: impl AsRef<[u8]>) {
    let path = home.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn read(home: &Path, path: &str) -> Value {
    serde_json::from_slice(&fs::read(home.join(path)).unwrap()).unwrap()
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut tree = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let bytes = if path.is_symlink() {
            fs::read_link(&path)
                .unwrap()
                .as_os_str()
                .as_encoded_bytes()
                .to_vec()
        } else if path.is_dir() {
            tree.extend(snapshot(&path));
            Vec::new()
        } else {
            fs::read(&path).unwrap()
        };
        tree.insert(path, bytes);
    }
    tree
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    remote: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "keel-profile-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let home = root.join("source home");
        let remote = root.join("target home");
        fs::create_dir(&home).unwrap();
        fs::create_dir_all(remote.join(".local/bin")).unwrap();
        symlink(env!("CARGO_BIN_EXE_keel"), remote.join(".local/bin/keel")).unwrap();
        put(
            &root,
            "fleet.yaml",
            "schema_version: '2'\nrung: 3\nhosts:\n  station: {profile: station, connection: {kind: local}}\n  worker: {profile: linux-worker, connection: {kind: ssh, identity: peer@example.test}}\ntopology:\n  control_plane: {host: station, exposure: localhost}\n",
        );
        // Inspect the actual wire data, without writing even a capture file.
        put(
            &root,
            "ssh",
            r#"#!/bin/sh
for arg do last=$arg; done
export HOME="$REMOTE" KEEL_TEST_HOME="$REMOTE"
case "$last" in
  *sync-host*)
    case "$last" in *SOURCE_VALUE*|*DO_NOT_COPY*) exit 51;; esac
    export LC_ALL=C
    payload=$(cat)
    [ "${#payload}" -le 4194304 ] || exit 54
    case "$payload" in *'"apply":false'*) [ "${#payload}" -le 8192 ] || exit 55;; esac
    case "$payload" in *DO_NOT_COPY*|*remoteControlHostname*|*sidecars*|*private.pem*) exit 52;; esac
    printf '%s' "$payload" | /bin/sh -c "$last";;
  *) exit 53;;
esac
"#,
        );
        fs::set_permissions(root.join("ssh"), fs::Permissions::from_mode(0o700)).unwrap();
        Self { root, home, remote }
    }

    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_keel"));
        c.current_dir(&self.root)
            .env_clear()
            .env("HOME", &self.home)
            .env("KEEL_TEST_HOME", &self.home)
            .env("REMOTE", &self.remote)
            .env("PATH", format!("{}:/bin:/usr/bin", self.root.display()));
        c
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command()
            .args([
                "fleet",
                "sync",
                "--config",
                "fleet.yaml",
                "--include-profiles",
                "--json",
            ])
            .args(args)
            .output()
            .unwrap()
    }

    fn sync(&self, args: &[&str]) -> Value {
        let output = self.cli(args);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        for s in ["DO_NOT_COPY", "SOURCE_VALUE", "TARGET_ONLY", "private.pem"] {
            assert!(!text.contains(s), "{text}");
        }
        serde_json::from_str(&text).unwrap()
    }

    fn seed(&self) {
        let project = self.remote.join("project");
        fs::create_dir(&project).unwrap();
        put(&self.home, AGY, json!({"colorScheme":"night","model":"SOURCE_VALUE","toolPermission":"ask","permissions":{"allow":["view"]},"unlisted":"DO_NOT_COPY","trustedWorkspaces":[project, self.remote.join("missing"), project]}).to_string());
        put(
            &self.remote,
            AGY,
            json!({"model":"old","device":"TARGET_ONLY","trustedWorkspaces":["retained"]})
                .to_string(),
        );
        put(&self.home, GEMINI, json!({"userSettings":{"plugins":{"lint":true,"bad":{"apiToken":"DO_NOT_COPY"}},"permissionGrantsV2Migrated":true,"sandboxEnabledAtV2Migration":false,"remoteControlHostname":"DO_NOT_COPY","sidecars":["DO_NOT_COPY"]},"sidecars":{"id":"DO_NOT_COPY"}}).to_string());
        put(&self.remote,GEMINI,json!({"userSettings":{"plugins":{"local":true},"remoteControlHostname":"TARGET_ONLY"}}).to_string());
        put(&self.home,CLAUDE,json!({"model":"SOURCE_VALUE","theme":"light","alwaysThinkingEnabled":true,"permissions":{"allow":["Read"]},"env":{"API_KEY":"DO_NOT_COPY"},"hooks":["DO_NOT_COPY"]}).to_string());
        put(
            &self.home,
            CODEX,
            "model = 'SOURCE_VALUE'\nmodel_reasoning_effort = 'high'\napi_key = 'DO_NOT_COPY'\n[profiles.local]\nmodel = 'DO_NOT_COPY'\n",
        );
        put(
            &self.remote,
            CODEX,
            "# retained\nmodel = 'old' # preference\n[profiles.host]\nmodel = 'TARGET_ONLY'\n",
        );
        put(&self.home, ".agents/skills/review/SKILL.md", "review");
        put(
            &self.home,
            ".gemini/config/plugins/lint/lib/tool.js",
            "tool",
        );
    }
}

#[test]
fn previews_and_applies_only_portable_fields_with_private_backups() {
    let f = Fixture::new();
    f.seed();
    let before = snapshot(&f.root);
    let preview = f.sync(&["--dry-run"]);
    assert_eq!(preview, f.sync(&[]));
    assert_eq!(snapshot(&f.root), before);
    let diff = &preview["hosts"]["worker"]["profiles_sync"];
    assert_eq!(diff["trusted_workspaces_added"], 1);
    assert!(diff["setting_keys"].as_array().unwrap().len() >= 12);
    assert_eq!(
        preview["hosts"]["station"]["profiles_sync"]["setting_keys"],
        json!([])
    );
    let applied = f.sync(&["--apply"]);
    assert_eq!(applied["hosts"]["worker"]["profiles_sync"], *diff);
    let receipt = Path::new(applied["receipt_path"].as_str().unwrap());
    assert_eq!(
        read(receipt.parent().unwrap(), receipt.to_str().unwrap())["hosts"],
        applied["hosts"]
    );
    let agy = read(&f.remote, AGY);
    assert_eq!(
        agy,
        json!({"device":"TARGET_ONLY","model":"SOURCE_VALUE","colorScheme":"night","toolPermission":"ask","permissions":{"allow":["view"]},"trustedWorkspaces":["retained",f.remote.join("project")]})
    );
    assert_eq!(
        read(&f.remote, GEMINI),
        json!({"userSettings":{"plugins":{"lint":true,"local":true},"permissionGrantsV2Migrated":true,"sandboxEnabledAtV2Migration":false,"remoteControlHostname":"TARGET_ONLY"}})
    );
    assert_eq!(
        read(&f.remote, CLAUDE),
        json!({"model":"SOURCE_VALUE","theme":"light","alwaysThinkingEnabled":true,"permissions":{"allow":["Read"]}})
    );
    let text = fs::read_to_string(f.remote.join(CODEX)).unwrap();
    let config: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(config["model"].as_str(), Some("SOURCE_VALUE"));
    assert_eq!(config["model_reasoning_effort"].as_str(), Some("high"));
    assert!(
        text.contains("TARGET_ONLY")
            && text.contains("# preference")
            && !text.contains("DO_NOT_COPY")
    );
    for rel in [AGY, GEMINI, CODEX] {
        let file = f.remote.join(rel);
        let prefix = format!("{}.bak-", file.display());
        let backup = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_str().unwrap().starts_with(&prefix))
            .unwrap();
        let stamp = backup.to_str().unwrap().strip_prefix(&prefix).unwrap();
        assert!(stamp.len() == 14 && stamp.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(fs::read(&backup).unwrap(), before[&file]);
        for p in [file, backup] {
            assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
    let after = snapshot(&f.remote);
    let again = f.sync(&["--apply"]);
    assert_eq!(
        again["hosts"]["worker"]["profiles_sync"]["setting_keys"],
        json!([])
    );
    assert_eq!(snapshot(&f.remote), after);
}

#[test]
fn skills_and_plugins_are_additive_and_links_stay_under_skill_roots() -> anyhow::Result<()> {
    let f = Fixture::new();
    f.seed();
    let skills = ".gemini/config/skills";
    let plugins = ".gemini/config/plugins/lint";
    put(&f.home, ".agents/skills/keep/new", "new");
    put(&f.remote, ".agents/skills/keep/SKILL.md", "original");
    put(&f.remote, ".agents/skills/target-only/SKILL.md", "stay");
    put(&f.home, ".gemini/config/plugins/installed/old", "new");
    put(&f.home, ".gemini/config/plugins/installed/extra", "extra");
    put(
        &f.remote,
        ".gemini/config/plugins/installed/old",
        "original",
    );
    fs::create_dir_all(f.home.join(skills)).unwrap();
    for (name, target) in [
        ("review", LINK),
        ("escape", "../../../outside"),
        ("broken", "../../../.agents/skills/missing"),
        ("absolute", "/"),
        ("through-link", "review/SKILL.md"),
    ] {
        symlink(target, f.home.join(skills).join(name)).unwrap();
    }
    put(&f.home, "outside", "DO_NOT_COPY");
    symlink("../../../../outside", f.home.join(plugins).join("escape")).unwrap();
    let denied = [
        "antigravity-oauth-token",
        "oauth_creds.json",
        "installation_id",
        "remoteControlHostname",
        "conversation_summaries.db-wal",
        "brain/x",
        "conversations/x",
        "log/x",
        "daemon/x",
        "crashes/x",
        "private.key",
        "private.pem",
        "private.p12",
        "MySeCrEt.txt",
        "old_TOKEN",
        "credentials.txt",
        ".agent-kit-backups/x",
        ".DS_Store",
        "sidecars/x",
        ".env",
        "file.bak-123",
    ];
    for name in denied {
        // Large sparse files would trip the per-file cap if opened for copying.
        let path = f.home.join(plugins).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::File::create(path)
            .unwrap()
            .set_len(2 * 1024 * 1024)
            .unwrap();
    }
    put(
        &f.home,
        &format!("{plugins}/settings.toml"),
        "api_key = 'DO_NOT_COPY'",
    );
    put(
        &f.home,
        &format!("{plugins}/config.yml"),
        "access_token: DO_NOT_COPY",
    );
    put(
        &f.home,
        &format!("{plugins}/config.json"),
        r#"{"nested":{"password":"DO_NOT_COPY"}}"#,
    );
    put(
        &f.home,
        ".agents/skills/review/credentials.txt",
        "DO_NOT_COPY",
    );
    let applied = f.sync(&["--apply"]);
    let diff = &applied["hosts"]["worker"]["profiles_sync"];
    assert!(diff["excluded_secret_paths_skipped"].as_u64().unwrap() >= denied.len() as u64);
    let link = f.remote.join(skills).join("review");
    assert_eq!(fs::read_link(&link).unwrap(), Path::new(LINK));
    assert_eq!(fs::read_to_string(link.join("SKILL.md")).unwrap(), "review");
    assert_eq!(fs::read_dir(f.remote.join(skills)).unwrap().count(), 1);
    assert!(!f.remote.join(".agents/skills/keep/new").exists());
    assert!(
        f.remote
            .join(".agents/skills/target-only/SKILL.md")
            .exists()
    );
    assert!(
        !f.remote
            .join(".agents/skills/review/credentials.txt")
            .exists()
    );
    assert_eq!(
        fs::read_to_string(f.remote.join(".gemini/config/plugins/installed/old"))?,
        "original"
    );
    assert!(f.remote.join(plugins).join("lib/tool.js").is_file());
    assert!(
        !f.remote
            .join(".gemini/config/plugins/installed/extra")
            .exists()
    );
    assert_eq!(fs::read_dir(f.remote.join(plugins))?.count(), 1);
    assert_eq!(diff["missing_plugins"], json!(["lint"]));
    Ok(())
}

#[test]
fn mcp_plan_is_read_only_and_redacted_even_with_profiles_enabled() {
    let f = Fixture::new();
    f.seed();
    put(
        &f.root,
        "method/global-instructions/core.md",
        "portable rules",
    );
    fs::OpenOptions::new()
        .append(true)
        .open(f.root.join("fleet.yaml"))
        .unwrap()
        .write_all(b"method: {path: method}\n")
        .unwrap();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    put(
        &f.remote,
        ".local/state/keel/accounts/latest.json",
        json!({
        "version":1,"timestamp":timestamp,"profiles":{"private-profile":{"auth_state":"stale"}}})
        .to_string(),
    );
    let before = snapshot(&f.root);
    let mut child = f
        .command()
        .args(["mcp", "--config", "fleet.yaml"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})
    )
    .unwrap();
    for (i, args) in [
        json!({}),
        json!({"include_profiles":true}),
        json!({"include_profiles":false}),
        json!({"apply":true}),
        json!({"include_profiles":null}),
    ]
    .into_iter()
    .enumerate()
    {
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":i+2,"method":"tools/call","params":{"name":"keel_fleet_sync_plan","arguments":args}})).unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(snapshot(&f.root), before);
    let text = String::from_utf8(output.stdout).unwrap();
    for marker in [
        "SOURCE_VALUE",
        "TARGET_ONLY",
        "DO_NOT_COPY",
        "example.test",
        "source home",
        "target home",
        "retained",
        "project/",
        "private-profile",
        "portable rules",
    ] {
        assert!(!text.contains(marker), "{text}");
    }
    let rows: Vec<Value> = text
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let tools = rows[0]["result"]["tools"].as_array().unwrap();
    let fleet_sync = tools
        .iter()
        .find(|tool| tool["name"] == "keel_fleet_sync_plan")
        .unwrap();
    assert_eq!(
        fleet_sync["inputSchema"]["properties"]["include_profiles"]["default"],
        true
    );
    assert!(tools.iter().all(|t| {
        let name = t["name"].as_str().unwrap();
        let read_only = !matches!(
            name,
            "keel_propose_decision"
                | "keel_propose_method_update"
                | "keel_action_plan"
                | "keel_action_apply"
        );
        t["annotations"]["readOnlyHint"] == read_only
    }));
    let plan = |i: usize| -> Value {
        assert_eq!(rows[i]["result"]["isError"], false, "{}", rows[i]);
        serde_json::from_str(rows[i]["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let full = plan(1);
    assert_eq!(full, plan(2));
    assert_eq!(full["status"], "planned");
    assert!(!full.to_string().contains('/'));
    let host = &full["hosts"][1];
    assert_eq!(host["id"], "worker");
    assert_eq!(host["trusted_workspaces_to_add_count"], 1);
    assert_eq!(host["missing_skills"], json!(["review"]));
    assert_eq!(host["missing_plugins"], json!(["lint"]));
    assert!(host["changed_setting_keys"].as_array().unwrap().len() >= 12);
    assert_eq!(host["human_actions_count"], 1);
    assert_eq!(host["pak_changes_count"], 3);
    assert!(host["tool_drift_count"].as_u64().unwrap() > 0);
    assert_eq!(plan(3)["hosts"][1]["changed_setting_keys"], json!([]));
    for i in [4, 5] {
        assert_eq!(rows[i]["error"]["code"], -32602);
    }
}

#[test]
fn linked_destinations_block_preflight_and_oversized_files_are_never_installed() {
    let f = Fixture::new();
    f.seed();
    symlink(
        f.root.join("outside"),
        f.remote.join(CLAUDE).parent().unwrap(),
    )
    .unwrap();
    let before = snapshot(&f.root);
    assert!(!f.cli(&["--apply"]).status.success());
    assert_eq!(snapshot(&f.root), before);
    let f = Fixture::new();
    f.seed();
    symlink(&f.remote, f.home.join(".keel")).unwrap();
    let before = snapshot(&f.root);
    assert!(!f.cli(&["--apply"]).status.success());
    assert_eq!(snapshot(&f.root), before);
    let f = Fixture::new();
    put(&f.home, CLAUDE, vec![b' '; 2 * 1024 * 1024 + 1]);
    let result = f.cli(&["--apply"]);
    assert!(!result.status.success());
    assert!(!f.home.join(".keel").exists());
    let f = Fixture::new();
    put(
        &f.home,
        ".agents/skills/test/too-big",
        vec![b'x'; 2 * 1024 * 1024 + 1],
    );
    assert_eq!(
        f.sync(&["--dry-run"])["hosts"]["worker"]["profiles_sync"]["missing_skills"],
        json!([".agents/skills/test"])
    );
    let result = f.cli(&["--apply"]);
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("too large"),
        "{result:?}"
    );
    assert!(!f.remote.join(".agents").exists());
}

#[test]
fn sync_host_validates_the_whole_request_before_installing_any_asset() {
    let f = Fixture::new();
    let before = snapshot(&f.home);
    for assets in [
        json!({".agents/skills/new":"directory",".gemini/config/plugins/private.key":"directory"}),
        json!({".agents/skills/new":"directory",".gemini/config/skills/alias":{"link":"../../../outside"}}),
        json!({".agents/skills/new":"directory",".gemini/config/plugins/../outside":"directory"}),
    ] {
        let spec = json!({"profiles":[],"spotlight":false,"apply":true,"profile_bundle":{
            "settings":{},"workspaces":[],"assets":assets,"skipped":0
        }});
        let result = f
            .command()
            .args(["fleet", "sync-host", &spec.to_string()])
            .output()
            .unwrap();
        assert!(!result.status.success(), "{result:?}");
        assert_eq!(snapshot(&f.home), before);
    }
    let request = f
        .command()
        .args([
            "fleet",
            "sync-host",
            r#"{"profiles":[],"spotlight":false,"apply":false}"#,
        ])
        .output()
        .unwrap();
    assert!(request.status.success());
    assert!(
        serde_json::from_slice::<Value>(&request.stdout)
            .unwrap()
            .is_array()
    );
}

#[test]
fn local_preview_and_mcp_without_a_manifest_need_no_ssh_or_provider_calls() {
    let f = Fixture::new();
    put(
        &f.root,
        "fleet.yaml",
        "schema_version: '2'\nrung: 1\nhosts:\n  local: {profile: laptop, connection: {kind: local}}\n",
    );
    for exe in ["ssh", "quota-axi", "claude", "codex"] {
        put(&f.root, exe, "#!/bin/sh\ntouch \"$HOME/called\"\nexit 1\n");
        fs::set_permissions(f.root.join(exe), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let before = snapshot(&f.root);
    assert_eq!(
        f.sync(&[])["hosts"]["local"]["profiles_sync"]["setting_keys"],
        json!([])
    );
    let mut child = f
        .command()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(),"{}",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"keel_fleet_sync_plan"}})).unwrap();
    let response: Value =
        serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(response["result"]["isError"], false, "{response}");
    assert_eq!(snapshot(&f.root), before);
}

#[test]
fn target_links_cannot_redirect_skill_aliases_and_plugin_maps_keep_local_entries() {
    let f = Fixture::new();
    f.seed();
    fs::create_dir_all(f.remote.join(".agents/skills")).unwrap();
    symlink(&f.root, f.remote.join(".agents/skills/review")).unwrap();
    fs::create_dir_all(f.home.join(".gemini/config/skills")).unwrap();
    symlink(LINK, f.home.join(".gemini/config/skills/review")).unwrap();
    put(&f.home,GEMINI,json!({"plugins":{"shared":true,"bad":{"nested":{"private_key":"DO_NOT_COPY"}}},"userSettings":{"remoteControlHostname":"DO_NOT_COPY"}}).to_string());
    put(&f.remote,GEMINI,json!({"plugins":{"local":true,"shared":false},"userSettings":{"remoteControlHostname":"TARGET_ONLY","sidecars":{"project":"TARGET_ONLY"}}}).to_string());
    put(
        &f.home,
        AGY,
        json!({"trustedWorkspaces":["~/valid","~/valid","~/no-such-project","~/regular-file"]})
            .to_string(),
    );
    fs::create_dir(f.remote.join("valid")).unwrap();
    put(&f.remote, "regular-file", "file");
    let planned = f.sync(&[]);
    let applied = f.sync(&["--apply"]);
    assert_eq!(
        planned["hosts"]["worker"]["profiles_sync"],
        applied["hosts"]["worker"]["profiles_sync"]
    );
    assert!(!f.remote.join(".gemini/config/skills/review").is_symlink());
    assert!(!f.root.join("SKILL.md").exists());
    assert_eq!(
        read(&f.remote, GEMINI),
        json!({"plugins":{"local":true,"shared":true},"userSettings":{"remoteControlHostname":"TARGET_ONLY","sidecars":{"project":"TARGET_ONLY"}}})
    );
    assert_eq!(
        read(&f.remote, AGY)["trustedWorkspaces"],
        json!(["retained", "~/valid"])
    );
}
fn mcp_plan(f: &Fixture) -> anyhow::Result<Value> {
    let mut child = f
        .command()
        .args(["mcp", "--config", "fleet.yaml"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing input"))?,
        "{}",
        json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"keel_fleet_sync_plan","arguments":{"include_profiles":true}}
        })
    )?;
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(response["result"]["isError"], false, "{response}");
    let plan = response["result"]["content"][0]["text"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing plan"))?;
    for marker in [
        "/",
        "SOURCE_VALUE",
        "DO_NOT_COPY",
        "example.test",
        "peer@",
        "offline-detail",
    ] {
        assert!(!plan.contains(marker), "{plan}");
    }
    Ok(serde_json::from_str(plan)?)
}

#[test]
fn large_missing_estate_streams_bounded_batches_after_a_small_preview() -> anyhow::Result<()> {
    let f = Fixture::new();
    f.seed();
    let files = [
        ".agents/skills/review/lib/one",
        ".agents/skills/review/lib/two",
        ".agents/skills/review/lib/three",
        ".agents/skills/other/one",
        ".gemini/config/skills/native/data",
        ".gemini/config/plugins/lint/lib/data",
    ];
    for (index, path) in files.iter().enumerate() {
        put(&f.home, path, vec![b'a' + index as u8; 2 * 1024 * 1024]);
    }
    // An already installed tree must never be packed, even on the first apply.
    put(
        &f.home,
        ".agents/skills/present/huge",
        vec![b'x'; 2 * 1024 * 1024 + 1],
    );
    put(&f.remote, ".agents/skills/present/local", "local");
    symlink(LINK, f.home.join(".gemini/config/skills/review"))?;
    symlink("lib/three", f.home.join(".agents/skills/review/example"))?;
    let before = snapshot(&f.remote);
    let preview = f.sync(&["--dry-run"]);
    let diff = &preview["hosts"]["worker"]["profiles_sync"];
    assert_eq!(
        diff["missing_skills"],
        json!([
            ".agents/skills/other",
            ".agents/skills/review",
            ".gemini/config/skills/native",
            ".gemini/config/skills/review"
        ])
    );
    assert_eq!(diff["missing_plugins"], json!(["lint"]));
    let plan = mcp_plan(&f)?;
    assert_eq!(
        plan["hosts"][1]["missing_skills"],
        json!(["native", "other", "review"])
    );
    assert_eq!(plan["hosts"][1]["missing_plugins"], json!(["lint"]));
    assert_eq!(snapshot(&f.remote), before);
    let applied = f.sync(&["--apply"]);
    assert_eq!(applied["hosts"]["worker"]["profiles_sync"], *diff);
    let receipt = applied["receipt_path"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("no receipt"))?;
    assert_eq!(read(&f.home, receipt)["hosts"], applied["hosts"]);
    for path in files {
        assert!(
            fs::read(f.remote.join(path))? == fs::read(f.home.join(path))?,
            "{path}"
        );
    }
    assert_eq!(
        fs::read_link(f.remote.join(".gemini/config/skills/review"))?,
        Path::new(LINK)
    );
    assert_eq!(
        fs::read_link(f.remote.join(".agents/skills/review/example"))?,
        Path::new("lib/three")
    );
    assert!(!f.remote.join(".agents/skills/present/huge").exists());
    let repeat = f.sync(&["--apply"]);
    let diff = &repeat["hosts"]["worker"]["profiles_sync"];
    assert_eq!(diff["missing_skills"], json!([]));
    assert_eq!(diff["missing_plugins"], json!([]));
    Ok(())
}

#[test]
fn offline_peer_preserves_previews_and_blocks_all_writes() -> anyhow::Result<()> {
    let f = Fixture::new();
    f.seed();
    put(
        &f.root,
        "ssh",
        "#!/bin/sh\necho 'offline-detail peer@example.test /private/DO_NOT_COPY' >&2\nexit 255\n",
    );
    let before = snapshot(&f.root);
    let preview = f.sync(&["--dry-run"]);
    assert_eq!(preview["hosts"]["station"]["status"], "available");
    assert_eq!(preview["hosts"]["worker"]["status"], "unavailable");
    assert!(preview["hosts"]["worker"]["error"].is_string());
    assert!(!preview.to_string().contains("offline-detail"));
    let plan = mcp_plan(&f)?;
    assert_eq!(plan["hosts"][0]["status"], "available");
    assert_eq!(plan["hosts"][1]["status"], "unavailable");
    assert!(plan["hosts"][1].get("error").is_none());
    assert_eq!(snapshot(&f.root), before);
    assert!(!f.cli(&["--apply"]).status.success());
    assert_eq!(snapshot(&f.root), before);
    Ok(())
}

#[test]
fn entry_limit_splits_a_tree_and_counts_its_root_once() -> anyhow::Result<()> {
    let f = Fixture::new();
    let skill = ".agents/skills/many";
    let source = f.home.join(skill);
    fs::create_dir_all(&source)?;
    for i in 0..4097 {
        fs::create_dir(source.join(i.to_string()))?;
    }
    put(&f.home, ".agents/skills/many/entry.txt", "last file");
    symlink("entry.txt", source.join("alias"))?;
    let plan = f.sync(&["--dry-run"]);
    let planned = &plan["hosts"]["worker"]["profiles_sync"];
    assert_eq!(planned["missing_skills"], json!([skill]));
    let applied = f.sync(&["--apply"]);
    assert_eq!(applied["hosts"]["worker"]["profiles_sync"], *planned);
    let installed = f.remote.join(skill);
    assert_eq!(fs::read_dir(&installed)?.count(), 4099);
    assert_eq!(fs::read_to_string(installed.join("alias"))?, "last file");
    Ok(())
}

#[test]
fn invalid_peer_selection_cannot_trigger_a_source_walk_or_any_host_write() -> anyhow::Result<()> {
    let f = Fixture::new();
    f.seed();
    put(
        &f.root,
        "ssh",
        r#"#!/bin/sh
cat >/dev/null
echo '{"actions":[],"missing_tools":[],"profiles_sync":{"setting_keys":[],"trusted_workspaces_added":0,"missing_skills":[".agents/skills/review/../../DO_NOT_COPY"],"missing_plugins":[],"excluded_secret_paths_skipped":0}}'
"#,
    );
    let before = snapshot(&f.root);
    assert_eq!(f.sync(&[])["hosts"]["worker"]["status"], "unavailable");
    assert_eq!(mcp_plan(&f)?["hosts"][1]["status"], "unavailable");
    assert!(!f.cli(&["--apply"]).status.success());
    assert_eq!(snapshot(&f.root), before);
    Ok(())
}
