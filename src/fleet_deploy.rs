//! Guarded fleet binary deployment with read-only preflight and atomic installs.

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde::Serialize;
use serde_json::{Value, json};

use crate::{component, jobs, managed_fs, process, process::Target, schema, sessions};

const PROBE_SECONDS: u64 = 10;
const INSTALL_SECONDS: u64 = 900;
const BINARY_LIMIT: u64 = 1024 * 1024 * 1024;
const CHECKSUM_LIMIT: u64 = 1024 * 1024;
const DOWNLOAD_SECONDS: u64 = 60;
const SOURCE_ENV: &str = "KEEL_DEPLOY_SOURCE";
const VERIFY_NAMESPACE: &str = "keel-release";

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
    /// Fleet YAML path (default: ~/.config/keel/fleet.yaml).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Deploy only to the named host ID.
    #[arg(long)]
    pub host: Option<String>,
    /// Keel source checkout on the target host for source builds (or set KEEL_DEPLOY_SOURCE).
    #[arg(long)]
    pub source_repo: Option<PathBuf>,
    /// Target binary directory on remote hosts (default: ~/.local/bin).
    #[arg(long)]
    pub install_dir: Option<PathBuf>,
    /// Explicit local binary path to copy (default: running keel executable).
    #[arg(long)]
    pub binary: Option<PathBuf>,
    /// Optional HTTPS base URL for downloading verified release binaries.
    #[arg(long)]
    pub release_url: Option<String>,
    /// Expected SHA-256 hex digest for the deployed binary.
    #[arg(long)]
    pub sha256: Option<String>,
    /// Require SSH signature verification (pass 'required' or an allowed_signers path).
    #[arg(long)]
    pub signature: Option<String>,
    /// Explicitly allow building from the remote source checkout when no matching binary/release exists.
    #[arg(long)]
    pub from_source: bool,
    /// Preview deployment plans without writing to hosts.
    #[arg(long, conflicts_with = "apply")]
    pub dry_run: bool,
    /// Execute verified binary deployment on planned hosts.
    #[arg(long)]
    pub apply: bool,
    /// Emit machine-readable JSON.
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
    local_binary_for(options.binary.as_deref())
}

fn local_binary_for(explicit: Option<&Path>) -> Result<(PathBuf, String)> {
    let path = match explicit {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe()?,
    };
    let path = managed_fs::absolute(&path)?;
    managed_fs::regular_file(&path)?.context("local binary missing")?;
    let digest = component::digest(File::open(&path)?, BINARY_LIMIT)?;
    Ok((path, digest))
}

