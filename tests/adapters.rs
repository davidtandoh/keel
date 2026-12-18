use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

const FLEET: &str = "schema_version: '2'\nrung: 2\nhosts:\n  workstation: {profile: station, connection: {kind: local}}\n";
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "keel-adapter-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let path = path.canonicalize().unwrap();
        fs::create_dir(path.join("bin")).unwrap();
        Self(path)
    }

    fn tool(&self, name: &str, body: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn run(&self, config: &str, args: &[&str]) -> (bool, Value) {
        fs::write(self.0.join("fleet.yaml"), format!("{FLEET}{config}")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_keel"))
            .args(["adapter"])
            .args(args)
            .args(["--config", "fleet.yaml", "--json"])
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", self.0.join("bin"))
            .current_dir(&self.0)
            .output()
            .unwrap();
        let data = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
        (output.status.success(), data)
    }
}

fn slot<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["adapters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["slot"] == name)
        .unwrap()
}

#[test]
fn lists_all_slots_and_checks_the_selected_glass() {
    let fixture = Fixture::new();
    let config = "glass: {adapter: herdr}\n";
    let (ok, report) = fixture.run(config, &["list"]);
    assert!(ok, "{report}");
    assert_eq!(report["adapters"].as_array().unwrap().len(), 6);
    assert_eq!(slot(&report, "glass")["choice"], "herdr");
    assert_eq!(slot(&report, "front_door")["status"], "disabled");
    let (_, report) = fixture.run(config, &["check"]);
    assert_eq!(slot(&report, "glass")["status"], "unavailable");

    fixture.tool("herdr", "#!/bin/sh\n[ \"$1\" = --version ]\n");
    let (ok, report) = fixture.run(config, &["check"]);
    assert!(ok, "{report}");
    assert_eq!(slot(&report, "glass")["status"], "ready");
    let (ok, report) = fixture.run(config, &["render"]);
    assert!(ok, "{report}");
    assert_eq!(
        slot(&report, "glass")["descriptor"]["argv"],
        json!(["herdr"])
    );
}

#[test]
fn obsidian_render_indexes_frontmatter_links_and_tags_within_the_vault() {
    let fixture = Fixture::new();
    let vault = fixture.0.join("vault");
    fs::create_dir_all(vault.join("topics")).unwrap();
    fs::write(
        vault.join("topics/Note.md"),
        "---\ntitle: Note\ntags: [frontmatter]\n---\n# Heading\n[[Other#Heading|label]] #inline/topic\n",
    )
    .unwrap();
    fs::write(vault.join("large.md"), "x".repeat(64 * 1024 + 1)).unwrap();
    fs::write(vault.join("limit.md"), "x".repeat(64 * 1024)).unwrap();
    fs::write(fixture.0.join("outside.md"), "#outside").unwrap();
    symlink(fixture.0.join("outside.md"), vault.join("linked.md")).unwrap();
    symlink(&fixture.0, vault.join("linked-dir")).unwrap();
    let config = "knowledge: {adapter: obsidian-vault, source_path: '~/vault'}\n";
    let (ok, report) = fixture.run(config, &["render"]);
    assert!(ok, "{report}");
    let index = &slot(&report, "knowledge")["descriptor"]["index"];
    assert_eq!(index["skipped_oversized"], 1);
    let notes = index["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0]["path"], "limit.md");
    assert_eq!(notes[1]["path"], "topics/Note.md");
    assert_eq!(notes[1]["frontmatter"]["title"], "Note");
    assert_eq!(notes[1]["wikilinks"], json!(["Other#Heading"]));
    assert_eq!(notes[1]["tags"], json!(["frontmatter", "inline/topic"]));

    symlink(&vault, fixture.0.join("alias")).unwrap();
    let linked = "knowledge: {adapter: obsidian-vault, source_path: '~/alias/topics'}\n";
    let (_, report) = fixture.run(linked, &["check"]);
    assert_eq!(slot(&report, "knowledge")["status"], "unavailable");
}

#[test]
fn front_door_and_voice_declarations_keep_tier_two_out_of_the_bridge() {
    let fixture = Fixture::new();
    fixture.tool("external-relay", "#!/bin/sh\nexit 99\n");
    let config = "front_door: {adapter: external-relay, enabled: true}\n";
    let (ok, report) = fixture.run(config, &["check"]);
    assert!(ok, "{report}");
    assert_eq!(slot(&report, "front_door")["status"], "ready");
    let descriptor = &slot(&report, "front_door")["descriptor"];
    assert_eq!(descriptor["mcp_argv"], json!(["keel", "mcp"]));
    assert_eq!(descriptor["mcp_access"], "read-only");
    assert_eq!(descriptor["coordinator_bridge"], "coordinator-inbox");
    assert_eq!(descriptor["backend_agnostic"], true);
    assert_eq!(descriptor["direct_shell"], false);
    assert_eq!(descriptor["tier2_authority"], false);

    let voice = "voice: {enabled: true, provider: local, transport: keel-ui-webrtc, coordinator_bridge: coordinator-inbox, tier2_policy: visual-confirm}\n";
    let (ok, report) = fixture.run(voice, &["check"]);
    assert!(ok, "{report}");
    assert_eq!(slot(&report, "voice")["status"], "experimental");
    assert_eq!(
        slot(&report, "voice")["descriptor"]["tier2_policy"],
        "visual-confirm"
    );
    let (ok, _) = fixture.run(
        &voice.replace("visual-confirm", "direct-actuation"),
        &["check"],
    );
    assert!(!ok);
    let (ok, _) = fixture.run(
        "front_door: {adapter: external-relay, enabled: true, direct_shell: true}\n",
        &["check"],
    );
    assert!(!ok);
}

#[test]
fn secrets_probe_checks_only_executable_presence_and_endpoint_policy() {
    let fixture = Fixture::new();
    let keychain = if cfg!(target_os = "macos") {
        "security"
    } else {
        "secret-tool"
    };
    let (_, report) = fixture.run("secrets: {provider: keychain}\n", &["check"]);
    assert_eq!(slot(&report, "secrets")["status"], "unavailable");
    for name in [keychain, "infisical"] {
        fixture.tool(name, "#!/bin/sh\nprintf 'fixture-secret' > provider-ran\n");
    }

    for (config, program) in [
        ("secrets: {provider: keychain}\n", keychain),
        (
            "secrets: {provider: infisical, endpoint: 'https://100.64.1.2:8443'}\n",
            "infisical",
        ),
    ] {
        let (ok, report) = fixture.run(config, &["check"]);
        assert!(ok, "{report}");
        assert_eq!(slot(&report, "secrets")["status"], "ready");
        assert_eq!(slot(&report, "secrets")["descriptor"]["program"], program);
        assert!(!report.to_string().contains("100.64.1.2"));
        assert!(!report.to_string().contains("fixture-secret"));
        assert!(!fixture.0.join("provider-ran").exists());
    }

    for endpoint in [
        "https://public.example",
        "https://node.example.ts.net",
        "https://fixture-secret@100.64.1.2",
        "http://100.64.1.2",
    ] {
        let (ok, report) = fixture.run(
            &format!("secrets: {{provider: infisical, endpoint: '{endpoint}'}}\n"),
            &["check"],
        );
        assert!(!ok, "{report}");
        assert_eq!(slot(&report, "secrets")["status"], "policy-violation");
        assert!(!report.to_string().contains(endpoint));
    }
    let (ok, report) = fixture.run("secrets: {provider: infisical}\n", &["check"]);
    assert!(!ok, "{report}");
    assert_eq!(slot(&report, "secrets")["status"], "policy-violation");
}

#[test]
fn preview_route_is_deterministic_loopback_and_tailnet_only() {
    let fixture = Fixture::new();
    fixture.tool("tailscale", "#!/bin/sh\nprintf 'invoked' > tailscale-ran\n");
    let config = "previews: {adapter: tailscale-serve, enabled: true, exposure: tailnet-only}\n";
    let args = [
        "preview-route",
        "--branch",
        "feature/review",
        "--port",
        "8080",
    ];
    let (ok, route) = fixture.run(config, &args);
    assert!(ok, "{route}");
    assert_eq!(route["exposure"], "tailnet-only");
    assert_eq!(
        route["argv"],
        json!([
            "tailscale",
            "serve",
            "--bg",
            "--set-path=/previews/feature/review",
            "http://127.0.0.1:8080"
        ])
    );
    assert_eq!(fixture.run(config, &args), (ok, route));
    for (branch, port) in [
        ("feature;touch pwn", "8080"),
        ("feature/../main", "8080"),
        ("feature/%2f", "8080"),
        ("main", "0"),
        ("main", "1023"),
    ] {
        let (ok, error) = fixture.run(
            config,
            &["preview-route", "--branch", branch, "--port", port],
        );
        assert!(!ok, "{error}");
        assert!(error["argv"].is_null());
    }
    for exposure in ["public", "funnel"] {
        let (ok, _) = fixture.run(
            &format!(
                "previews: {{adapter: tailscale-serve, enabled: true, exposure: {exposure}}}\n"
            ),
            &["check"],
        );
        assert!(!ok);
    }
    let (ok, _) = fixture.run("", &args);
    assert!(!ok);
    assert!(!fixture.0.join("tailscale-ran").exists());
}

#[test]
fn external_mcp_render_describes_the_configuration_boundary() {
    let fixture = Fixture::new();
    let (ok, report) = fixture.run(
        "knowledge: {adapter: external-mcp, insertion_policy: read-only}\n",
        &["render"],
    );
    assert!(ok, "{report}");
    let descriptor = &slot(&report, "knowledge")["descriptor"];
    assert_eq!(descriptor["protocol"], "mcp");
    assert_eq!(descriptor["insertion_policy"], "read-only");
    assert_eq!(descriptor["retrieval_policy"], "explicit-tool");
}

#[test]
fn relay_checks_accept_legacy_programs_and_component_selectors() {
    for name in ["external-relay", "grok-bot"] {
        let fixture = Fixture::new();
        fixture.tool(name, "#!/bin/sh\nexit 99\n");
        fs::write(
            fixture.0.join("components.yaml"),
            format!(
                r#"schema_version: '2'
components:
  relay:
    version: '1.0.0'
    upstream: https://example.org/relay
    binary_name: {name}
    applies_to: {{adapter: 'front_door={name}'}}
"#
            ),
        )
        .unwrap();
        let (ok, report) = fixture.run(
            &format!("front_door: {{adapter: {name}, enabled: true}}\n"),
            &["check", "--lock", "components.yaml"],
        );
        assert!(ok, "{report}");
        assert_eq!(slot(&report, "front_door")["status"], "ready");
        let alignment = &report["adapter_alignment"][0];
        assert_eq!(alignment["choice"], "external-relay");
        assert_eq!(alignment["component"], "relay");
        assert_eq!(alignment["aligned"], true);
    }
}
