use std::path::{Path, PathBuf};

use serde::Serialize;

use super::process;
use crate::error::GitError;

/// 一个工作树条目：`git worktree list --porcelain` 的解析结果 + 只读探测。
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeEntry {
    /// 工作树根目录（git 输出原样；Windows 下是正斜杠）
    pub path: String,
    /// HEAD 提交号；bare 仓库或空仓库为 None
    pub head: Option<String>,
    /// 检出的本地分支短名；游离 HEAD 时为 None
    pub branch: Option<String>,
    /// 游离 HEAD
    pub detached: bool,
    /// 裸仓库条目
    pub bare: bool,
    /// 锁定原因（`Some("")` 表示已锁但没写原因）
    pub locked: Option<String>,
    /// 可清理原因（目录缺失等）
    pub prunable: Option<String>,
    /// 是否是当前打开仓库所处的工作树
    pub is_current: bool,
    /// 是否是 `git worktree list` 的第一项（主工作树，git 不允许 remove）
    pub is_main: bool,
    /// 工作区改动数；目录缺失 / 裸仓库读不到时为 None
    pub dirty: Option<u32>,
}

/// 新建工作树的三种方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddMode {
    /// 新建分支并检出到新工作树（`worktree add -b`）
    NewBranch,
    /// 检出已有的本地分支（`worktree add <path> <branch>`）
    ExistingBranch,
    /// 游离 HEAD（`worktree add --detach`）
    Detached,
}

impl AddMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "new_branch" => Some(Self::NewBranch),
            "existing_branch" => Some(Self::ExistingBranch),
            "detached" => Some(Self::Detached),
            _ => None,
        }
    }
}

