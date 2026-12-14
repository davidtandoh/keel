//! Offline contract for the production Studio bundle; no frontend runtime needed.
use std::fs;
use std::path::Path;

#[test]
fn brotli_bundle_and_lazy_terminal_stay_within_budget() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui-dist");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("budget.json")).unwrap()).unwrap();
    let mut total = 0;
    let mut terminal = false;
    for entry in manifest["files"].as_array().unwrap() {
        let file = entry["file"].as_str().unwrap();
        let compressed = fs::read(root.join(format!("{file}.br"))).unwrap();
        assert_eq!(compressed.len() as u64, entry["brotli"].as_u64().unwrap());
        assert_eq!(
            fs::metadata(root.join(file)).unwrap().len(),
            entry["raw"].as_u64().unwrap()
        );
        total += compressed.len();
        if file.contains("TerminalSurface") && file.ends_with(".js") {
            terminal = true;
            assert!(compressed.len() <= 220 * 1024);
        }
    }
    assert!(terminal, "terminal must remain a separate lazy chunk");
    assert!(total <= 650 * 1024);
    assert_eq!(total as u64, manifest["brotli_total"].as_u64().unwrap());

    let listed: std::collections::BTreeSet<String> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["file"].as_str().unwrap().to_owned())
        .collect();
    for entry in fs::read_dir(root.join("assets")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".br") || name.ends_with(".gz") {
            continue;
        }
        assert!(
            listed.contains(&format!("assets/{name}")),
            "assets/{name} is missing from budget.json"
        );
    }
    let assets_rs = fs::read_to_string(root.join("assets.rs")).unwrap();
    assert!(
        !assets_rs.contains("\"/stage.js\"") && !assets_rs.contains("\"/ui.js\""),
        "legacy vanilla scripts must not remain embedded in Studio v5"
    );
}

#[test]
fn studio_is_offline_and_has_no_inline_executable_content() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let html = fs::read_to_string(root.join("ui-dist/index.html")).unwrap();
    for forbidden in [
        "https://", "http://", "<script>", "<style", " style=", "onclick=",
    ] {
        assert!(!html.contains(forbidden), "unexpected HTML: {forbidden}");
    }
    assert!(html.contains("type=\"module\""));
    let source = fs::read_to_string(root.join("src/ui.rs")).unwrap();
    assert!(source.contains("default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data:; font-src 'self'; frame-ancestors 'none'"));
    assert!(!source.contains("'unsafe-inline'"));
    assert!(!source.contains("'unsafe-eval'"));
}

#[test]
fn studio_source_and_bundle_contain_no_private_identifiers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // Assemble markers so the conformance test does not itself publish identifiers.
    let forbidden = [
        ["david", "tandoh"].concat(),
        ["tail", "595c55"].concat(),
        ["guide", "x"].concat(),
    ];
    let mut dirs = vec![root.join("ui-src"), root.join("ui-dist")];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name() == "node_modules" {
                continue;
            }
            let kind = entry.file_type().unwrap();
            assert!(!kind.is_symlink());
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if kind.is_file() {
                let bytes = fs::read(entry.path()).unwrap();
                let text = String::from_utf8_lossy(&bytes).to_lowercase();
                for marker in &forbidden {
                    assert!(
                        !text.contains(marker),
                        "private identifier in {}",
                        entry.path().display()
                    );
                }
            }
        }
    }
}
