include!("support/interactive.rs");

use keel::schema;

const STATION: &str = "schema_version: '2'\nrung: 2\nhosts:\n  station:\n    profile: station\n    connection: {kind: local}\n";
const ADAPTERS: &str = r#"    coordinator_checkout: ~/tools/coordinator
front_door: {adapter: external-relay, enabled: true}
voice:
  enabled: true
  provider: local
  transport: keel-ui-webrtc
  coordinator_bridge: coordinator-inbox
  tier2_policy: visual-confirm
"#;

fn assert_neutral(text: &str) {
    for name in ["personal software factory", "firstmate", "grok-bot"] {
        assert!(!text.to_ascii_lowercase().contains(name), "{text}");
    }
}

fn inventory(fixture: &Fixture, config: &str) -> Value {
    fs::write(fixture.root.join("fleet.yaml"), config).unwrap();
    let output = fixture
        .command()
        .args(["adapter", "list", "--config", "fleet.yaml", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_neutral(&report.to_string());
    report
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
fn public_metadata_and_default_inventory_are_neutral() {
    assert_neutral(env!("CARGO_PKG_DESCRIPTION"));
    let report = inventory(&Fixture::new(), STATION);
    assert_eq!(slot(&report, "voice")["status"], "disabled");
}

#[test]
fn relay_and_voice_inventory_describe_capabilities_without_granting_authority() {
    let fixture = Fixture::new();
    let report = inventory(&fixture, &format!("{STATION}{ADAPTERS}"));
    let relay = slot(&report, "front_door");
    assert_eq!(relay["choice"], "external-relay");
    let voice = slot(&report, "voice");
    assert_eq!(voice["status"], "experimental");
    assert_eq!(voice["descriptor"]["tier2_policy"], "visual-confirm");
    for phrase in ["WebRTC", "keel ui --enable-voice"] {
        assert!(voice["detail"].as_str().unwrap().contains(phrase));
    }
    for row in [voice, relay] {
        assert_eq!(row["descriptor"]["coordinator_bridge"], "coordinator-inbox");
        assert_eq!(row["descriptor"]["direct_shell"], false);
        assert_eq!(row["descriptor"]["tier2_authority"], false);
    }
    #[cfg(feature = "ui")]
    {
        let (mut ui, addr) = fixture.ui(&["--config", "fleet.yaml"], None);
        let shell = request(addr, "GET", "/api/shell", &local(addr), &[], None);
        drop(ui.stdin.take());
        assert!(ui.wait().unwrap().success());
        assert_eq!(shell.code, 200);
        assert_eq!(slot(&shell.body, "voice")["status"], "contract-only");
    }
}

#[test]
fn init_write_creates_a_discoverable_laptop_config_once() {
    let fixture = Fixture::new();
    fixture.stub_codex();
    let xdg = fixture.root.join("xdg");
    let path = xdg.join("keel/fleet.yaml");
    let run = |args: &[&str]| {
        fixture
            .command()
            .env("XDG_CONFIG_HOME", &xdg)
            .args(args)
            .output()
            .unwrap()
    };
    let preview = run(&["init"]);
    assert!(preview.status.success(), "{preview:?}");
    assert!(!path.exists());
    let written = run(&["init", "--write", "--json"]);
    assert!(written.status.success(), "{written:?}");
    let receipt: Value = serde_json::from_slice(&written.stdout).unwrap();
    assert_eq!(receipt["applied"], true);
    assert_eq!(receipt["output"], json!(path));
    assert_eq!(schema::load(&path).unwrap().rung, schema::Rung::One);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        String::from_utf8(run(&[]).stdout)
            .unwrap()
            .contains(path.to_str().unwrap())
    );
    for args in [
        &["status"][..],
        &["run", "--", "echo", "Ready to work"],
        #[cfg(feature = "ui")]
        &["ui", "--once-json"],
        &["cleanup", "--dry-run"],
        &["help-all"],
    ] {
        let output = run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    let before = fs::read(&path).unwrap();
    assert!(
        !run(&["init", "--write", "--profile", "station"])
            .status
            .success()
    );
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[cfg(feature = "ui")]
#[test]
fn voice_checks_the_offer_and_environment_before_contacting_the_provider() {
    let fixture = Fixture::new();
    fixture.executable(
        "curl",
        r#"#!/bin/sh
cat >> "$HOME/sessions"
printf 'v=0\r\n'
"#,
    );
    let mut command = fixture.command();
    command
        .env("KEEL_VOICE_API_KEY", "fixture-key")
        .env("KEEL_VOICE_ENDPOINT", "http://127.0.0.1:1")
        .env("KEEL_VOICE_MODEL", "local/voice:v2");
    let (mut ui, addr) = Fixture::start_ui(command, &["--enable-voice"]);
    let token = token(addr);
    let exchange = |offer: Value| local_post(addr, "/api/voice/session", &token, &offer);
    for model in ["", " ", "two words", "bad\nmodel", "é", &"a".repeat(129)] {
        assert_eq!(
            exchange(json!({"sdp_offer":"v=0", "model":model})).code,
            400,
            "{model:?}"
        );
    }
    let sessions = fixture.root.join("sessions");
    assert!(!sessions.exists());
    let offered = exchange(json!({"sdp_offer":"v=0", "model":" remote/voice:stable "}));
    assert_eq!(offered.code, 200);
    assert_eq!(offered.body["visual_confirm_required"], true);
    let first = fs::read_to_string(&sessions).unwrap();
    assert!(first.contains("remote/voice:stable"));
    assert!(!first.contains("local/voice:v2"));
    assert_eq!(exchange(json!({"sdp_offer":"v=0"})).code, 200);
    assert!(
        fs::read_to_string(sessions)
            .unwrap()
            .contains("local/voice:v2")
    );
    drop(ui.stdin.take());
    assert!(ui.wait().unwrap().success());
}

#[test]
fn old_and_new_fleet_names_round_trip_to_the_same_neutral_yaml() {
    let current = format!("{STATION}{ADAPTERS}");
    let legacy = current
        .replace("external-relay", "grok-bot")
        .replace("coordinator-inbox", "firstmate-inbox")
        .replace("coordinator_checkout", "firstmate_checkout");
    for source in [current, legacy] {
        let fleet = schema::parse(&source).unwrap();
        let yaml = serde_yaml_ng::to_string(&fleet).unwrap();
        assert_neutral(&yaml);
        let encoded: Value = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(encoded["front_door"]["adapter"], "external-relay");
        assert_eq!(encoded["voice"]["coordinator_bridge"], "coordinator-inbox");
        assert_eq!(
            encoded["hosts"]["station"]["coordinator_checkout"],
            "~/tools/coordinator"
        );
        schema::parse(&yaml).unwrap();
        assert!(schema::parse(&source.replace("~/tools/coordinator", "../escape")).is_err());
        let err = schema::parse(&source.replace("~/tools/coordinator", "relative")).unwrap_err();
        assert!(err.to_string().contains("coordinator_checkout"));
    }
}
