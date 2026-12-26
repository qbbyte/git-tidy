use std::path::Path;

use crate::error::GitError;

use super::process;

const MAX_OUTPUT: usize = 2 * 1024 * 1024;

pub fn compare(
    repo: &Path,
    old: &str,
    new: &str,
    ignore_white_space: bool,
) -> Result<String, GitError> {
    let mut args = vec!["range-diff", "--no-color"];
    if ignore_white_space {
        args.push("--ignore-all-space");
    }
    args.push(old);
    args.push(new);
    let out = process::run(Some(repo), &args)?.expect_success()?;
    if out.len() > MAX_OUTPUT {
        return Err(GitError::InvalidArgument {
            detail: "对照输出超过 2MB，请缩小提交区间".into(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn git_in(repo: &Path, args: &[&str]) {
        process::run(Some(repo), args)
            .expect("spawn git")
            .expect_success()
            .expect("git ok");
    }

    fn write(repo: &Path, name: &str, body: &str) {
        std::fs::write(repo.join(name), body).expect("write file");
    }

    fn commit(repo: &Path, message: &str) {
        git_in(repo, &["add", "-A"]);
        git_in(repo, &["commit", "-q", "-m", message]);
    }

    #[test]
    fn compares_two_commit_series() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        git_in(repo, &["init", "-q", "-b", "main", "."]);
        git_in(repo, &["config", "user.name", "t"]);
        git_in(repo, &["config", "user.email", "t@e.com"]);
        write(repo, "a.txt", "base\n");
        commit(repo, "feat: base");
        git_in(repo, &["branch", "base"]);

        write(repo, "a.txt", "one\n");
        commit(repo, "feat: one");
        git_in(repo, &["branch", "old"]);
        git_in(repo, &["reset", "--hard", "-q", "base"]);
        write(repo, "a.txt", "ONE\n");
        commit(repo, "feat: ONE");
        git_in(repo, &["branch", "new"]);

        let out = compare(repo, "base..old", "base..new", false).expect("range-diff");
        assert!(out.contains("feat: one"), "{out}");
        assert!(out.contains("feat: ONE"), "{out}");
    }
}
