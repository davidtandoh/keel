//! Canonical repository identity. A checkout is never an identity.
use serde::Serialize;

/// The result of reading one repository URL without contacting it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RepoIdentity {
    /// Ordinary HTTPS or SSH URL whose host is a fully qualified domain name.
    Canonical { key: String },
    /// An SSH config alias or relay. Only an explicit checkout link can resolve it.
    Ambiguous { host: String },
    /// Not a remote repository URL Keel accepts as identity.
    Invalid { reason: &'static str },
}

impl RepoIdentity {
    pub fn key(&self) -> Option<&str> {
        match self {
            Self::Canonical { key } => Some(key),
            _ => None,
        }
    }
}

/// `https://host/owner/repo.git`, `ssh://git@host/owner/repo` and
/// `git@host:owner/repo.git` share the key `host/owner/repo` when host and path match.
pub fn canonical_repo(url: &str) -> RepoIdentity {
    let url = url.trim();
    if url.is_empty() || url.len() > 2048 || url.chars().any(|c| c.is_control() || c == ' ') {
        return RepoIdentity::Invalid {
            reason: "empty, oversized or contains whitespace",
        };
    }
    let (authority, path, scheme_ssh) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if authority.contains('@') {
            return RepoIdentity::Invalid {
                reason: "HTTP URLs must not carry credentials",
            };
        }
        (authority, path, false)
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        (authority, path, true)
    } else if !url.contains("://")
        && let Some((authority, path)) = url.split_once(':')
        && authority.contains('@')
        && !path.starts_with('/')
    {
        (authority, path, true)
    } else {
        return RepoIdentity::Invalid {
            reason: "use an HTTPS or SSH repository URL",
        };
    };
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if scheme_ssh
        && authority
            .split_once('@')
            .is_some_and(|(user, _)| user.contains(':'))
    {
        return RepoIdentity::Invalid {
            reason: "SSH URLs must not carry credentials",
        };
    }
    let host = host_port
        .split_once(':')
        .map_or(host_port, |(host, _)| host)
        .to_ascii_lowercase();
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return RepoIdentity::Invalid {
            reason: "invalid repository host",
        };
    }
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty()
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || path.contains(['?', '#', '\\'])
    {
        return RepoIdentity::Invalid {
            reason: "invalid repository path",
        };
    }
    // A dotless SSH host is a local alias or relay. HTTPS hosts need a domain too.
    if !host.contains('.') || host.ends_with('.') {
        return RepoIdentity::Ambiguous { host };
    }
    RepoIdentity::Canonical {
        key: format!("{host}/{path}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_urls_share_one_key_and_aliases_do_not() {
        let key = Some("github.com/owner/repo");
        for url in [
            "https://github.com/owner/repo.git",
            "https://GitHub.com/owner/repo/",
            "ssh://git@github.com/owner/repo",
            "ssh://git@github.com:22/owner/repo.git",
            "git@github.com:owner/repo.git",
        ] {
            assert_eq!(canonical_repo(url).key(), key, "{url}");
        }
        assert!(matches!(
            canonical_repo("git@github-work:owner/repo.git"),
            RepoIdentity::Ambiguous { .. }
        ));
        for url in [
            "/srv/repo",
            "file:///srv/repo",
            "https://user:pw@github.com/o/r",
            "https://github.com/",
            "https://github.com/o/../r",
        ] {
            assert!(
                matches!(canonical_repo(url), RepoIdentity::Invalid { .. }),
                "{url}"
            );
        }
    }
}
