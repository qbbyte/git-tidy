use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub host: String,
    pub origin: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeUrls {
    pub host: Option<String>,
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub compare: Option<String>,
}

pub fn base_from_remote(remote: &str) -> Option<Base> {
    use std::borrow::Cow;
    let raw = remote.trim();
    let rest: Cow<'_, str> = if let Some(s) = raw.strip_prefix("git@") {
        Cow::Owned(s.replacen(':', "/", 1))
    } else if let Some(s) = raw.strip_prefix("https://") {
        Cow::Borrowed(s)
    } else if let Some(s) = raw.strip_prefix("http://") {
        Cow::Borrowed(s)
    } else if let Some(s) = raw.strip_prefix("ssh://") {
        Cow::Borrowed(s)
    } else if let Some(s) = raw.strip_prefix("git://") {
        Cow::Borrowed(s)
    } else {
        return None;
    };
    let rest = rest.as_ref();
    let rest = rest.rsplit_once('@').map(|(_, tail)| tail).unwrap_or(rest);
    let (host, path) = rest.split_once('/')?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() || !path.contains('/') {
        return None;
    }
    let scheme = if raw.starts_with("http://") {
        "http"
    } else {
        "https"
    };
    Some(Base {
        host: host.to_string(),
        origin: format!("{scheme}://{host}/{path}"),
    })
}

pub fn urls(
    remote: &str,
    sha: Option<&str>,
    branch: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
) -> ForgeUrls {
    let Some(base) = base_from_remote(remote) else {
        return ForgeUrls::default();
    };
    let commit = sha
        .filter(|s| !s.is_empty())
        .map(|s| format!("{}/commit/{}", base.origin, encode(s)));
    let branch = branch
        .filter(|s| !s.is_empty())
        .map(|s| format!("{}/tree/{}", base.origin, encode(s)));
    let compare = match (from.filter(|s| !s.is_empty()), to.filter(|s| !s.is_empty())) {
        (Some(from), Some(to)) => {
            if base.host.contains("bitbucket.org") {
                Some(format!(
                    "{}/branches/compare/{}..{}",
                    base.origin,
                    encode(to),
                    encode(from)
                ))
            } else {
                Some(format!(
                    "{}/compare/{}...{}",
                    base.origin,
                    encode(from),
                    encode(to)
                ))
            }
        }
        _ => None,
    };
    ForgeUrls {
        host: Some(base.host),
        commit,
        branch,
        compare,
    }
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_https_and_scp_style_remotes() {
        let https = base_from_remote("https://github.com/qbbyte/git-tidy.git").expect("https");
        assert_eq!(https.host, "github.com");
        assert_eq!(https.origin, "https://github.com/qbbyte/git-tidy");

        let scp = base_from_remote("git@github.com:qbbyte/git-tidy.git").expect("scp");
        assert_eq!(scp, https);

        let ssh =
            base_from_remote("ssh://git@gitlab.example.com:2222/group/sub/repo.git").expect("ssh");
        assert_eq!(ssh.host, "gitlab.example.com:2222");
        assert_eq!(ssh.origin, "https://gitlab.example.com:2222/group/sub/repo");
    }

    #[test]
    fn builds_links_for_known_and_self_hosted_forges() {
        let links = urls(
            "https://github.com/qbbyte/git-tidy.git",
            Some("abc123"),
            Some("feat/中文 #1"),
            Some("main"),
            Some("dev"),
        );
        assert_eq!(links.host.as_deref(), Some("github.com"));
        assert_eq!(
            links.commit.as_deref(),
            Some("https://github.com/qbbyte/git-tidy/commit/abc123")
        );
        assert_eq!(
            links.branch.as_deref(),
            Some("https://github.com/qbbyte/git-tidy/tree/feat/%E4%B8%AD%E6%96%87%20%231")
        );
        assert_eq!(
            links.compare.as_deref(),
            Some("https://github.com/qbbyte/git-tidy/compare/main...dev")
        );

        let bitbucket = urls(
            "git@bitbucket.org:team/repo.git",
            None,
            None,
            Some("main"),
            Some("dev"),
        );
        assert_eq!(
            bitbucket.compare.as_deref(),
            Some("https://bitbucket.org/team/repo/branches/compare/dev..main")
        );
    }

    #[test]
    fn unsupported_remote_yields_no_links() {
        let links = urls("D:/local/repo", Some("abc"), Some("main"), None, None);
        assert_eq!(links.host, None);
        assert_eq!(links.commit, None);
        assert_eq!(links.branch, None);
        assert_eq!(links.compare, None);
    }
}