/// 把路径归一成可比较的形态：正斜杠、去尾斜杠；Windows 下再转小写。
/// 只用于比较，不用于回传——回传一律用 git 自己输出的路径。
///
/// 先做一次真实路径解析（已存在的部分）：Windows 的 8.3 短路径、macOS 的
/// `/var -> /private/var` 都会让 git 输出的路径与用户传进来的写法不同，
/// 只做字符串归一化会把同一个目录判成两个。
fn norm_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    let resolved = resolve_existing_prefix(Path::new(trimmed));
    let text = resolved.to_string_lossy();
    // canonicalize 在 Windows 上带 `\\?\` 前缀，去掉后与 git 输出同一形态
    let text = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!("//{rest}")
    } else {
        text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
    };
    let normalized = text.replace('\\', "/");
    if cfg!(windows) {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

/// 对路径中「存在的最长前缀」做 canonicalize，再把不存在的剩余段原样拼回去。
/// 目录已被删掉的失效工作树条目同样要能和用户给的路径对上。
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut suffix: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(cur) {
            let mut out = real;
            for part in suffix.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                suffix.push(name);
                cur = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn invalid(detail: impl Into<String>) -> GitError {
    GitError::InvalidArgument {
        detail: detail.into(),
    }
}

/// 解析 `git worktree list --porcelain`（`-z` 用 NUL 分隔、普通模式用换行）。
/// 两种模式的结构完全一样：字段流 + 空记录分隔，所以共用一份解析。
fn parse_porcelain(raw: &str, sep: char) -> Vec<RawEntry> {
    let mut out: Vec<RawEntry> = Vec::new();
    let mut cur = RawEntry::default();
    let flush = |cur: &mut RawEntry, out: &mut Vec<RawEntry>| {
        if let Some(path) = cur.path.take() {
            out.push(RawEntry {
                path: Some(path),
                ..std::mem::take(cur)
            });
        } else {
            *cur = RawEntry::default();
        }
    };
    for token in raw.split(sep) {
        let token = token.trim_end_matches('\r');
        if token.is_empty() {
            flush(&mut cur, &mut out);
            continue;
        }
        if let Some(rest) = token.strip_prefix("worktree ") {
            // 上一块没遇到空行（正常不会发生）：先把它收掉再开新块
            if cur.path.is_some() {
                flush(&mut cur, &mut out);
            }
            cur.path = Some(rest.to_string());
        } else if let Some(rest) = token.strip_prefix("HEAD ") {
            cur.head = Some(rest.trim().to_string());
        } else if let Some(rest) = token.strip_prefix("branch ") {
            cur.branch = Some(rest.strip_prefix("refs/heads/").unwrap_or(rest).to_string());
        } else if token == "detached" {
            cur.detached = true;
        } else if token == "bare" {
            cur.bare = true;
        } else if let Some(rest) = token.strip_prefix("locked") {
            cur.locked = Some(rest.trim().to_string());
        } else if let Some(rest) = token.strip_prefix("prunable") {
            cur.prunable = Some(rest.trim().to_string());
        }
    }
    flush(&mut cur, &mut out);
    out
}

#[derive(Default)]
struct RawEntry {
    path: Option<String>,
    head: Option<String>,
    branch: Option<String>,
    detached: bool,
    bare: bool,
    locked: Option<String>,
    prunable: Option<String>,
}

/// 读工作树列表。
///
/// 用 `git worktree list --porcelain -z`（git 2.36+）；老版本不认 `-z` 时退回
/// 普通 `--porcelain` 解析。第一条是主工作树（git 不允许对它执行 remove）。
pub fn list(repo: &Path) -> Result<Vec<WorktreeEntry>, GitError> {
    let z = process::run(Some(repo), &["worktree", "list", "--porcelain", "-z"])?;
    let (raw, sep) = if z.success {
        (z.stdout, '\0')
    } else {
        let plain = process::run(Some(repo), &["worktree", "list", "--porcelain"])?;
        if !plain.success {
            return Err(GitError::GitFailed {
                stderr: plain.stderr,
            });
        }
        (plain.stdout, '\n')
    };

    let repo_norm = norm_path(&repo.to_string_lossy());
    let mut entries = Vec::new();
    for (index, item) in parse_porcelain(&raw, sep).into_iter().enumerate() {
        let path = item.path.unwrap_or_default();
        let head = item
            .head
            .filter(|sha| !sha.is_empty() && !sha.chars().all(|c| c == '0'));
        let dirty = if item.bare || item.prunable.is_some() {
            None
        } else {
            dirty_count(Path::new(&path))
        };
        entries.push(WorktreeEntry {
            is_current: norm_path(&path) == repo_norm,
            is_main: index == 0,
            path,
            head,
            branch: item.branch,
            detached: item.detached,
            bare: item.bare,
            locked: item.locked,
            prunable: item.prunable,
            dirty,
        });
    }
    Ok(entries)
}

/// 工作区改动数（含未跟踪文件）。目录缺失或读取失败返回 None，不把列表拖崩。
fn dirty_count(worktree: &Path) -> Option<u32> {
    if !worktree.is_dir() {
        return None;
    }
    let out = process::run(Some(worktree), &["status", "--porcelain"]).ok()?;
    if !out.success {
        return None;
    }
    let count = out
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    u32::try_from(count).ok()
}

/// 校验并归一用户填的目标目录：必须是绝对路径，且不能指向已有文件或非空目录。
fn validate_target(repo: &Path, path: &str) -> Result<PathBuf, GitError> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return Err(invalid("工作树目录不能为空，且不超过 4096 个字符"));
    }
    if trimmed.contains('\0') {
        return Err(invalid("工作树目录包含非法字符"));
    }
    let target = PathBuf::from(trimmed);
    if !target.is_absolute() {
        return Err(invalid("工作树目录必须是绝对路径"));
    }
    if norm_path(trimmed) == norm_path(&repo.to_string_lossy()) {
        return Err(invalid("目标目录就是当前仓库，不能再建一个工作树"));
    }
    if target.exists() {
        if !target.is_dir() {
            return Err(invalid("目标路径已存在且不是目录"));
        }
        let non_empty = std::fs::read_dir(&target)
            .map_err(|err| invalid(format!("读不了目标目录：{err}")))?
            .next()
            .is_some();
        if non_empty {
            return Err(invalid(
                "目标目录已存在且非空；git 只能把工作树建到空目录或尚不存在的路径",
            ));
        }
    }
    Ok(target)
}

fn check_branch_name(repo: &Path, branch: &str) -> Result<(), GitError> {
    if branch.is_empty() {
        return Err(invalid("分支名不能为空"));
    }
    if branch.starts_with('-') {
        return Err(invalid("分支名不能以 - 开头"));
    }
    let full = format!("refs/heads/{branch}");
    let out = process::run(Some(repo), &["check-ref-format", &full])?;
    if !out.success {
        return Err(invalid(format!("分支名不合法：{branch}")));
    }
    Ok(())
}

fn verify_commit(repo: &Path, rev: &str, label: &str) -> Result<(), GitError> {
    let rev = rev.trim();
    if rev.is_empty() {
        return Err(invalid(format!("{label}不能为空")));
    }
    if rev.starts_with('-') {
        return Err(invalid(format!("{label}不能以 - 开头")));
    }
    let spec = format!("{rev}^{{commit}}");
    let out = process::run(Some(repo), &["rev-parse", "--verify", "-q", &spec])?;
    if !out.success {
        return Err(invalid(format!("{label}不存在或不是提交：{rev}")));
    }
    Ok(())
}

