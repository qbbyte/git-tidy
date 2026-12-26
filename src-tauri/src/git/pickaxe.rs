use std::path::Path;

use serde::Serialize;

use super::{log, process};
use crate::error::GitError;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    #[serde(flatten)]
    pub commit: log::Commit,
    pub files: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickaxeResult {
    pub hits: Vec<Hit>,
    pub truncated: bool,
}

pub fn search(
    repo: &Path,
    pattern: &str,
    ignore_case: bool,
    fixed: bool,
    rev: Option<&str>,
    path_filter: Option<&str>,
    limit: usize,
) -> Result<PickaxeResult, GitError> {
    if rev.is_none() {
        let head = process::run(Some(repo), &["rev-parse", "--verify", "-q", "HEAD"])?;
        if !head.success {
            return Ok(PickaxeResult {
                hits: Vec::new(),
                truncated: false,
            });
        }
    }

    let format = format!("--format={}", log::FIELDS.join(log::FIELD_HEX));
    let take = (limit + 1).to_string();
    let pickaxe = if fixed {
        format!("-S{pattern}")
    } else {
        format!("-G{pattern}")
    };
    let revision = rev.unwrap_or("HEAD");
    let mut args = vec![
        "log",
        "-z",
        "--topo-order",
        "--decorate=full",
        "--name-only",
        &format,
        &pickaxe,
    ];
    if ignore_case {
        args.push("-i");
    }
    args.extend(["-n", &take, revision]);
    if let Some(filter) = path_filter {
        args.extend(["--", filter]);
    }

    let stdout = process::run(Some(repo), &args)?.expect_success()?;
    parse(&stdout, limit)
}

fn parse(raw: &str, limit: usize) -> Result<PickaxeResult, GitError> {
    let mut hits: Vec<Hit> = Vec::new();
    let mut current_files: Vec<String> = Vec::new();
    let mut first_file_of_commit = true;

    for token in raw.split('\0') {
        if token.is_empty() {
            continue;
        }
        match log::parse_commit(token) {
            Ok(commit) => {
                if hits.len() == limit {
                    return Ok(PickaxeResult {
                        hits,
                        truncated: true,
                    });
                }
                if !current_files.is_empty() {
                    if let Some(last) = hits.last_mut() {
                        last.files = std::mem::take(&mut current_files);
                    }
                }
                hits.push(Hit {
                    commit,
                    files: Vec::new(),
                });
                first_file_of_commit = true;
            }
            Err(_) => {
                if hits.is_empty() {
                    return Err(GitError::ParseFailure {
                        snippet: process::snippet(token),
                    });
                }
                let path = if first_file_of_commit {
                    first_file_of_commit = false;
                    token.strip_prefix('\n').unwrap_or(token)
                } else {
                    token
                };
                if !path.is_empty() {
                    current_files.push(path.to_string());
                }
            }
        }
    }

    if !current_files.is_empty() {
        if let Some(last) = hits.last_mut() {
            last.files = current_files;
        }
    }

    Ok(PickaxeResult {
        hits,
        truncated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(out.success, "git {args:?} failed: {}", out.stderr);
        out.stdout.trim().to_string()
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        git_in(dir.path(), &["config", "user.name", "t"]);
        git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        dir
    }

    fn write(dir: &Path, path: &str, content: &str) {
        fs::write(dir.join(path), content).expect("write");
        git_in(dir, &["add", path]);
    }

    fn commit(dir: &Path, msg: &str) {
        git_in(dir, &["commit", "-q", "-m", msg]);
    }

    #[test]
    fn finds_the_commit_that_introduced_a_string() {
        let dir = repo();
        write(dir.path(), "a.rs", "fn main() {}\n");
        commit(dir.path(), "feat: init");
        write(dir.path(), "a.rs", "fn main() {}\nlet magic = 42;\n");
        commit(dir.path(), "feat: add magic");
        write(dir.path(), "b.txt", "unrelated\n");
        commit(dir.path(), "chore: other");

        let res = search(dir.path(), "magic", false, true, None, None, 50).expect("search");
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].commit.subject, "feat: add magic");
        assert_eq!(res.hits[0].files, vec!["a.rs"]);
        assert!(!res.truncated);
    }

    #[test]
    fn finds_the_commit_that_removed_a_string() {
        let dir = repo();
        write(dir.path(), "a.rs", "old_token\n");
        commit(dir.path(), "feat: add");
        write(dir.path(), "a.rs", "new_token\n");
        commit(dir.path(), "fix: remove old");

        let res = search(dir.path(), "old_token", false, true, None, None, 50).expect("search");
        let subjects: Vec<&str> = res.hits.iter().map(|h| h.commit.subject.as_str()).collect();
        assert_eq!(subjects, vec!["fix: remove old", "feat: add"]);
    }

    #[test]
    fn ignore_case_applies_to_both_fixed_and_regex_modes() {
        let dir = repo();
        write(dir.path(), "a.rs", "alpha beta\n");
        commit(dir.path(), "feat: init");
        write(dir.path(), "a.rs", "ALPHA beta\n");
        commit(dir.path(), "fix: upper");

        let cs_fixed = search(dir.path(), "alpha", false, true, None, None, 50).expect("search");
        assert_eq!(
            cs_fixed.hits.len(),
            2,
            "大小写敏感时两次改动都改变了出现次数"
        );

        let ci_fixed = search(dir.path(), "alpha", true, true, None, None, 50).expect("search");
        assert_eq!(ci_fixed.hits.len(), 1, "-i 下 upper 的 alpha 出现次数未变");

        let ci_regex = search(dir.path(), "alpha", true, false, None, None, 50).expect("search");
        assert_eq!(ci_regex.hits.len(), 2);
    }

    #[test]
    fn rev_range_and_path_filter_limit_the_walk() {
        let dir = repo();
        write(dir.path(), "a.rs", "target\n");
        write(dir.path(), "b.txt", "target\n");
        commit(dir.path(), "feat: both");
        git_in(dir.path(), &["branch", "base"]);
        write(dir.path(), "a.rs", "target changed\n");
        write(dir.path(), "b.txt", "target changed\n");
        commit(dir.path(), "feat: second");

        let only_rs = search(
            dir.path(),
            "target changed",
            false,
            true,
            Some("HEAD"),
            Some("*.rs"),
            50,
        )
        .expect("search");
        assert_eq!(only_rs.hits.len(), 1);
        assert_eq!(only_rs.hits[0].files, vec!["a.rs"]);

        let range = search(
            dir.path(),
            "target changed",
            false,
            true,
            Some("base..HEAD"),
            None,
            50,
        )
        .expect("search");
        assert_eq!(range.hits.len(), 1, "base..HEAD 应只含 base 之后那条");

        let empty_range = search(
            dir.path(),
            "target changed",
            false,
            true,
            Some("HEAD..base"),
            None,
            50,
        )
        .expect("search");
        assert!(empty_range.hits.is_empty());
    }

    #[test]
    fn limit_marks_truncated() {
        let dir = repo();
        let mut content = String::new();
        for i in 0..3 {
            content.push_str(&format!("token_{i}\n"));
            write(dir.path(), "a.rs", &content);
            commit(dir.path(), &format!("feat: {i}"));
        }

        let res = search(dir.path(), "token_", false, true, None, None, 2).expect("search");
        assert_eq!(res.hits.len(), 2);
        assert!(res.truncated);
    }

    #[test]
    fn empty_repo_is_an_empty_result() {
        let dir = repo();
        let res = search(dir.path(), "anything", false, true, None, None, 50).expect("search");
        assert!(res.hits.is_empty());
        assert!(!res.truncated);
    }
}
