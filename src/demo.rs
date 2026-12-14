use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;

const FILES: &[(&str, &str)] = &[
    (
        "README.md",
        "# Keel worker demo\n\n1. Run `sh test.sh`. The test reports a seeded bug.\n2. Ask one worker to fix the arithmetic in `sum.sh`.\n3. Run `sh test.sh` again. It must pass.\n4. Run `git diff --no-index /dev/null sum.sh` to review the result.\n\nTo rehearse in a child worktree, first make a baseline commit here and then use `git worktree add`.\n",
    ),
    ("sum.sh", "sum() { printf '%s\\n' \"$(( $1 - $2 ))\"; }\n"),
    (
        "test.sh",
        "#!/bin/sh\nset -eu\n. ./sum.sh\nactual=$(sum 3 2)\nif [ \"$actual\" != 5 ]; then\n    printf 'sum of 3 and 2: expected 5, got %s\\n' \"$actual\" >&2\n    exit 1\nfi\n",
    ),
    (
        "fleet.yaml",
        "schema_version: '2'\nrung: 1\nhosts:\n  demo:\n    profile: laptop\n    connection: {kind: local}\n    capabilities: [core]\n    resources:\n      max_concurrent_workers: 1\n",
    ),
];

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    dir: PathBuf,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Serialize)]
struct Receipt<'a> {
    dir: &'a Path,
    applied: bool,
    paths: Vec<PathBuf>,
    verify: &'static str,
}

fn validate(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(metadata.is_dir(), "demo target must be a directory");
            ensure!(
                fs::read_dir(path)?.next().transpose()?.is_none(),
                "demo target is not empty"
            );
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn scaffold(path: &Path, exists: bool) -> Result<()> {
    if !exists {
        fs::create_dir(path)?;
    }
    for (name, contents) in FILES {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path.join(name))?
            .write_all(contents.as_bytes())?;
    }
    let status = Command::new("git")
        .args(["init", "--quiet", "--template=", "--initial-branch=main"])
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .current_dir(path)
        .status()
        .context("start git init")?;
    ensure!(status.success(), "git init exited with {status}");
    Ok(())
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    let name = options
        .dir
        .file_name()
        .context("demo target needs a directory name")?;
    let dir = options.dir.with_file_name(name);
    let exists = validate(&dir).with_context(|| format!("check demo target {}", dir.display()))?;
    if options.apply {
        scaffold(&dir, exists).with_context(|| format!("scaffold demo at {}", dir.display()))?;
    }
    let receipt = Receipt {
        dir: &dir,
        applied: options.apply,
        paths: std::iter::once(dir.join(".git"))
            .chain(FILES.iter().map(|(name, _)| dir.join(name)))
            .collect(),
        verify: "sh test.sh",
    };
    if options.json || options.apply {
        crate::json(out, &receipt)?;
    } else {
        writeln!(out, "Would create")?;
        for path in receipt.paths {
            writeln!(out, "  {}", crate::terminal(&path.to_string_lossy()))?;
        }
        writeln!(out, "From the demo directory, run `{}`.", receipt.verify)?;
    }
    Ok(ExitCode::SUCCESS)
}
