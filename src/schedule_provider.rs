//! Binary locations shared by schedule renderers. Remote defaults are target paths.
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

pub fn checked_binary(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "scheduler binary path must be absolute");
    ensure!(
        path.to_str().is_some_and(|text| text
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._- ".contains(&c))),
        "unsupported scheduler binary path characters"
    );
    Ok(path.to_owned())
}

pub fn binary(local: bool, macos: bool) -> Result<String> {
    let path = if local {
        let executable = std::env::current_exe()?;
        let target = executable.canonicalize()?;
        let invoked = std::env::args_os().next().map(PathBuf::from);
        let stable = invoked.filter(|path| {
            path.is_absolute()
                && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink())
                && path.canonicalize().ok().as_ref() == Some(&target)
        });
        let stable = stable.or_else(|| {
            std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join("keel"))
                    .find(|path| {
                        path.is_absolute() && path.canonicalize().ok().as_ref() == Some(&target)
                    })
            })
        });
        stable.unwrap_or(executable)
    } else if macos {
        PathBuf::from("/opt/homebrew/bin/keel")
    } else {
        PathBuf::from("/usr/local/bin/keel")
    };
    Ok(checked_binary(&path)?
        .to_str()
        .context("Keel executable must be UTF-8")?
        .to_owned())
}
