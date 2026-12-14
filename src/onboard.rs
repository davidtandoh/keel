use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::init::{self, Profile};
use crate::managed_fs;
use crate::process::shell_word;
use crate::schema::{self, MAX_CONFIG_BYTES};

#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    command: Option<OnboardCommand>,
    #[arg(long)]
    profile: Option<Profile>,
    #[arg(long)]
    tracing_host: Option<String>,
    /// Link Studio to this local control host's private HTTPS service.
    #[arg(long)]
    omnigent_url: Option<String>,
    #[arg(long)]
    output: Option<PathBuf>,
    #[arg(long)]
    kb_dir: Option<PathBuf>,
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
enum OnboardCommand {
    /// Discover local setup and preview or write a fleet manifest.
    Init(InitOptions),
}

#[derive(Args)]
struct InitOptions {
    #[arg(long)]
    output: Option<PathBuf>,
    #[arg(long)]
    workspace: Option<PathBuf>,
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=3))]
    rung: Option<u8>,
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    force: bool,
    #[arg(long)]
    json: bool,
}

fn printable(path: &Path) -> Result<&str> {
    path.to_str().context("onboarding paths must be UTF-8")
}

fn manifest(
    profile: Profile,
    tracing_host: &str,
    omnigent_url: Option<&str>,
    kb: &Path,
    hardware: &crate::probe::System,
) -> Result<String> {
    let (mut rung, host_profile) = profile.fleet_shape();
    let mut hosts = json!({
        "local": {
            "profile": host_profile,
            "connection": {"kind": "local"},
            "capabilities": ["core"],
            "resources": init::planned_resources(&init::budgets(hardware)),
        }
    });
    let remote = tracing_host != "local";
    if remote {
        rung = 3;
        hosts[tracing_host] = json!({
            "profile": "linux-worker",
            "connection": {"kind": "ssh", "identity": tracing_host},
        });
    }
    let mut document = json!({
        "schema_version": "2",
        "rung": rung,
        "hosts": hosts,
        "topology": {"tracing": {
            "primary_host": tracing_host,
            "engine": "mlflow",
            "port": schema::default_tracing_port(),
            "experiment_id": "1",
            "bind_mode": if remote {"tailnet-only"} else {"loopback"},
            "export_timeout_ms": schema::default_export_timeout(),
            "spool_max_mb": schema::default_spool_max_mb(),
            "export_from": if remote {vec!["local"]} else {vec![]},
        }},
        "knowledge": {"adapter": "git-markdown-fts", "source_path": printable(kb)?},
    });
    if let Some(url) = omnigent_url {
        document["topology"]["control_plane"] = json!({
            "omnigent_host":"local","exposure":"tailscale-serve","omnigent_url":url
        });
    }
    let yaml = serde_yaml_ng::to_string(&document)?;
    schema::parse(&yaml)?;
    Ok(yaml)
}

fn registrations(system: &crate::probe::System, config: &Path) -> Result<Vec<Value>> {
    let executable = std::env::current_exe()?;
    let executable = printable(&executable)?;
    let config = printable(config)?;
    let command = format!(
        "{} mcp --config {}",
        shell_word(executable),
        shell_word(config)
    );
    let mut snippets = Vec::new();
    let present = |name: &str| {
        system
            .tools
            .as_ref()
            .and_then(|tools| tools.get(name))
            .is_some_and(|tool| tool.present)
    };
    for (harness, prefix) in [
        (
            "claude",
            "claude mcp add --transport stdio --scope user keel --",
        ),
        ("codex", "codex mcp add keel --"),
    ] {
        if present(harness) {
            snippets.push(json!({"harness": harness, "command": format!("{prefix} {command}")}));
        }
    }
    for (harness, file) in [
        ("agy", "~/.gemini/config/mcp_config.json"),
        ("kiro-cli", "~/.kiro/settings/mcp.json"),
    ] {
        if present(harness) {
            snippets.push(json!({
                "harness": harness, "merge_into": file,
                "snippet": {"mcpServers": {"keel": {"command": executable, "args": ["mcp", "--config", config]}}},
            }));
        }
    }
    Ok(snippets)
}

