//! Guarded fleet binary deployment with read-only preflight and atomic installs.

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde_json::{Value, json};

use crate::{component, jobs, managed_fs, process::Target, schema, sessions};

const PROBE_SECONDS: u64 = 10;
const INSTALL_SECONDS: u64 = 900;
const BINARY_LIMIT: u64 = 1024 * 1024 * 1024;

const SAFETY: &str = r#"
safe() {
  case "$1" in /*) ;; *) exit 20 ;; esac
  check=$1
  while :; do
    [ ! -L "$check" ] || exit 21
    [ "$check" != / ] || break
    check=${check%/*}
    [ -n "$check" ] || check=/
  done
}
sha() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d ' ' -f 1
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d ' ' -f 1
  else exit 22; fi
}
"#;

#[derive(Args, Clone)]
pub struct Options {
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long)]
    pub source_repo: Option<PathBuf>,
    #[arg(long)]
    pub install_dir: Option<PathBuf>,
    #[arg(long)]
    pub binary: Option<PathBuf>,
    #[arg(long, conflicts_with = "apply")]
    pub dry_run: bool,
    #[arg(long)]
    pub apply: bool,
    #[arg(long)]
    pub json: bool,
}

fn target(connection: &schema::Connection) -> Target<'_> {
    match connection {
        schema::Connection::Local {} => Target::local(),
        schema::Connection::Ssh { identity } => Target::ssh(identity),
    }
}

fn install_dir(options: &Options) -> Result<String> {
    if let Some(path) = &options.install_dir {
        let path = managed_fs::absolute(path)?;
        ensure!(
            !path.to_string_lossy().contains('\n'),
            "invalid install path"
        );
        Ok(path.display().to_string())
    } else {
        Ok(String::new())
    }
}

fn local_binary(options: &Options) -> Result<(PathBuf, String)> {
    let path = options.binary.clone().unwrap_or(std::env::current_exe()?);
    let path = managed_fs::absolute(&path)?;
    managed_fs::regular_file(&path)?.context("local binary missing")?;
    let digest = component::digest(File::open(&path)?, BINARY_LIMIT)?;
    Ok((path, digest))
}

fn probe(target: Target<'_>, dir: &str, source: &str) -> Result<Value> {
    let script = format!(
        "{SAFETY}\ndir=$1; [ -n \"$dir\" ] || dir=$HOME/.local/bin; safe \"$dir\"; path=$dir/keel; safe \"$path\"; os=$(uname -s); arch=$(uname -m); before=; version=; if [ -f \"$path\" ]; then before=$(sha \"$path\"); version=$(\"$path\" --version 2>/dev/null || true); fi; cargo=0; if command -v cargo >/dev/null 2>&1 || [ -x \"$HOME/.cargo/bin/cargo\" ]; then cargo=1; fi; repo=$2; case \"$repo\" in \"~/\"*) repo=$HOME/${{repo#\\~/}} ;; esac; if [ -z \"$repo\" ]; then if [ -d \"$HOME/workspace/infra/keel\" ]; then repo=$HOME/workspace/infra; else repo=$HOME/workspace/keel-workers/infra; fi; fi; safe \"$repo\"; safe \"$repo/keel/Cargo.toml\"; source=0; [ ! -f \"$repo/keel/Cargo.toml\" ] || source=1; printf '%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n%s\\n' \"$os\" \"$arch\" \"$path\" \"$before\" \"$version\" \"$cargo\" \"$source\""
    );
    let output = target.shell(&script, &[dir, source], PROBE_SECONDS)?;
    let text = String::from_utf8(output)?;
    let lines: Vec<_> = text.lines().collect();
    ensure!(lines.len() == 7, "invalid host probe response");
    ensure!(lines[5] == "0" || lines[5] == "1", "invalid cargo probe");
    ensure!(lines[6] == "0" || lines[6] == "1", "invalid source probe");
    Ok(json!({"os":lines[0],"arch":lines[1],"binary_path":lines[2],
        "before_sha256":if lines[3].is_empty(){None}else{Some(lines[3])},
        "version":lines[4],"cargo_available":lines[5]=="1","source_available":lines[6]=="1"}))
}

fn plans(options: &Options) -> Result<(Vec<Value>, PathBuf, String)> {
    let fleet = schema::load(&options.config)?;
    if let Some(host) = &options.host {
        ensure!(fleet.hosts.contains_key(host), "unknown fleet host");
    }
    let (binary, local_sha) = local_binary(options)?;
    let local_os = std::env::consts::OS;
    let local_arch = std::env::consts::ARCH;
    let dir = install_dir(options)?;
    let source = options
        .source_repo
        .as_ref()
        .map_or(String::new(), |p| p.display().to_string());
    let mut rows = Vec::new();
    for (id, host) in &fleet.hosts {
        if options.host.as_ref().is_some_and(|selected| selected != id) {
            continue;
        }
        let mut row = probe(target(&host.connection), &dir, &source)?;
        let os = row["os"].as_str().context("missing os")?;
        let arch = row["arch"].as_str().context("missing arch")?;
        let matching = (os == "Darwin" && local_os == "macos"
            || os == "Linux" && local_os == "linux")
            && ((arch == "arm64" || arch == "aarch64") && local_arch == "aarch64"
                || arch == "x86_64" && local_arch == "x86_64");
        let strategy = if matching {
            "copy_verified_binary"
        } else {
            "remote_cargo_build"
        };
        ensure!(
            matching || row["cargo_available"] == true,
            "cargo unavailable on {id}"
        );
        ensure!(
            matching || row["source_available"] == true,
            "source checkout unavailable on {id}"
        );
        row["host"] = json!(id);
        row["strategy"] = json!(strategy);
        row["status"] = json!("planned");
        rows.push(row);
    }
    Ok((rows, binary, local_sha))
}

const COPY: &str = r#"
dir=$1; [ -n "$dir" ] || dir=$HOME/.local/bin
safe "$dir"; safe "$dir/keel"
[ ! -e "$dir" ] || [ -d "$dir" ] || exit 23
mkdir -p "$dir"
safe "$dir"; safe "$dir/keel"
stage=$dir/.keel.staging.$2
safe "$stage"
(umask 077; cat > "$stage") || exit 24
[ "$(sha "$stage")" = "$3" ] || { rm -f "$stage"; exit 25; }
chmod 755 "$stage"
safe "$dir/keel"
mv -f "$stage" "$dir/keel"
[ "$(sha "$dir/keel")" = "$3" ] || exit 26
"$dir/keel" --version
"#;

const BUILD: &str = r#"
dir=$1; [ -n "$dir" ] || dir=$HOME/.local/bin
safe "$dir"; safe "$dir/keel"
repo=$2
case "$repo" in "~/"*) repo=$HOME/${repo#\~/} ;; esac
if [ -z "$repo" ]; then
  if [ -d "$HOME/workspace/infra/keel" ]; then repo=$HOME/workspace/infra
  else repo=$HOME/workspace/keel-workers/infra; fi
fi
safe "$repo"; safe "$repo/keel/Cargo.toml"
[ -f "$repo/keel/Cargo.toml" ] || exit 27
if command -v cargo >/dev/null 2>&1; then cargo_cmd=$(command -v cargo)
else cargo_cmd=$HOME/.cargo/bin/cargo; fi
[ -x "$cargo_cmd" ] || exit 28
safe "$HOME/.keel"; safe "$HOME/.keel/build"
"$cargo_cmd" build --release --locked --jobs 6 --manifest-path "$repo/keel/Cargo.toml" --target-dir "$HOME/.keel/build" >/dev/null || exit 29
source=$HOME/.keel/build/release/keel
safe "$source"
[ -f "$source" ] || exit 30
mkdir -p "$dir"
safe "$dir"; safe "$dir/keel"
stage=$dir/.keel.staging.$3
safe "$stage"
cp "$source" "$stage" || exit 31
before=$(sha "$source")
[ "$(sha "$stage")" = "$before" ] || { rm -f "$stage"; exit 32; }
chmod 755 "$stage"
safe "$dir/keel"
mv -f "$stage" "$dir/keel"
[ "$(sha "$dir/keel")" = "$before" ] || exit 33
printf '%s\n' "$before"
"$dir/keel" --version
"#;

fn write_receipt(report: &Value) -> Result<PathBuf> {
    let dir = sessions::home()?.join(".keel/receipts");
    let _lock = managed_fs::lock_directory(&dir, true)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let path = dir.join(format!("fleet-deploy-{}.json", jobs::new_id()?));
    let bytes = serde_json::to_vec(report)?;
    ensure!(bytes.len() <= 1024 * 1024, "receipt too large");
    managed_fs::atomic_write(&path, &bytes, None)?;
    Ok(path)
}

pub fn preview(options: &Options) -> Result<Value> {
    let (rows, _, _) = plans(options)?;
    Ok(json!({"status":"planned","hosts":rows}))
}

fn apply_host(
    row: &Value,
    host: &schema::Host,
    options: &Options,
    dir: &str,
    id: &str,
    binary: &PathBuf,
    local_sha: &str,
) -> Result<(String, String)> {
    let target = target(&host.connection);
    let bytes = if row["strategy"] == "copy_verified_binary" {
        target.shell_input(
            &format!("{SAFETY}{COPY}"),
            &[dir, id, local_sha],
            File::open(binary)?,
            INSTALL_SECONDS,
        )?
    } else {
        let source = options
            .source_repo
            .as_ref()
            .map_or(String::new(), |p| p.display().to_string());
        target.shell(
            &format!("{SAFETY}{BUILD}"),
            &[dir, &source, id],
            INSTALL_SECONDS,
        )?
    };
    let output = String::from_utf8(bytes)?;
    let lines: Vec<_> = output.lines().collect();
    let (sha, version) = if row["strategy"] == "copy_verified_binary" {
        (local_sha, lines.last().copied().context("version missing")?)
    } else {
        (
            lines.first().copied().context("digest missing")?,
            lines.last().copied().context("version missing")?,
        )
    };
    ensure!(
        sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid installed digest"
    );
    ensure!(
        !version.is_empty() && version.len() <= 256,
        "invalid installed version"
    );
    Ok((sha.into(), version.into()))
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let (mut rows, binary, local_sha) = plans(&options)?;
    let mut failed = false;
    if options.apply {
        let fleet = schema::load(&options.config)?;
        let id = jobs::new_id()?;
        let dir = install_dir(&options)?;
        for row in &mut rows {
            let host_id = row["host"].as_str().context("missing host id")?;
            let host = fleet.hosts.get(host_id).context("host changed")?;
            match apply_host(row, host, &options, &dir, &id, &binary, &local_sha) {
                Ok((sha, version)) => {
                    row["after_sha256"] = json!(sha);
                    row["version"] = json!(version);
                    row["status"] = json!("applied");
                }
                Err(error) => {
                    row["status"] = json!("failed");
                    row["error"] = json!(format!("{error:#}"));
                    failed = true;
                    break;
                }
            }
        }
    }
    let mut report = json!({"status":if failed {"failed"} else if options.apply {"applied"} else {"planned"},"hosts":rows});
    if options.apply {
        report["receipt_path"] = json!(write_receipt(&report)?);
    }
    if options.json {
        crate::json(out, &report)?;
    } else {
        writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