fn git_failed(out: &process::GitOutput) -> GitError {
    GitError::GitFailed {
        stderr: out.stderr.clone(),
    }
}

/// 新建工作树。
///
/// 不走 `write_guard`：那套六步是为「移动当前 HEAD 的改写类操作」设计的，失败与撤销
/// 都要 `reset --hard` 当前工作区；而 `worktree add` 只新增目录和（可选）分支引用，
/// 不碰当前工作区，套进去反而会在撤销时抹掉主工作区的改动。这里靠参数校验 +
/// git 自身的拒绝（目录非空、分支已被检出等）兜底。
pub fn add(
    repo: &Path,
    mode: AddMode,
    path: &str,
    branch: Option<&str>,
    start_point: Option<&str>,
) -> Result<(), GitError> {
    let target = validate_target(repo, path)?;
    let target_str = target.to_string_lossy().into_owned();
    let branch = branch.map(str::trim).filter(|s| !s.is_empty());
    let start = start_point.map(str::trim).filter(|s| !s.is_empty());

    let out = match mode {
        AddMode::NewBranch => {
            let name = branch.ok_or_else(|| invalid("新建分支需要填写分支名"))?;
            check_branch_name(repo, name)?;
            let mut args: Vec<&str> = vec!["worktree", "add", "-b", name, &target_str];
            if let Some(start) = start {
                verify_commit(repo, start, "起始点")?;
                args.push(start);
            }
            process::run(Some(repo), &args)?
        }
        AddMode::ExistingBranch => {
            let name = branch.ok_or_else(|| invalid("请选择要检出的本地分支"))?;
            if name.starts_with('-') {
                return Err(invalid("分支名不合法"));
            }
            let full = format!("refs/heads/{name}");
            let exists = process::run(Some(repo), &["show-ref", "--verify", "-q", &full])?;
            if !exists.success {
                return Err(invalid(format!("本地分支不存在：{name}")));
            }
            process::run(Some(repo), &["worktree", "add", &target_str, name])?
        }
        AddMode::Detached => {
            let start = start.unwrap_or("HEAD");
            verify_commit(repo, start, "起始点")?;
            process::run(
                Some(repo),
                &["worktree", "add", "--detach", &target_str, start],
            )?
        }
    };
    if !out.success {
        return Err(git_failed(&out));
    }
    Ok(())
}

/// 移除一个关联工作树。
///
/// 只允许移除本仓库列表里的非主、非当前工作树；锁定/目录已缺失的条目拒掉并说明
/// 该走哪条路（解锁 / 清理失效记录）。默认不加 `--force`：脏工作树先报 `NotClean`，
/// 由界面确认后再强制。目录删除无法用还原点找回，所以这里不做自动回滚那套假动作。
pub fn remove(repo: &Path, path: &str, force: bool) -> Result<(), GitError> {
    let wanted = path.trim();
    if wanted.is_empty() {
        return Err(invalid("工作树路径不能为空"));
    }
    let entries = list(repo)?;
    let target = entries
        .iter()
        .find(|entry| norm_path(&entry.path) == norm_path(wanted))
        .ok_or_else(|| invalid("这个目录不在本仓库的工作树列表里，可能已被移除"))?;
    if target.is_main {
        return Err(invalid("主工作树不能移除"));
    }
    if target.is_current {
        return Err(invalid("这是当前打开的工作树，请先打开其它仓库再移除"));
    }
    if let Some(reason) = target.locked.as_deref() {
        return Err(invalid(if reason.is_empty() {
            "工作树已锁定，先执行 git worktree unlock 解锁才能移除".to_string()
        } else {
            format!("工作树已锁定（{reason}），先解锁才能移除")
        }));
    }
    if let Some(reason) = target.prunable.as_deref() {
        return Err(invalid(if reason.is_empty() {
            "工作树目录已缺失，请用「清理失效记录」移除登记".to_string()
        } else {
            format!("工作树目录已缺失（{reason}），请用「清理失效记录」移除登记")
        }));
    }

    let mut args: Vec<&str> = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&target.path);
    let out = process::run(Some(repo), &args)?;
    if !out.success {
        if !force && out.stderr.contains("modified or untracked files") {
            return Err(GitError::NotClean {
                detail: "工作树里还有未提交改动或未跟踪文件；确认一并删除请用强制移除".into(),
            });
        }
        return Err(git_failed(&out));
    }
    Ok(())
}