const KB_README: &str =
    "# Knowledge base\n\nRecord decisions in `decisions/` and reusable lessons in `lessons/`.\n";

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    if let Some(OnboardCommand::Init(init)) = options.command {
        return run_init(init, out);
    }
    let system = crate::probe::probe_local(true)?;
    let profile = options.profile.unwrap_or(if system.os == "Linux" {
        Profile::Worker
    } else {
        Profile::Laptop
    });
    let tracing_host = options.tracing_host.as_deref().unwrap_or("local");
    ensure!(
        schema::valid_id(tracing_host) && tracing_host != "all",
        "invalid tracing host ID"
    );
    let kb = match options.kb_dir {
        Some(path) => path,
        None => {
            PathBuf::from(std::env::var_os("HOME").context("HOME is required without --kb-dir")?)
                .join(".keel/kb")
        }
    };
    let kb = managed_fs::absolute(&kb)?;
    let output = options
        .output
        .as_deref()
        .map(managed_fs::absolute)
        .transpose()?;
    let default_output = managed_fs::absolute(Path::new("fleet.yaml"))?;
    let config = output.as_deref().unwrap_or(&default_output);
    let yaml = manifest(
        profile,
        tracing_host,
        options.omnigent_url.as_deref(),
        &kb,
        &system,
    )?;
    let readme = kb.join("README.md");
    let dirs = [kb.clone(), kb.join("decisions"), kb.join("lessons")];
    let mut backup = None;
    for dir in &dirs {
        managed_fs::directory(dir)?;
    }
    managed_fs::regular_file(&readme)?;
    if let Some(path) = &output {
        let backup_path = managed_fs::backup_path(path)?;
        for candidate in [path, &backup_path] {
            ensure!(
                !candidate.starts_with(&kb) && !kb.starts_with(candidate),
                "fleet output overlaps the knowledge base scaffold"
            );
            managed_fs::regular_file(candidate)?;
        }
    }

    let mut native = crate::component::native_steps(system.os == "Darwin", None, |name| {
        system
            .tools
            .as_ref()
            .and_then(|tools| tools.get(name))
            .is_some_and(|tool| tool.present)
    });
    let present = |name: &str| {
        system
            .tools
            .as_ref()
            .and_then(|tools| tools.get(name))
            .is_some_and(|tool| tool.present)
    };
    if !present("uv") {
        let argv = if system.os == "Darwin" {
            vec!["brew", "install", "uv"]
        } else {
            vec!["python3", "-m", "pip", "install", "--user", "uv"]
        };
        native.push(crate::component::InstallStep {
            tool: "uv".into(),
            command: argv.join(" "),
            argv: argv.into_iter().map(str::to_owned).collect(),
        });
    }
    if !present("mlflow") {
        native.push(crate::component::InstallStep {
            tool: "mlflow".into(),
            command: "uv tool install mlflow".into(),
            argv: vec![
                "uv".into(),
                "tool".into(),
                "install".into(),
                "mlflow".into(),
            ],
        });
    }
    let mcp = registrations(&system, config)?;
    let config_arg = shell_word(printable(config)?);
    let setup_id = if tracing_host == "local" {
        "\"${WORKER_ID:?}\"".to_owned()
    } else {
        shell_word(tracing_host)
    };
    let setup_profile = if tracing_host == "local" {
        "\"${WORKER_PROFILE:?}\"".to_owned()
    } else {
        shell_word("linux-worker")
    };
    let next = [
        format!(
            "keel host onboard --config {config_arg} --id {setup_id} --profile {setup_profile} --user \"${{WORKER_USER:?}}\" --host \"${{WORKER_TAILNET_HOST:?}}\""
        ),
        format!("keel plan --config {config_arg}"),
        format!("keel ui --config {config_arg}"),
    ];
    if options.apply {
        if let Some(path) = &output {
            let parent = path
                .parent()
                .context("fleet output requires a parent directory")?;
            let _lock = managed_fs::lock_directory(parent, true)?;
            backup = managed_fs::write_with_backup(path, yaml.as_bytes(), MAX_CONFIG_BYTES)?;
        }
        let _lock = managed_fs::lock_directory(&kb, true)?;
        for dir in &dirs[1..] {
            if managed_fs::directory(dir)?.is_none() {
                std::fs::create_dir(dir)?;
            }
        }
        if managed_fs::regular_file(&readme)?.is_none() {
            crate::ops_files::create_new(&readme, KB_README.as_bytes(), 0o600)?;
        }
    }
    let plan = json!({
        "applied": options.apply,
        "backup": backup,
        "hardware": {"os": system.os, "arch": system.arch, "metrics": system.metrics},
        "tools": system.tools,
        "tailscale": system.tailscale,
        "steps": [
            {"step": 1, "title": "Install missing companion tools", "commands": native},
            {"step": 2, "title": "Review the fleet manifest", "output": output, "yaml": yaml},
            {"step": 3, "title": "Scaffold the knowledge base", "directories": dirs, "readme": readme},
            {"step": 4, "title": "Register the Keel MCP server", "registrations": mcp},
            {"step": 5, "title": "Preview the next commands", "commands": next},
        ]
    });
    if options.json || options.apply {
        crate::json(out, &plan)?;
    } else {
        writeln!(
            out,
            "{} / {}. Tailscale: {}.",
            crate::terminal(&system.os),
            crate::terminal(&system.arch),
            crate::terminal(system.tailscale.as_deref().unwrap_or("unavailable"))
        )?;
        writeln!(out, "1. Install missing companion tools")?;
        for step in native {
            writeln!(out, "   {}", step.command)?;
        }
        if system.os == "Linux" {
            writeln!(
                out,
                "   APT requires trusted package sources for the listed packages."
            )?;
        }
        writeln!(
            out,
            "2. Review the fleet manifest at {}",
            crate::terminal(&config.display().to_string())
        )?;
        out.write_all(yaml.as_bytes())?;
        writeln!(out, "3. Scaffold the knowledge base")?;
        for path in dirs.iter().chain([&readme]) {
            writeln!(out, "   {}", crate::terminal(&path.display().to_string()))?;
        }
        writeln!(out, "4. Register the Keel MCP server")?;
        for entry in mcp {
            if let Some(command) = entry["command"].as_str() {
                writeln!(out, "   {}", crate::terminal(command))?;
            } else {
                writeln!(
                    out,
                    "   Merge into {}\n{}",
                    entry["merge_into"], entry["snippet"]
                )?;
            }
        }
        writeln!(out, "5. Run the next commands after review")?;
        writeln!(
            out,
            "   Set the WORKER variables for a Rung 2 or 3 host before running host onboard."
        )?;
        for command in next {
            writeln!(out, "   {}", crate::terminal(&command))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

impl Options {
    pub fn init_json(&self) -> bool {
        matches!(&self.command, Some(OnboardCommand::Init(options)) if options.json)
    }
}

fn run_init(options: InitOptions, out: &mut impl Write) -> Result<ExitCode> {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    let home = managed_fs::absolute(&PathBuf::from(
        std::env::var_os("HOME").context("HOME is required")?,
    ))?;
    managed_fs::check_directory(&home)?;
    let workspace = managed_fs::absolute(
        options
            .workspace
            .as_deref()
            .unwrap_or(&home.join("workspace")),
    )?;
    let output = managed_fs::absolute(
        options
            .output
            .as_deref()
            .unwrap_or(Path::new("fleet-v2.yaml")),
    )?;
    managed_fs::regular_file(&output)?;
    let system = crate::probe::probe_local(true)?;
    let rung = options
        .rung
        .unwrap_or(if system.os == "Linux" { 3 } else { 1 });
    let profile = match rung {
        2 => "station",
        3 if system.os == "Linux" => "linux-worker",
        _ => "laptop",
    };
    let resources = init::planned_resources(&init::budgets(&system));
    let projects = if managed_fs::directory(&workspace)?.is_some() {
        Some(crate::projects::discover(Some(&workspace))?)
    } else {
        None
    };
    let profiles = managed_fs::bounded_entries(&home, 128)?
        .into_iter()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name == ".claude" || name.starts_with(".claude-") || name == ".codex" {
                entry
                    .file_type()
                    .ok()
                    .filter(|kind| kind.is_dir() && !kind.is_symlink())
                    .map(|_| name)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    let tools = [
        "claude",
        "codex",
        "agy",
        "kiro-cli",
        "gh",
        "git",
        "tailscale",
    ]
    .into_iter()
    .map(|name| {
        (
            name,
            system
                .tools
                .as_ref()
                .and_then(|tools| tools.get(name))
                .is_some_and(|tool| tool.present),
        )
    })
    .collect::<std::collections::BTreeMap<_, _>>();
    let mut yaml = serde_yaml_ng::to_string(&json!({
        "schema_version": "2", "rung": rung,
        "hosts": {"local": {"profile": profile, "connection": {"kind": "local"},
            "capabilities": ["core"], "resources": resources}}
    }))?;
    if projects
        .as_ref()
        .is_some_and(|value| value["total_projects"].as_u64().is_some_and(|n| n > 0))
    {
        yaml.push_str("\n# Starter factories: review discovered repositories before enabling.\n# factories:\n#   - id: example\n#     repos: [./workspace/example]\n");
    }
    schema::parse(&yaml)?;
    if options.apply {
        let parent = output
            .parent()
            .context("output requires a parent directory")?;
        ensure!(
            managed_fs::directory(parent)?.is_some(),
            "output parent must exist and be non-symlinked"
        );
        ensure!(
            options.force || managed_fs::regular_file(&output)?.is_none(),
            "output exists; use --force to overwrite"
        );
        let _lock = managed_fs::lock_directory(parent, false)?;
        ensure!(
            options.force || managed_fs::regular_file(&output)?.is_none(),
            "output exists; use --force to overwrite"
        );
        managed_fs::atomic_write(
            &output,
            yaml.as_bytes(),
            Some(Permissions::from_mode(0o600)),
        )?;
        schema::load(&output)?;
    }
    let plan = json!({"applied": options.apply, "output": output, "yaml": yaml,
        "hardware": {"os": system.os, "arch": system.arch, "metrics": system.metrics},
        "resources": resources, "tools": tools, "profiles": profiles, "projects": projects,
        "next_steps": [format!("keel doctor --config {} --json", output.display())]});
    if options.json || options.apply {
        crate::json(out, &plan)?;
    } else {
        writeln!(
            out,
            "Detected {} / {}, {} CPU cores, {} local projects, {} profile directories.",
            system.os,
            system.arch,
            system.metrics.cpu_cores.unwrap_or(0),
            projects
                .as_ref()
                .and_then(|value| value["total_projects"].as_u64())
                .unwrap_or(0),
            profiles.len()
        )?;
        writeln!(out, "{}", yaml)?;
        writeln!(
            out,
            "Next: keel doctor --config {} --json",
            output.display()
        )?;
    }
    Ok(ExitCode::SUCCESS)
}
