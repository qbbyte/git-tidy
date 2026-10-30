use std::path::Path;

use serde::Serialize;

use super::process;
use crate::error::GitError;

const FIELD_SEP: char = '\u{1f}';

/// reflog 里的一条记录。对应 LazyGit 的 undo/redo 面板：每一条都是 HEAD 曾经到过的状态。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReflogEntry {
    /// 这一条 reflog 指向的完整提交号（`reset --hard` 的目标就是它）
    pub hash: String,
    /// 缩写提交号，界面上显示用
    pub short_hash: String,
    /// reflog 选择器，如 `HEAD@{0}`（最新一条）、`HEAD@{1}`…
    pub selector: String,
    /// reflog 主题，如 `commit: feat: x`、`reset: moving to HEAD~1`、
    /// `checkout: moving from A to B`
    pub subject: String,
}

/// 读某个引用的 reflog（默认 HEAD）。
///
/// `git reflog` 是 `git log -g --no-walk` 的别名，吃 `--format`；每条记录用
/// `%H%x1f%h%x1f%gD%x1f%gs` 输出四个字段，用 U+001F 切分（与 refs.rs 一致），
/// 主题里不会含控制字符，文件名/提交信息也安全。
pub fn list(repo: &Path, rev: Option<&str>, limit: usize) -> Result<Vec<ReflogEntry>, GitError> {
    let limit = limit.clamp(1, 200);
    let mut args: Vec<String> = vec![
        "reflog".into(),
        "show".into(),
        "-n".into(),
        limit.to_string(),
        "--format=%H%x1f%h%x1f%gD%x1f%gs".into(),
    ];
    if let Some(rev) = rev {
        args.push(rev.to_string());
    }

    let out = process::run(Some(repo), &process::strs(&args))?;
    if !out.success {
        // 没有提交 / 没有 reflog 时 git 退出码非零：当成空列表而不是报错
        if out.stderr.contains("does not have any commits")
            || out.stderr.contains("no reflogs")
            || out.stderr.trim().is_empty()
        {
            return Ok(Vec::new());
        }
        return Err(GitError::GitFailed {
            stderr: out.stderr,
        });
    }

    parse(&out.stdout)
}

fn parse(raw: &str) -> Result<Vec<ReflogEntry>, GitError> {
    let mut entries = Vec::new();
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(FIELD_SEP).collect();
        if parts.len() != 4 {
            return Err(GitError::ParseFailure {
                snippet: process::snippet(line),
            });
        }
        entries.push(ReflogEntry {
            hash: parts[0].to_string(),
            short_hash: parts[1].to_string(),
            selector: parts[2].to_string(),
            subject: parts[3].to_string(),
        });
    }
    Ok(entries)
}

/// 把 HEAD 硬重置到指定提交（reflog 浏览器里"回退到此"的动作）。
///
/// 这是破坏性操作：会丢弃工作区与索引里未提交的改动。调用方（命令层）必须把它包进
/// `write_guard::run` 并开启 `require_clean`，否则脏工作区会被无声抹掉。
pub fn reset_to(repo: &Path, sha: &str) -> Result<(), GitError> {
    process::run(Some(repo), &["reset", "--hard", sha])?
        .expect_success()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    fn git_in(dir: &Path, args: &[&str]) {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(out.success, "git {args:?} 失败：{}", out.stderr);
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        git_in(dir.path(), &["config", "user.name", "t"]);
        git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        dir
    }

    fn commit(dir: &Path, file: &str, content: &str, msg: &str) {
        fs::write(dir.join(file), content).expect("write");
        git_in(dir, &["add", file]);
        git_in(dir, &["commit", "-q", "-m", msg]);
    }

    #[test]
    fn lists_entries_newest_first_with_subject_and_selector() {
        let dir = repo();
        commit(dir.path(), "a.txt", "a\n", "feat: a");
        commit(dir.path(), "b.txt", "b\n", "feat: b");

        let entries = list(dir.path(), None, 50).expect("list");
        assert!(!entries.is_empty(), "至少要有初始提交那条");
        // 最新一条是 HEAD@{0}，主题是最后一次提交
        assert_eq!(entries[0].selector, "HEAD@{0}");
        assert!(entries[0].subject.contains("feat: b"));
        // 每条都有完整与缩写提交号
        assert_eq!(entries[0].hash.len(), 40);
        assert!(!entries[0].short_hash.is_empty());
    }

    #[test]
    fn an_empty_repo_has_no_reflog() {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);

        let entries = list(dir.path(), None, 10).expect("list");
        assert!(entries.is_empty(), "没有提交就没有 reflog");
    }

    #[test]
    fn reset_to_moves_head_and_records_a_reflog_entry() {
        let dir = repo();
        commit(dir.path(), "a.txt", "v1\n", "feat: v1");
        commit(dir.path(), "a.txt", "v2\n", "feat: v2");

        let before = list(dir.path(), None, 50).expect("list");
        let v1 = before.last().expect("最旧一条是 v1").hash.clone();

        reset_to(dir.path(), &v1).expect("reset");

        let head = process::run(Some(dir.path()), &["rev-parse", "HEAD"])
            .expect("rev-parse")
            .expect_success()
            .expect("rev-parse HEAD")
            .trim()
            .to_string();
        assert_eq!(head, v1, "reset 之后 HEAD 要落到 v1");

        // 一条新的 reflog 记录：reset 到原始 sha 时主题是 "reset: moving to <缩写sha>"
        let after = list(dir.path(), None, 50).expect("list");
        assert!(
            after[0].subject.starts_with("reset: moving to "),
            "实际主题：{}",
            after[0].subject
        );
    }
}