/// 清理 `.git/worktrees` 里目录已缺失的失效登记（`git worktree prune`）。
/// 只动管理元数据，不删除任何现存文件。
pub fn prune(repo: &Path) -> Result<(), GitError> {
    let out = process::run(Some(repo), &["worktree", "prune"])?;
    if !out.success {
        return Err(git_failed(&out));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_in(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        git_in(root, &["init", "-q", "-b", "main", "."]);
        git_in(root, &["config", "user.name", "t"]);
        git_in(root, &["config", "user.email", "t@example.com"]);
        git_in(root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("a.txt"), "1\n").expect("write");
        git_in(root, &["add", "-A"]);
        git_in(root, &["commit", "-q", "-m", "chore: 基线"]);
        dir
    }

    #[test]
    fn norm_path_resolves_real_path_of_existing_prefix() {
        // 模拟 CI 上的 8.3 短路径 / macOS 的 /var 符号链接：
        // 目录已不存在的子路径也要能和真实路径拼出来的写法对上
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("gone").join("leaf");
        let real = std::fs::canonicalize(dir.path()).expect("canonicalize");
        let expected = real.join("gone").join("leaf");
        assert_eq!(
            norm_path(&missing.to_string_lossy()),
            norm_path(&expected.to_string_lossy())
        );
    }

    #[test]
    fn list_reports_main_and_linked_worktrees() {
        let dir = repo();
        let root = dir.path();
        let target = root.parent().expect("parent").join(format!(
            "{}-wt-feat",
            root.file_name().unwrap().to_string_lossy()
        ));
        let target_str = target.to_string_lossy().into_owned();
        add(root, AddMode::NewBranch, &target_str, Some("feat"), None).expect("add");

        // 在关联工作树里改一个文件：dirty 应该只算在那一条上
        std::fs::write(target.join("a.txt"), "2\n").expect("dirty");

        let entries = list(root).expect("list");
        assert_eq!(entries.len(), 2);
        let main = &entries[0];
        assert!(main.is_main && main.is_current);
        assert_eq!(main.branch.as_deref(), Some("main"));
        assert_eq!(main.dirty, Some(0));
        let linked = &entries[1];
        assert!(!linked.is_main && !linked.is_current);
        assert_eq!(linked.branch.as_deref(), Some("feat"));
        assert_eq!(linked.dirty, Some(1));
        assert!(linked.head.is_some());
        assert_eq!(main.head, linked.head);

        std::fs::remove_dir_all(&target).expect("cleanup");
    }

    #[test]
    fn add_supports_existing_branch_and_detached() {
        let dir = repo();
        let root = dir.path();
        let base = root.parent().expect("parent");
        let existing = base.join(format!(
            "{}-wt-existing",
            root.file_name().unwrap().to_string_lossy()
        ));
        let detached = base.join(format!(
            "{}-wt-detached",
            root.file_name().unwrap().to_string_lossy()
        ));
        git_in(root, &["branch", "release"]);
        add(
            root,
            AddMode::ExistingBranch,
            &existing.to_string_lossy(),
            Some("release"),
            None,
        )
        .expect("existing branch");
        add(
            root,
            AddMode::Detached,
            &detached.to_string_lossy(),
            None,
            Some("HEAD"),
        )
        .expect("detached");

        let entries = list(root).expect("list");
        let rel = entries
            .iter()
            .find(|e| e.branch.as_deref() == Some("release"))
            .expect("release entry");
        assert!(!rel.detached);
        let det = entries
            .iter()
            .find(|e| norm_path(&e.path) == norm_path(&detached.to_string_lossy()))
            .expect("detached entry");
        assert!(det.detached);
        assert_eq!(det.branch, None);

        std::fs::remove_dir_all(&existing).expect("cleanup");
        std::fs::remove_dir_all(&detached).expect("cleanup");
    }

    #[test]
    fn add_rejects_bad_inputs_before_touching_disk() {
        let dir = repo();
        let root = dir.path();
        let base = root.parent().expect("parent");
        let unique = root.file_name().unwrap().to_string_lossy().into_owned();

        // 相对路径
        assert!(matches!(
            add(root, AddMode::NewBranch, "relative/wt", Some("x"), None),
            Err(GitError::InvalidArgument { .. })
        ));
        // 目标就是当前仓库
        assert!(matches!(
            add(
                root,
                AddMode::NewBranch,
                &root.to_string_lossy(),
                Some("x"),
                None
            ),
            Err(GitError::InvalidArgument { .. })
        ));
        // 非空目录
        let non_empty = base.join(format!("{unique}-nonempty"));
        std::fs::create_dir_all(&non_empty).expect("mkdir");
        std::fs::write(non_empty.join("f"), "x").expect("write");
        assert!(matches!(
            add(
                root,
                AddMode::NewBranch,
                &non_empty.to_string_lossy(),
                Some("x"),
                None
            ),
            Err(GitError::InvalidArgument { .. })
        ));
        std::fs::remove_dir_all(&non_empty).expect("cleanup");
        // 非法分支名
        let fresh = base.join(format!("{unique}-wt-bad"));
        assert!(matches!(
            add(
                root,
                AddMode::NewBranch,
                &fresh.to_string_lossy(),
                Some("bad..name"),
                None
            ),
            Err(GitError::InvalidArgument { .. })
        ));
        // 不存在的起始点
        assert!(matches!(
            add(
                root,
                AddMode::NewBranch,
                &fresh.to_string_lossy(),
                Some("ok-name"),
                Some("no-such-rev")
            ),
            Err(GitError::InvalidArgument { .. })
        ));
        assert!(!fresh.exists());
        // 不存在的本地分支
        assert!(matches!(
            add(
                root,
                AddMode::ExistingBranch,
                &fresh.to_string_lossy(),
                Some("ghost"),
                None
            ),
            Err(GitError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn remove_guards_main_current_and_unknown_paths() {
        let dir = repo();
        let root = dir.path();
        let entries = list(root).expect("list");
        let main = &entries[0];
        assert!(matches!(
            remove(root, &main.path, false),
            Err(GitError::InvalidArgument { .. })
        ));
        assert!(matches!(
            remove(root, "/definitely/not/a/worktree", false),
            Err(GitError::InvalidArgument { .. })
        ));

        let base = root.parent().expect("parent");
        let linked = base.join(format!(
            "{}-wt-del",
            root.file_name().unwrap().to_string_lossy()
        ));
        add(
            root,
            AddMode::NewBranch,
            &linked.to_string_lossy(),
            Some("del-me"),
            None,
        )
        .expect("add");
        // 把这个关联工作树当成「当前仓库」来调用 remove：必须拒绝
        assert!(matches!(
            remove(&linked, &linked.to_string_lossy(), false),
            Err(GitError::InvalidArgument { .. })
        ));
        // 从主仓库移除：正常删除目录，分支保留
        remove(root, &linked.to_string_lossy(), false).expect("remove");
        assert!(!linked.exists());
        let after = list(root).expect("list");
        assert_eq!(after.len(), 1);
        // 分支还在
        let branches = Command::new("git")
            .current_dir(root)
            .args(["branch", "--list", "del-me"])
            .output()
            .expect("spawn git");
        assert!(String::from_utf8_lossy(&branches.stdout).contains("del-me"));
    }

    #[test]
    fn remove_refuses_dirty_tree_without_force_and_accepts_force() {
        let dir = repo();
        let root = dir.path();
        let linked = root.parent().expect("parent").join(format!(
            "{}-wt-dirty",
            root.file_name().unwrap().to_string_lossy()
        ));
        add(
            root,
            AddMode::NewBranch,
            &linked.to_string_lossy(),
            Some("dirty"),
            None,
        )
        .expect("add");
        std::fs::write(linked.join("a.txt"), "changed\n").expect("dirty");

        let err = remove(root, &linked.to_string_lossy(), false).expect_err("must refuse");
        assert!(matches!(err, GitError::NotClean { .. }), "err = {err:?}");
        assert!(linked.exists());

        remove(root, &linked.to_string_lossy(), true).expect("force remove");
        assert!(!linked.exists());
    }

    #[test]
    fn prune_drops_entries_whose_directory_is_gone() {
        let dir = repo();
        let root = dir.path();
        let linked = root.parent().expect("parent").join(format!(
            "{}-wt-prune",
            root.file_name().unwrap().to_string_lossy()
        ));
        add(
            root,
            AddMode::NewBranch,
            &linked.to_string_lossy(),
            Some("gone"),
            None,
        )
        .expect("add");
        std::fs::remove_dir_all(&linked).expect("delete dir");

        let entries = list(root).expect("list");
        let stale = entries
            .iter()
            .find(|e| norm_path(&e.path) == norm_path(&linked.to_string_lossy()))
            .expect("stale entry");
        assert!(stale.prunable.is_some());
        assert_eq!(stale.dirty, None);
        // 失效条目不能直接 remove，必须走 prune
        assert!(matches!(
            remove(root, &linked.to_string_lossy(), false),
            Err(GitError::InvalidArgument { .. })
        ));

        prune(root).expect("prune");
        let after = list(root).expect("list");
        assert_eq!(after.len(), 1);
    }
}