#[cfg(feature = "ui")]
pub fn local_binary_digest(explicit: Option<&Path>) -> Result<String> {
    Ok(local_binary_for(explicit)?.1)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReleaseArtifact {
    pub target: String,
    pub version: String,
    pub binary_path: PathBuf,
    pub sha256: String,
    pub source: String,
    pub signature_verified: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReleaseDeployPreview {
    pub host: String,
    pub os: String,
    pub arch: String,
    pub target: String,
    pub strategy: String,
    pub binary_path: PathBuf,
    pub expected_sha256: String,
    pub remote_path: String,
    pub before_sha256: Option<String>,
    pub signature_verified: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReleaseDeployReceipt {
    pub host: String,
    pub status: String,
    pub target: String,
    pub binary_path: String,
    pub sha256: String,
    pub version: String,
}

/// Map remote `(os, arch)` from `uname -s` / `uname -m` to Keel's static release target triple.
pub fn release_target(os: &str, arch: &str) -> Result<&'static str> {
    match (
        os.trim().to_ascii_lowercase().as_str(),
        arch.trim().to_ascii_lowercase().as_str(),
    ) {
        ("linux", "x86_64" | "amd64") => Ok("x86_64-unknown-linux-musl"),
        ("linux", "aarch64" | "arm64") => Ok("aarch64-unknown-linux-musl"),
        ("darwin" | "macos", "arm64" | "aarch64") => Ok("aarch64-apple-darwin"),
        ("darwin" | "macos", "x86_64" | "amd64") => Ok("x86_64-apple-darwin"),
        _ => bail!("unsupported release platform ({os}/{arch})"),
    }
}

fn valid_hex_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parse a `SHA256SUMS` file and return the lowercase SHA-256 digest for `artifact_name`.
pub fn parse_sha256sums(text: &str, artifact_name: &str) -> Result<String> {
    let wanted_base = Path::new(artifact_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(artifact_name);
    let mut base_match: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((digest_raw, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let digest = digest_raw.trim();
        if !valid_hex_sha256(digest) {
            continue;
        }
        let name = rest.trim_start().trim_start_matches('*');
        let normalized = name.strip_prefix("./").unwrap_or(name);
        if normalized == artifact_name || normalized == format!("{artifact_name}/keel") {
            return Ok(digest.to_ascii_lowercase());
        }
        if Path::new(normalized).file_name().and_then(|s| s.to_str()) == Some(wanted_base)
            && base_match.is_none()
        {
            base_match = Some(digest.to_ascii_lowercase());
        }
    }
    base_match.with_context(|| format!("missing SHA-256 entry for {artifact_name}"))
}

/// Verify an OpenSSH `ssh-keygen -Y verify` signature over `payload_path`.
pub fn verify_ssh_signature(
    payload_path: &Path,
    sig_path: &Path,
    allowed_signers: &Path,
    namespace: &str,
    signer_identity: &str,
) -> Result<()> {
    ensure!(
        !namespace.is_empty()
            && namespace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
        "invalid signature namespace"
    );
    ensure!(
        !signer_identity.is_empty()
            && !signer_identity.chars().any(char::is_control)
            && !signer_identity.chars().any(char::is_whitespace),
        "invalid signer identity"
    );
    let payload_abs = managed_fs::absolute(payload_path)?;
    let sig_abs = managed_fs::absolute(sig_path)?;
    let signers_abs = managed_fs::absolute(allowed_signers)?;
    managed_fs::regular_file(&payload_abs)?.context("signed payload missing")?;
    managed_fs::regular_file(&sig_abs)?.context("signature file missing")?;
    managed_fs::regular_file(&signers_abs)?.context("allowed_signers file missing")?;
    let payload = managed_fs::read_prefix(&payload_abs, CHECKSUM_LIMIT as usize + 1)?;
    ensure!(
        payload.len() <= CHECKSUM_LIMIT as usize,
        "signed payload exceeds limit"
    );
    let mut cmd = Command::new("ssh-keygen");
    cmd.arg("-Y")
        .arg("verify")
        .arg("-f")
        .arg(&signers_abs)
        .arg("-I")
        .arg(signer_identity)
        .arg("-n")
        .arg(namespace)
        .arg("-s")
        .arg(&sig_abs);
    let (status, _stdout, stderr) =
        process::bounded_output_with_stdin_bytes(&mut cmd, &payload, 10)?;
    ensure!(
        status.success(),
        "SSH signature verification failed: {}",
        String::from_utf8_lossy(&stderr).trim()
    );
    Ok(())
}

fn release_cache_root() -> Result<PathBuf> {
    if let Some(override_dir) = std::env::var_os("KEEL_RELEASE_CACHE_DIR").filter(|v| !v.is_empty())
    {
        return managed_fs::absolute(Path::new(&override_dir));
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Ok(managed_fs::absolute(Path::new(&xdg))?.join("keel/releases"));
    }
    Ok(sessions::home()?.join(".cache/keel/releases"))
}

fn default_allowed_signers() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("KEEL_RELEASE_ALLOWED_SIGNERS").filter(|v| !v.is_empty()) {
        return managed_fs::absolute(Path::new(&path)).ok();
    }
    keel::ssh::user_config_root()
        .ok()
        .flatten()
        .map(|root| root.join("keel/release-allowed-signers"))
        .filter(|path| managed_fs::regular_file(path).ok().flatten().is_some())
}

fn default_signer_identity() -> String {
    std::env::var("KEEL_RELEASE_SIGNER")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "release@keel".to_owned())
}

fn verify_cached_release(
    version_dir: &Path,
    target_dir: &Path,
    target_triple: &str,
    binary_path: &Path,
    allowed_signers: Option<&Path>,
    signer_identity: Option<&str>,
) -> Result<(String, bool)> {
    let sha256 = component::digest(File::open(binary_path)?, BINARY_LIMIT)?;
    let sums_path = [
        target_dir.join("SHA256SUMS"),
        version_dir.join("SHA256SUMS"),
    ]
    .into_iter()
    .find(|p| managed_fs::regular_file(p).ok().flatten().is_some());
    let Some(sums_path) = sums_path else {
        return Ok((sha256, false));
    };
    let sums_bytes = managed_fs::read_prefix(&sums_path, CHECKSUM_LIMIT as usize + 1)?;
    ensure!(
        sums_bytes.len() <= CHECKSUM_LIMIT as usize,
        "SHA256SUMS exceeds size cap"
    );
    let sums_text = String::from_utf8(sums_bytes)?;
    let sig_path = [
        target_dir.join("SHA256SUMS.sshsig"),
        target_dir.join("SHA256SUMS.sig"),
        version_dir.join("SHA256SUMS.sshsig"),
        version_dir.join("SHA256SUMS.sig"),
        PathBuf::from(format!("{}.sshsig", sums_path.display())),
        PathBuf::from(format!("{}.sig", sums_path.display())),
    ]
    .into_iter()
    .find(|p| managed_fs::regular_file(p).ok().flatten().is_some());

    let mut sig_verified = false;
    if let Some(sig) = sig_path {
        let signers = allowed_signers
            .map(PathBuf::from)
            .or_else(default_allowed_signers)
            .context("release signature present but allowed_signers file is missing")?;
        let identity = signer_identity
            .map(str::to_owned)
            .unwrap_or_else(default_signer_identity);
        verify_ssh_signature(&sums_path, &sig, &signers, VERIFY_NAMESPACE, &identity)?;
        sig_verified = true;
    }

    let expected = parse_sha256sums(&sums_text, &format!("{target_triple}/keel"))
        .or_else(|_| parse_sha256sums(&sums_text, &format!("keel-{target_triple}")))
        .or_else(|_| parse_sha256sums(&sums_text, "keel"))?;
    ensure!(
        sha256 == expected,
        "release binary SHA-256 mismatch for {target_triple}: expected {expected}, got {sha256}"
    );
    Ok((sha256, sig_verified))
}

fn valid_https_base(url: &str) -> bool {
    url.starts_with("https://")
        && url.len() <= 512
        && !url.contains('@')
        && !url.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

fn curl_download(url: &str, dest: &Path) -> Result<()> {
    ensure!(valid_https_base(url), "release URL must use HTTPS");
    let mut cmd = Command::new("curl");
    cmd.args([
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--max-time",
        "60",
        "--output",
    ])
    .arg(dest)
    .arg(url);
    let (status, _, stderr) = process::bounded_output_with_stderr(&mut cmd, DOWNLOAD_SECONDS)?;
    ensure!(
        status.success(),
        "download {url} failed: {}",
        String::from_utf8_lossy(&stderr).trim()
    );
    Ok(())
}

fn download_verified_release(
    version: &str,
    target_triple: &str,
    base_url: &str,
    allowed_signers: Option<&Path>,
    signer_identity: Option<&str>,
) -> Result<ReleaseArtifact> {
    ensure!(
        valid_https_base(base_url),
        "release base URL must use HTTPS"
    );
    let cache_root = release_cache_root()?;
    let version_dir = cache_root.join(version);
    let target_dir = version_dir.join(target_triple);
    fs::create_dir_all(&target_dir)?;
    fs::set_permissions(&target_dir, fs::Permissions::from_mode(0o700))?;

    let base = base_url.trim_end_matches('/');
    let staging_sums = version_dir.join("SHA256SUMS.staging");
    let staging_sig = version_dir.join("SHA256SUMS.sshsig.staging");
    let staging_bin = target_dir.join(".keel.download.staging");

    curl_download(&format!("{base}/SHA256SUMS"), &staging_sums)?;
    let sums_bytes = managed_fs::read_prefix(&staging_sums, CHECKSUM_LIMIT as usize + 1)?;
    ensure!(
        sums_bytes.len() <= CHECKSUM_LIMIT as usize,
        "downloaded SHA256SUMS exceeds cap"
    );
    let sums_text = String::from_utf8(sums_bytes)?;

    let mut sig_verified = false;
    if curl_download(&format!("{base}/SHA256SUMS.sshsig"), &staging_sig).is_ok() {
        let signers = allowed_signers
            .map(PathBuf::from)
            .or_else(default_allowed_signers)
            .context("downloaded signature requires allowed_signers")?;
        let identity = signer_identity
            .map(str::to_owned)
            .unwrap_or_else(default_signer_identity);
        verify_ssh_signature(
            &staging_sums,
            &staging_sig,
            &signers,
            VERIFY_NAMESPACE,
            &identity,
        )?;
        fs::rename(&staging_sig, version_dir.join("SHA256SUMS.sshsig"))?;
        sig_verified = true;
    }
    fs::rename(&staging_sums, version_dir.join("SHA256SUMS"))?;

    let artifact_name = format!("keel-{target_triple}");
    let expected = parse_sha256sums(&sums_text, &artifact_name)
        .or_else(|_| parse_sha256sums(&sums_text, &format!("{target_triple}/keel")))?;
    curl_download(&format!("{base}/{artifact_name}"), &staging_bin)?;
    let actual_sha = component::digest(File::open(&staging_bin)?, BINARY_LIMIT)?;
    ensure!(
        actual_sha == expected,
        "downloaded release SHA-256 mismatch for {target_triple}"
    );
    fs::set_permissions(&staging_bin, fs::Permissions::from_mode(0o755))?;
    let final_bin = target_dir.join("keel");
    fs::rename(&staging_bin, &final_bin)?;

    Ok(ReleaseArtifact {
        target: target_triple.to_owned(),
        version: version.to_owned(),
        binary_path: final_bin,
        sha256: actual_sha,
        source: "https_download".to_owned(),
        signature_verified: sig_verified,
    })
}

fn platform_matches_local(os: &str, arch: &str) -> bool {
    let local_os = std::env::consts::OS;
    let local_arch = std::env::consts::ARCH;
    (os == "Darwin" && local_os == "macos" || os == "Linux" && local_os == "linux")
        && ((arch == "arm64" || arch == "aarch64") && local_arch == "aarch64"
            || arch == "x86_64" && local_arch == "x86_64")
}

/// Resolve and verify a release binary for `(os, arch)` from explicit path, cache, current binary, or HTTPS.
pub fn resolve_release_artifact(
    os: &str,
    arch: &str,
    explicit_binary: Option<&Path>,
    release_base_url: Option<&str>,
    allowed_signers: Option<&Path>,
    signer_identity: Option<&str>,
) -> Result<ReleaseArtifact> {
    let target_triple = release_target(os, arch)?;
    let version = env!("CARGO_PKG_VERSION");

    if let Some(explicit) = explicit_binary {
        let (path, sha256) = local_binary_for(Some(explicit))?;
        return Ok(ReleaseArtifact {
            target: target_triple.to_owned(),
            version: version.to_owned(),
            binary_path: path,
            sha256,
            source: "explicit_binary".to_owned(),
            signature_verified: false,
        });
    }

    if let Ok(cache_root) = release_cache_root() {
        for ver_label in [version.to_owned(), format!("v{version}")] {
            let version_dir = cache_root.join(&ver_label);
            let target_dir = version_dir.join(target_triple);
            let cached_bin = target_dir.join("keel");
            if managed_fs::regular_file(&cached_bin)?.is_some() {
                let (sha256, sig_verified) = verify_cached_release(
                    &version_dir,
                    &target_dir,
                    target_triple,
                    &cached_bin,
                    allowed_signers,
                    signer_identity,
                )?;
                return Ok(ReleaseArtifact {
                    target: target_triple.to_owned(),
                    version: ver_label,
                    binary_path: cached_bin,
                    sha256,
                    source: "local_cache".to_owned(),
                    signature_verified: sig_verified,
                });
            }
        }
    }

    if platform_matches_local(os, arch) {
        let (path, sha256) = local_binary_for(None)?;
        return Ok(ReleaseArtifact {
            target: target_triple.to_owned(),
            version: version.to_owned(),
            binary_path: path,
            sha256,
            source: "current_exe".to_owned(),
            signature_verified: false,
        });
    }

    let env_url = std::env::var("KEEL_RELEASE_BASE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty());
    if let Some(base_url) = release_base_url.or(env_url.as_deref()) {
        return download_verified_release(
            version,
            target_triple,
            base_url,
            allowed_signers,
            signer_identity,
        );
    }

    bail!(
        "no verified release binary cached for {target_triple} at ~/.cache/keel/releases/{version}/{target_triple}/keel"
    )
}

fn resolve_release_preview_from_probe(
    host_id: &str,
    row: &Value,
    explicit_binary: Option<&Path>,
    release_base_url: Option<&str>,
    allowed_signers: Option<&Path>,
    signer_identity: Option<&str>,
) -> Result<ReleaseDeployPreview> {
    let os = row["os"].as_str().context("missing os")?.to_owned();
    let arch = row["arch"].as_str().context("missing arch")?.to_owned();
    let remote_path = row["binary_path"]
        .as_str()
        .context("missing binary_path")?
        .to_owned();
    let before_sha256 = row["before_sha256"].as_str().map(str::to_owned);
    let artifact = resolve_release_artifact(
        &os,
        &arch,
        explicit_binary,
        release_base_url,
        allowed_signers,
        signer_identity,
    )?;
    let strategy = if platform_matches_local(&os, &arch) {
        "copy_verified_binary"
    } else {
        "copy_verified_release"
    };
    Ok(ReleaseDeployPreview {
        host: host_id.to_owned(),
        os,
        arch,
        target: artifact.target,
        strategy: strategy.to_owned(),
        binary_path: artifact.binary_path,
        expected_sha256: artifact.sha256,
        remote_path,
        before_sha256,
        signature_verified: artifact.signature_verified,
    })
}

/// Preview a cross-OS release deployment for one host, returning its expected binary SHA-256.
pub fn preview_release_deploy(
    host_id: &str,
    connection: &schema::Connection,
    install_dir_path: Option<&Path>,
    explicit_binary: Option<&Path>,
    release_base_url: Option<&str>,
    allowed_signers: Option<&Path>,
    signer_identity: Option<&str>,
) -> Result<ReleaseDeployPreview> {
    let dir = match install_dir_path {
        Some(path) => {
            let abs = managed_fs::absolute(path)?;
            ensure!(
                !abs.to_string_lossy().contains('\n'),
                "invalid install path"
            );
            abs.display().to_string()
        }
        None => String::new(),
    };
    let row = probe(target(connection), &dir, "", "0")?;
    resolve_release_preview_from_probe(
        host_id,
        &row,
        explicit_binary,
        release_base_url,
        allowed_signers,
        signer_identity,
    )
}

/// Apply a verified binary push over SSH/local with staging, SHA-256 check, `--version` smoke test, and `.bak` rollback.
pub fn apply_release_deploy(
    host_id: &str,
    connection: &schema::Connection,
    install_dir_path: Option<&Path>,
    binary_path: &Path,
    expected_sha256: &str,
) -> Result<ReleaseDeployReceipt> {
    ensure!(valid_hex_sha256(expected_sha256), "invalid expected_sha256");
    let (resolved_bin, actual_sha) = local_binary_for(Some(binary_path))?;
    ensure!(
        actual_sha == expected_sha256.to_ascii_lowercase(),
        "local release binary changed since preview: expected {expected_sha256}, got {actual_sha}"
    );
    let dir = match install_dir_path {
        Some(path) => {
            let abs = managed_fs::absolute(path)?;
            ensure!(
                !abs.to_string_lossy().contains('\n'),
                "invalid install path"
            );
            abs.display().to_string()
        }
        None => String::new(),
    };
    let id = jobs::new_id()?;
    let bytes = target(connection).shell_input(
        &format!("{SAFETY}{COPY}"),
        &[&dir, &id, &actual_sha],
        File::open(&resolved_bin)?,
        INSTALL_SECONDS,
    )?;
    let output = String::from_utf8(bytes)?;
    let version = output
        .lines()
        .last()
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .context("version missing after release deploy")?
        .to_owned();
    let target_name = if let Ok(probe_row) = probe(target(connection), &dir, "", "0") {
        let os = probe_row["os"].as_str().unwrap_or("");
        let arch = probe_row["arch"].as_str().unwrap_or("");
        release_target(os, arch).unwrap_or("unknown").to_owned()
    } else {
        "unknown".to_owned()
    };
    Ok(ReleaseDeployReceipt {
        host: host_id.to_owned(),
        status: "applied".to_owned(),
        target: target_name,
        binary_path: resolved_bin.display().to_string(),
        sha256: actual_sha,
        version,
    })
}

/// Validated remote checkout from the flag, then the environment. Empty means unset.
fn source_repo(options: &Options) -> Result<String> {
    let source = match options.source_repo.clone().or_else(env_source) {
        Some(path) => path
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("source checkout path must be UTF-8"))?,
        None => return Ok(String::new()),
    };
    ensure!(
        (source.starts_with('/') || source.starts_with("~/"))
            && source.len() <= 4096
            && !source.chars().any(char::is_control),
        "source checkout must be an absolute or ~/ path on the target host"
    );
    Ok(source)
}

fn env_source() -> Option<PathBuf> {
    std::env::var_os(SOURCE_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Only a local target may fall back to the checkout around the current directory.
fn discover_flag(connection: &schema::Connection) -> &'static str {
    match connection {
        schema::Connection::Local {} => "1",
        schema::Connection::Ssh { .. } => "0",
    }
}

fn probe(target: Target<'_>, dir: &str, source: &str, discover: &str) -> Result<Value> {
    let script = format!("{SAFETY}{SOURCE}{PROBE}");
    let output = target.shell(&script, &[dir, source, discover], PROBE_SECONDS)?;
    let text = String::from_utf8(output)?;
    let lines: Vec<_> = text.lines().collect();
    ensure!(lines.len() == 7, "invalid host probe response");
    ensure!(lines[5] == "0" || lines[5] == "1", "invalid cargo probe");
    ensure!(lines[6] == "0" || lines[6] == "1", "invalid source probe");
    Ok(json!({"os":lines[0],"arch":lines[1],"binary_path":lines[2],
        "before_sha256":if lines[3].is_empty(){None}else{Some(lines[3])},
        "version":lines[4],"cargo_available":lines[5]=="1","source_available":lines[6]=="1"}))
}

struct PlanItem {
    row: Value,
    artifact: Option<(PathBuf, String)>,
}

fn resolve_signature_policy(signature: Option<&str>) -> Result<(bool, Option<PathBuf>)> {
    let Some(raw) = signature.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((false, None));
    };
    if matches!(raw, "required" | "verify" | "true") {
        return Ok((true, None));
    }
    let path = managed_fs::absolute(Path::new(raw))?;
    managed_fs::regular_file(&path)?.context("allowed_signers file missing")?;
    Ok((true, Some(path)))
}

fn plans(options: &Options) -> Result<(Vec<PlanItem>, PathBuf, String)> {
    let config_path = crate::resolve_existing_config(options.config.as_deref())?;
    let fleet = schema::load(&config_path)?;
    if let Some(host) = &options.host {
        ensure!(fleet.hosts.contains_key(host), "unknown fleet host");
    }
    if let Some(expected) = options.sha256.as_deref() {
        ensure!(valid_hex_sha256(expected), "invalid --sha256 digest");
    }
    let (require_sig, allowed_signers) = resolve_signature_policy(options.signature.as_deref())?;
    let release_mode =
        options.release_url.is_some() || options.sha256.is_some() || options.signature.is_some();
    let (binary, local_sha) = if release_mode && options.binary.is_none() {
        local_binary(options).unwrap_or_else(|_| (PathBuf::new(), String::new()))
    } else {
        local_binary(options)?
    };
    let dir = install_dir(options)?;
    let source = source_repo(options)?;
    let mut items = Vec::new();
    for (id, host) in &fleet.hosts {
        if options.host.as_ref().is_some_and(|selected| selected != id) {
            continue;
        }
        if release_mode {
            let preview = preview_release_deploy(
                id,
                &host.connection,
                options.install_dir.as_deref(),
                options.binary.as_deref(),
                options.release_url.as_deref(),
                allowed_signers.as_deref(),
                None,
            )?;
            if let Some(expected) = options.sha256.as_deref() {
                ensure!(
                    preview.expected_sha256.eq_ignore_ascii_case(expected),
                    "release binary SHA-256 mismatch for {id}: expected {expected}, got {}",
                    preview.expected_sha256
                );
            }
            if require_sig {
                ensure!(
                    preview.signature_verified,
                    "release signature verification required for {id}"
                );
            }
            let row = json!({
                "os": preview.os,
                "arch": preview.arch,
                "binary_path": preview.remote_path,
                "before_sha256": preview.before_sha256,
                "target": preview.target,
                "artifact_sha256": preview.expected_sha256,
                "signature_verified": preview.signature_verified,
                "host": id,
                "strategy": "copy_verified_release",
                "status": "planned",
            });
            items.push(PlanItem {
                row,
                artifact: Some((preview.binary_path, preview.expected_sha256)),
            });
            continue;
        }
        let mut row = probe(
            target(&host.connection),
            &dir,
            &source,
            discover_flag(&host.connection),
        )?;
        let os = row["os"].as_str().context("missing os")?.to_owned();
        let arch = row["arch"].as_str().context("missing arch")?.to_owned();
        let matching = platform_matches_local(&os, &arch);
        let release_target_name = release_target(&os, &arch).ok();
        let mut artifact_override: Option<(PathBuf, String)> = None;
        let strategy = if matching {
            "copy_verified_binary"
        } else if options.binary.is_none()
            && let Ok(preview) =
                resolve_release_preview_from_probe(id, &row, None, None, None, None)
        {
            row["target"] = json!(preview.target);
            row["artifact_sha256"] = json!(preview.expected_sha256);
            row["signature_verified"] = json!(preview.signature_verified);
            artifact_override = Some((preview.binary_path, preview.expected_sha256));
            "copy_verified_release"
        } else {
            let target_label = release_target_name.unwrap_or("target");
            ensure!(
                options.binary.is_none(),
                "explicit --binary cannot be copied cross-OS to {id} ({target_label}); supply a verified release binary for {target_label} or omit --binary with --from-source"
            );
            ensure!(
                options.from_source,
                "no verified release or binary artifact available for {id} ({target_label}); build/fetch an artifact for {target_label} or pass --from-source to build from remote checkout"
            );
            ensure!(
                row["cargo_available"] == true,
                "cargo unavailable on {id} (and no cached release artifact for {target_label})"
            );
            ensure!(
                row["source_available"] == true,
                "Keel source checkout unavailable on {id} (and no cached release artifact for {target_label}); pass --source-repo or set {SOURCE_ENV} to a checkout path on that host"
            );
            if !source.is_empty() {
                row["source_repo"] = json!(source);
            }
            "remote_cargo_build"
        };
        if let Some(target_name) = release_target_name {
            row["target"] = json!(target_name);
        }
        row["host"] = json!(id);
        row["strategy"] = json!(strategy);
        row["status"] = json!("planned");
        items.push(PlanItem {
            row,
            artifact: artifact_override,
        });
    }
    Ok((items, binary, local_sha))
}

/// Sets `manifest` to the Cargo.toml that defines the `keel` package, or to empty.
/// Accepts a standalone checkout or a repository with the crate in `keel/`.
const SOURCE: &str = r##"
keel_crate() {
  [ -d "$1" ] && [ ! -L "$1" ] && [ -f "$1/Cargo.toml" ] && [ ! -L "$1/Cargo.toml" ] || return 1
  awk '
    /^[ \t]*\[/ { package = ($0 ~ /^[ \t]*\[[ \t]*package[ \t]*\][ \t\r]*(#.*)?$/) }
    package && /^[ \t]*name[ \t]*=[ \t]*["\047]keel["\047][ \t\r]*(#.*)?$/ { found = 1 }
    END { exit !found }
  ' "$1/Cargo.toml"
}
in_checkout() {
  for crate in "${1%/}" "${1%/}/keel"; do
    if keel_crate "$crate"; then manifest=$crate/Cargo.toml; return 0; fi
  done
  return 1
}
find_manifest() {
  manifest=
  repo=$1
  case "$repo" in "~/"*) repo=$HOME/${repo#\~/} ;; esac
  if [ -n "$repo" ]; then
    safe "$repo"
    in_checkout "$repo" || :
  elif [ "$2" = 1 ]; then
    repo=$(pwd -P)
    while [ -n "$repo" ] && ! in_checkout "$repo"; do repo=${repo%/*}; done
  fi
}
"##;

const PROBE: &str = r#"
dir=$1; [ -n "$dir" ] || dir=$HOME/.local/bin
safe "$dir"; path=$dir/keel; safe "$path"
os=$(uname -s); arch=$(uname -m)
before=; version=
if [ -f "$path" ]; then before=$(sha "$path"); version=$("$path" --version 2>/dev/null || true); fi
cargo=0
if command -v cargo >/dev/null 2>&1 || [ -x "$HOME/.cargo/bin/cargo" ]; then cargo=1; fi
find_manifest "$2" "$3"
source=0; [ -z "$manifest" ] || source=1
printf '%s\n%s\n%s\n%s\n%s\n%s\n%s\n' "$os" "$arch" "$path" "$before" "$version" "$cargo" "$source"
"#;

const COPY: &str = r#"
dir=$1; [ -n "$dir" ] || dir=$HOME/.local/bin
safe "$dir"; safe "$dir/keel"
[ ! -e "$dir" ] || [ -d "$dir" ] || exit 23
mkdir -p "$dir"
safe "$dir"; safe "$dir/keel"
stage=$dir/.keel.new.$2
backup=$dir/.keel.bak.$2
safe "$stage"; safe "$backup"
(umask 077; cat > "$stage") || exit 24
[ "$(sha "$stage")" = "$3" ] || { rm -f "$stage"; exit 25; }
chmod 755 "$stage"
safe "$dir/keel"
had_prev=0
if [ -f "$dir/keel" ]; then
  cp -p "$dir/keel" "$backup" || { rm -f "$stage"; exit 27; }
  had_prev=1
fi
mv -f "$stage" "$dir/keel"
[ "$(sha "$dir/keel")" = "$3" ] || {
  if [ "$had_prev" = 1 ] && [ -f "$backup" ]; then mv -f "$backup" "$dir/keel"; else rm -f "$dir/keel"; fi
  exit 26
}
if ! version=$("$dir/keel" --version 2>/dev/null); then
  if [ "$had_prev" = 1 ] && [ -f "$backup" ]; then mv -f "$backup" "$dir/keel"; else rm -f "$dir/keel"; fi
  exit 28
fi
rm -f "$backup"
printf '%s\n' "$version"
"#;

const BUILD: &str = r#"
dir=$1; [ -n "$dir" ] || dir=$HOME/.local/bin
safe "$dir"; safe "$dir/keel"
find_manifest "$2" "$4"
[ -n "$manifest" ] || exit 27
safe "$manifest"
if command -v cargo >/dev/null 2>&1; then cargo_cmd=$(command -v cargo)
else cargo_cmd=$HOME/.cargo/bin/cargo; fi
[ -x "$cargo_cmd" ] || exit 28
safe "$HOME/.keel"; safe "$HOME/.keel/build"
"$cargo_cmd" build --release --locked --jobs 6 --manifest-path "$manifest" --target-dir "$HOME/.keel/build" >/dev/null || exit 29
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
    let (items, _, local_sha) = plans(options)?;
    let rows: Vec<Value> = items.into_iter().map(|item| item.row).collect();
    Ok(json!({"status":"planned","hosts":rows,"binary_sha256":local_sha}))
}

fn apply_host(
    item: &PlanItem,
    host: &schema::Host,
    options: &Options,
    dir: &str,
    id: &str,
    binary: &PathBuf,
    local_sha: &str,
) -> Result<(String, String)> {
    let strategy = item.row["strategy"].as_str().unwrap_or("");
    if strategy == "copy_verified_release" {
        let host_id = item.row["host"].as_str().unwrap_or("remote");
        let (artifact_bin, artifact_sha) = item
            .artifact
            .as_ref()
            .context("missing resolved release artifact")?;
        let receipt = apply_release_deploy(
            host_id,
            &host.connection,
            options.install_dir.as_deref(),
            artifact_bin,
            artifact_sha,
        )?;
        return Ok((receipt.sha256, receipt.version));
    }
    let target = target(&host.connection);
    let (push_sha, bytes) = if strategy == "copy_verified_binary" {
        (
            local_sha.to_owned(),
            target.shell_input(
                &format!("{SAFETY}{COPY}"),
                &[dir, id, local_sha],
                File::open(binary)?,
                INSTALL_SECONDS,
            )?,
        )
    } else {
        let source = source_repo(options)?;
        (
            String::new(),
            target.shell(
                &format!("{SAFETY}{SOURCE}{BUILD}"),
                &[dir, &source, id, discover_flag(&host.connection)],
                INSTALL_SECONDS,
            )?,
        )
    };
    let output = String::from_utf8(bytes)?;
    let lines: Vec<_> = output.lines().collect();
    let (sha, version) = if strategy == "copy_verified_binary" {
        (
            push_sha,
            lines.last().copied().context("version missing")?.to_owned(),
        )
    } else {
        (
            lines.first().copied().context("digest missing")?.to_owned(),
            lines.last().copied().context("version missing")?.to_owned(),
        )
    };
    ensure!(valid_hex_sha256(&sha), "invalid installed digest");
    ensure!(
        !version.is_empty() && version.len() <= 256,
        "invalid installed version"
    );
    Ok((sha, version))
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let (mut items, binary, local_sha) = plans(&options)?;
    let mut failed = false;
    if options.apply {
        let config_path = crate::resolve_existing_config(options.config.as_deref())?;
        let fleet = schema::load(&config_path)?;
        let id = jobs::new_id()?;
        let dir = install_dir(&options)?;
        for item in &mut items {
            let host_id = item.row["host"]
                .as_str()
                .context("missing host id")?
                .to_owned();
            let host = fleet.hosts.get(&host_id).context("host changed")?;
            match apply_host(item, host, &options, &dir, &id, &binary, &local_sha) {
                Ok((sha, version)) => {
                    item.row["after_sha256"] = json!(sha);
                    item.row["version"] = json!(version);
                    item.row["status"] = json!("applied");
                }
                Err(error) => {
                    item.row["status"] = json!("failed");
                    item.row["error"] = json!(format!("{error:#}"));
                    failed = true;
                    break;
                }
            }
        }
    }
    let rows: Vec<Value> = items.into_iter().map(|item| item.row).collect();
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Result<Self> {
            let dir = std::env::temp_dir().join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir.canonicalize()?))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn source_manifest_must_define_the_keel_package() -> Result<()> {
        let temp = TempDir::new("keel-source")?;
        let root = &temp.0;
        let script = format!(
            "{SAFETY}{SOURCE}\ncd \"$3\" || exit 9\nfind_manifest \"$1\" \"$2\"\nprintf %s \"$manifest\""
        );
        let find = |source: &str, discover: &str, cwd: &Path| -> Result<String> {
            let cwd = cwd.to_string_lossy();
            let output = Target::local().shell(&script, &[source, discover, &cwd], 10)?;
            Ok(String::from_utf8(output)?)
        };
        for (folder, body) in [
            ("standalone", "[package]\nname = \"keel\" # crate\n"),
            ("monorepo", "[workspace]\nmembers = [\"keel\"]\n"),
            (
                "monorepo/keel",
                "[ package ]\r\nversion = \"1.0.0\"\r\nname='keel'\r\n",
            ),
            (
                "other",
                "[package]\nname = \"other\"\n[[bin]]\nname = \"keel\"\n",
            ),
            ("prefixed", "[package]\nname = \"keel-extra\"\n"),
        ] {
            fs::create_dir_all(root.join(folder).join("src"))?;
            fs::write(root.join(folder).join("Cargo.toml"), body)?;
        }
        for (folder, manifest) in [
            ("standalone", Some("standalone/Cargo.toml")),
            ("monorepo", Some("monorepo/keel/Cargo.toml")),
            ("monorepo/keel", Some("monorepo/keel/Cargo.toml")),
            ("other", None),
            ("prefixed", None),
            ("missing", None),
        ] {
            let expected =
                manifest.map_or(String::new(), |path| root.join(path).display().to_string());
            let source = root.join(folder).display().to_string();
            assert_eq!(find(&source, "0", root)?, expected, "{folder}");
        }
        let nested = root.join("monorepo/src");
        assert_eq!(
            find("", "1", &nested)?,
            root.join("monorepo/keel/Cargo.toml").display().to_string(),
            "local discovery walks up from the current directory"
        );
        assert_eq!(find("", "0", &nested)?, "", "remote hosts never guess");
        Ok(())
    }

    #[test]
    fn release_target_maps_supported_platforms_and_rejects_unknown() -> Result<()> {
        assert_eq!(
            release_target("Linux", "x86_64")?,
            "x86_64-unknown-linux-musl"
        );
        assert_eq!(
            release_target("Linux", "aarch64")?,
            "aarch64-unknown-linux-musl"
        );
        assert_eq!(release_target("Darwin", "arm64")?, "aarch64-apple-darwin");
        assert_eq!(release_target("Darwin", "x86_64")?, "x86_64-apple-darwin");
        assert!(release_target("FreeBSD", "x86_64").is_err());
        assert!(release_target("Linux", "riscv64").is_err());
        Ok(())
    }

    #[test]
    fn parse_sha256sums_extracts_matching_digest_and_rejects_missing() -> Result<()> {
        let sum_linux = "a".repeat(64);
        let sum_darwin = "b".repeat(64);
        let sums = format!(
            "# release checksums\n{sum_linux}  x86_64-unknown-linux-musl/keel\n{sum_darwin} *keel-aarch64-apple-darwin\n"
        );
        assert_eq!(
            parse_sha256sums(&sums, "x86_64-unknown-linux-musl/keel")?,
            sum_linux
        );
        assert_eq!(
            parse_sha256sums(&sums, "keel-aarch64-apple-darwin")?,
            sum_darwin
        );
        assert!(parse_sha256sums(&sums, "x86_64-apple-darwin").is_err());
        Ok(())
    }

    #[test]
    fn verify_ssh_signature_checks_real_openssh_signatures() -> Result<()> {
        let tmp = TempDir::new("keel-sshsig")?;
        let key = tmp.0.join("signing_key");
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()?;
        ensure!(status.success(), "ssh-keygen key creation failed");
        let pub_text = fs::read_to_string(tmp.0.join("signing_key.pub"))?;
        let allowed = tmp.0.join("allowed_signers");
        fs::write(&allowed, format!("release@keel {pub_text}"))?;

        let payload = tmp.0.join("SHA256SUMS");
        let bin_sha = "c".repeat(64);
        fs::write(
            &payload,
            format!("{bin_sha}  x86_64-unknown-linux-musl/keel\n"),
        )?;
        let sign_status = Command::new("ssh-keygen")
            .args(["-Y", "sign", "-f"])
            .arg(&key)
            .args(["-n", VERIFY_NAMESPACE])
            .arg(&payload)
            .status()?;
        ensure!(sign_status.success(), "ssh-keygen -Y sign failed");
        let sig = tmp.0.join("SHA256SUMS.sig");
        assert!(sig.is_file());

        verify_ssh_signature(&payload, &sig, &allowed, VERIFY_NAMESPACE, "release@keel")?;

        // Tamper payload -> verification must fail closed.
        fs::write(
            &payload,
            format!("{}  x86_64-unknown-linux-musl/keel\n", "d".repeat(64)),
        )?;
        assert!(
            verify_ssh_signature(&payload, &sig, &allowed, VERIFY_NAMESPACE, "release@keel")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn verify_cached_release_and_rollback_on_smoke_check_failure() -> Result<()> {
        let tmp = TempDir::new("keel-deploy-rollback")?;
        let version_dir = tmp.0.join("releases/0.1.1");
        let target_dir = version_dir.join("x86_64-unknown-linux-musl");
        fs::create_dir_all(&target_dir)?;
        let cached_bin = target_dir.join("keel");
        fs::write(&cached_bin, b"#!/bin/sh\necho 'keel 0.1.1'\n")?;
        fs::set_permissions(&cached_bin, fs::Permissions::from_mode(0o755))?;
        let bin_sha = component::digest(File::open(&cached_bin)?, BINARY_LIMIT)?;

        let key = tmp.0.join("signing_key");
        ensure!(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&key)
                .status()?
                .success(),
            "ssh-keygen failed"
        );
        let pub_text = fs::read_to_string(tmp.0.join("signing_key.pub"))?;
        let allowed = tmp.0.join("allowed_signers");
        fs::write(&allowed, format!("release@keel {pub_text}"))?;
        let sums = version_dir.join("SHA256SUMS");
        fs::write(
            &sums,
            format!("{bin_sha}  x86_64-unknown-linux-musl/keel\n"),
        )?;
        ensure!(
            Command::new("ssh-keygen")
                .args(["-Y", "sign", "-f"])
                .arg(&key)
                .args(["-n", VERIFY_NAMESPACE])
                .arg(&sums)
                .status()?
                .success(),
            "ssh-keygen sign failed"
        );

        let (verified_sha, sig_ok) = verify_cached_release(
            &version_dir,
            &target_dir,
            "x86_64-unknown-linux-musl",
            &cached_bin,
            Some(&allowed),
            Some("release@keel"),
        )?;
        assert_eq!(verified_sha, bin_sha);
        assert!(sig_ok);

        // Install good binary, then try applying a failing binary -> must roll back to original.
        let install_dir = tmp.0.join("bin");
        let good_bin = tmp.0.join("good-keel");
        fs::write(&good_bin, b"#!/bin/sh\necho 'keel good'\n")?;
        fs::set_permissions(&good_bin, fs::Permissions::from_mode(0o755))?;
        let good_sha = component::digest(File::open(&good_bin)?, BINARY_LIMIT)?;
        let receipt = apply_release_deploy(
            "local",
            &schema::Connection::Local {},
            Some(&install_dir),
            &good_bin,
            &good_sha,
        )?;
        assert_eq!(receipt.version, "keel good");

        let bad_bin = tmp.0.join("bad-keel");
        fs::write(&bad_bin, b"#!/bin/sh\nexit 42\n")?;
        fs::set_permissions(&bad_bin, fs::Permissions::from_mode(0o755))?;
        let bad_sha = component::digest(File::open(&bad_bin)?, BINARY_LIMIT)?;
        assert!(
            apply_release_deploy(
                "local",
                &schema::Connection::Local {},
                Some(&install_dir),
                &bad_bin,
                &bad_sha,
            )
            .is_err()
        );
        // Original binary must have been restored.
        assert_eq!(fs::read(install_dir.join("keel"))?, fs::read(&good_bin)?);
        Ok(())
    }
}
