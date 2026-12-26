use std::path::Path;

use serde::Serialize;

use super::process;
use crate::error::GitError;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub enabled: bool,
    pub format: String,
    pub key: Option<String>,
    pub program: Option<String>,
    pub allowed_signers: Option<String>,
    pub gpg_available: bool,
    pub ssh_available: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Signature {
    pub status: char,
    pub label: String,
    pub signer: Option<String>,
    pub key: Option<String>,
    pub fingerprint: Option<String>,
    pub output: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Badge {
    pub status: char,
    pub label: String,
    pub signer: Option<String>,
}

fn config_get(repo: &Path, key: &str) -> Option<String> {
    let out = process::run(Some(repo), &["config", "--get", key]).ok()?;
    out.success
        .then(|| out.stdout.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn tool_available(args: &[&str]) -> bool {
    process::run(None, args).is_ok_and(|out| out.success)
}

pub fn status(repo: &Path) -> Status {
    let enabled = config_get(repo, "commit.gpgsign")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"));
    Status {
        enabled,
        format: config_get(repo, "gpg.format").unwrap_or_else(|| "openpgp".to_string()),
        key: config_get(repo, "user.signingkey"),
        program: config_get(repo, "gpg.program"),
        allowed_signers: config_get(repo, "gpg.ssh.allowedSignersFile"),
        gpg_available: tool_available(&["gpg", "--version"]),
        ssh_available: tool_available(&["ssh-keygen", "-V"]),
    }
}

pub fn label(status: char) -> &'static str {
    match status {
        'G' => "签名有效",
        'B' => "签名无效",
        'U' => "密钥未知",
        'X' => "签名已过期",
        'Y' => "密钥已过期",
        'E' => "无法验签",
        _ => "未签名",
    }
}

pub fn badge(status: char, signer: Option<String>) -> Option<Badge> {
    (status != 'N').then(|| Badge {
        status,
        label: label(status).to_string(),
        signer,
    })
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

pub fn read(repo: &Path, sha: &str) -> Result<Signature, GitError> {
    let out = process::run(
        Some(repo),
        &["log", "-1", "--format=%G?%x1f%GS%x1f%GK%x1f%GF", sha],
    )?
    .expect_success()?;
    let line = out.trim_end_matches(['\n', '\r']);
    let mut fields = line.splitn(4, '\u{1f}');
    let status = fields.next().and_then(|s| s.chars().next()).unwrap_or('N');
    Ok(Signature {
        status,
        label: label(status).to_string(),
        signer: non_empty(fields.next()),
        key: non_empty(fields.next()),
        fingerprint: non_empty(fields.next()),
        output: String::new(),
    })
}

pub fn verify(repo: &Path, sha: &str) -> Result<Signature, GitError> {
    let mut sig = read(repo, sha)?;
    if sig.status == 'N' {
        sig.output = "这条提交没有签名。".to_string();
        return Ok(sig);
    }
    let out = process::run(Some(repo), &["verify-commit", sha])?;
    let combined = format!("{}{}", out.stdout, out.stderr);
    let output = combined.trim();
    sig.output = if output.is_empty() {
        if out.success {
            "签名有效。".to_string()
        } else {
            "git verify-commit 未能完成验签。".to_string()
        }
    } else {
        output.to_string()
    };
    Ok(sig)
}

pub fn configure(
    repo: &Path,
    enabled: bool,
    format: &str,
    key: Option<&str>,
) -> Result<Status, GitError> {
    if format != "openpgp" && format != "ssh" {
        return Err(GitError::InvalidArgument {
            detail: "签名格式只能是 openpgp 或 ssh".to_string(),
        });
    }
    let enabled = if enabled { "true" } else { "false" };
    for args in [
        vec!["config", "--local", "commit.gpgsign", enabled],
        vec!["config", "--local", "gpg.format", format],
    ] {
        process::run(Some(repo), &args)?.expect_success()?;
    }
    match key {
        Some(value) if value.trim().is_empty() => {
            let _ = process::run(
                Some(repo),
                &["config", "--local", "--unset", "user.signingkey"],
            );
        }
        Some(value) => {
            process::run(
                Some(repo),
                &["config", "--local", "user.signingkey", value.trim()],
            )?
            .expect_success()?;
        }
        None => {}
    }
    Ok(status(repo))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(out.success, "git {args:?} failed: {}", out.stderr);
        out.stdout
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        git_in(dir.path(), &["config", "user.name", "t"]);
        git_in(dir.path(), &["config", "user.email", "t@e.com"]);
        fs::write(dir.path().join("a.txt"), "a\n").expect("write");
        git_in(dir.path(), &["add", "-A"]);
        git_in(dir.path(), &["commit", "-qm", "init"]);
        dir
    }

    #[test]
    fn unsigned_commit_reports_no_signature() {
        let dir = repo();
        let sha = git_in(dir.path(), &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let sig = read(dir.path(), &sha).expect("read");
        assert_eq!(sig.status, 'N');
        assert_eq!(sig.label, "未签名");
        assert!(badge(sig.status, sig.signer).is_none());

        let verified = verify(dir.path(), &sha).expect("verify");
        assert_eq!(verified.output, "这条提交没有签名。");
    }

    #[test]
    fn configure_writes_repo_local_signing_config() {
        let dir = repo();
        let st = configure(dir.path(), true, "ssh", Some("key-id")).expect("configure");
        assert!(st.enabled);
        assert_eq!(st.format, "ssh");
        assert_eq!(st.key.as_deref(), Some("key-id"));
        assert_eq!(
            git_in(
                dir.path(),
                &["config", "--local", "--get", "commit.gpgsign"]
            )
            .trim(),
            "true"
        );

        let cleared = configure(dir.path(), false, "openpgp", Some("")).expect("configure");
        assert!(!cleared.enabled);
        assert_eq!(cleared.format, "openpgp");
        assert!(cleared.key.is_none());
    }

    #[test]
    fn unsupported_format_is_rejected() {
        let dir = repo();
        let err = configure(dir.path(), true, "bogus", None).expect_err("reject");
        assert!(matches!(err, GitError::InvalidArgument { .. }));
    }
}
