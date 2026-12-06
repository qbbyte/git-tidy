use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use super::process;
use crate::error::GitError;

/// 子模块在父仓库里的状态（由 `git submodule status` 的前导字符推导）。
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SubmoduleState {
    /// 已初始化，且检出的提交与父仓库索引记录一致
    Initialized,
    /// 已初始化，但子模块里检出的提交与父仓库记录的不一致（有本地改动或切换过）
    Modified,
    /// 未初始化（还没有把代码拉下来）
    Uninitialized,
    /// 合并冲突中
    Conflict,
}

/// 一个子模块：声明信息（来自 .gitmodules）叠加上实际状态（来自 `git submodule status`）。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmoduleEntry {
    /// 子模块名（.gitmodules 里的 key，通常等于 path）
    pub name: String,
    /// 父仓库里的相对路径
    pub path: String,
    /// 远端地址（来自 .gitmodules 的 url，可能为空）
    pub url: Option<String>,
    /// 跟踪的分支（来自 .gitmodules 的 branch，可能为空）
    pub branch: Option<String>,
    /// 实际状态
    pub state: SubmoduleState,
    /// 当前检出的提交号（`git submodule status` 给出的 40 位 SHA；未初始化时为空）
    pub current_commit: Option<String>,
    /// `git submodule status` 括号内的人类可读描述（如 `v1.2.3-5-g...` 或分支名）
    pub describe: Option<String>,
}

/// 写操作：对子模块执行 init / update / sync / deinit。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmoduleAction {
    Init,
    Update,
    Sync,
    Deinit,
}

impl SubmoduleAction {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "init" => Some(Self::Init),
            "update" => Some(Self::Update),
            "sync" => Some(Self::Sync),
            "deinit" => Some(Self::Deinit),
            _ => None,
        }
    }

    /// 映射成 `git submodule …` 的参数。`--force` 用于 init/update：
    /// 与 LazyGit 一致，总是把子模块硬检出到父仓库记录的提交，绕开"子模块有本地改动"导致的无谓失败。
    pub fn as_args(self) -> &'static [&'static str] {
        match self {
            Self::Init => &["update", "--init", "--force"],
            Self::Update => &["update", "--force"],
            Self::Sync => &["sync"],
            Self::Deinit => &["deinit", "-f"],
        }
    }
}

/// 读取父仓库里所有子模块：声明（.gitmodules）叠加上实际状态（`git submodule status`）。
///
/// 没有 .gitmodules（这个仓库没有子模块）安全返回空列表；`git submodule status`
/// 在没有子模块配置时本就是空输出。
pub fn list(repo: &Path) -> Result<Vec<SubmoduleEntry>, GitError> {
    let declared = read_gitmodules(repo)?;
    let status_map = read_status(repo)?;

    let mut entries: Vec<SubmoduleEntry> = declared
        .into_iter()
        .map(|d| {
            let info = status_map.get(&d.path);
            SubmoduleEntry {
                name: d.name,
                path: d.path.clone(),
                url: d.url,
                branch: d.branch,
                state: info
                    .map(|i| i.state)
                    .unwrap_or(SubmoduleState::Uninitialized),
                current_commit: info.and_then(|i| i.commit.clone()),
                describe: info.and_then(|i| i.describe.clone()),
            }
        })
        .collect();

    // status 里有、但 .gitmodules 没有的（理论上不发生，但稳妥起见补上）
    for (path, info) in status_map {
        if !entries.iter().any(|e| e.path == path) {
            entries.push(SubmoduleEntry {
                name: path.clone(),
                path,
                url: None,
                branch: None,
                state: info.state,
                current_commit: info.commit,
                describe: info.describe,
            });
        }
    }

    Ok(entries)
}

/// 对子模块执行一个写操作。path 可选：不传作用于全部子模块，传了只作用于那个路径。
///
/// path 做了基本清洗：不允许空串或含 `..` 的写法逃出仓库根（git 按相对仓库根解析，
/// 这里只拦明显越界的输入，真正的路径校验交给 git 本身）。
pub fn run_action(
    repo: &Path,
    action: SubmoduleAction,
    path: Option<&str>,
) -> Result<(), GitError> {
    if let Some(p) = path {
        if p.trim().is_empty() {
            return Err(GitError::InvalidArgument {
                detail: "子模块路径不能为空".into(),
            });
        }
        if p.contains("..") {
            return Err(GitError::InvalidArgument {
                detail: "子模块路径不能包含 ..".into(),
            });
        }
    }

    let mut args: Vec<String> = vec!["submodule".into()];
    args.extend(action.as_args().iter().map(|s| s.to_string()));
    if let Some(p) = path {
        args.push("--".into());
        args.push(p.to_string());
    }

    process::run(Some(repo), &process::strs(&args))?
        .expect_success()
        .map(drop)
}

/// .gitmodules 里声明的子模块（name / path / url / branch）。
struct Declared {
    name: String,
    path: String,
    url: Option<String>,
    branch: Option<String>,
}

fn read_gitmodules(repo: &Path) -> Result<Vec<Declared>, GitError> {
    let out = process::run(Some(repo), &["config", "-f", ".gitmodules", "-l"])?;
    if !out.success {
        // 没有 .gitmodules：这个仓库没有子模块
        return Ok(Vec::new());
    }

    let mut names: HashMap<String, Declared> = HashMap::new();
    for line in out.stdout.lines() {
        // 形如 submodule.<name>.<key>=<value>
        let Some((left, value)) = line.split_once('=') else {
            continue;
        };
        let Some(rest) = left.strip_prefix("submodule.") else {
            continue;
        };
        // key 是左半边最后一个 '.' 之后的部分；value 已在 '=' 之后单独取出，
        // 所以这里 rfind('.') 不会误伤 url 里的点号
        let Some(dot) = rest.rfind('.') else {
            continue;
        };
        let name = &rest[..dot];
        let key = &rest[dot + 1..];
        let entry = names.entry(name.to_string()).or_insert_with(|| Declared {
            name: name.to_string(),
            path: String::new(),
            url: None,
            branch: None,
        });
        match key {
            "path" => entry.path = value.to_string(),
            "url" => entry.url = Some(value.to_string()),
            "branch" => entry.branch = Some(value.to_string()),
            _ => {}
        }
    }
    Ok(names.into_values().collect())
}

/// `git submodule status` 的解析结果（按 path 建索引）。
struct StatusInfo {
    state: SubmoduleState,
    commit: Option<String>,
    describe: Option<String>,
}

fn read_status(repo: &Path) -> Result<HashMap<String, StatusInfo>, GitError> {
    let out = process::run(Some(repo), &["submodule", "status"])?;
    if !out.success {
        return Ok(HashMap::new());
    }

    let mut map = HashMap::new();
    for line in out.stdout.lines() {
        if line.is_empty() {
            continue;
        }
        let bytes = line.as_bytes();
        // 前导字符是状态符（空格 / + / - / U）
        let flag = bytes[0] as char;
        let body = &line[1..];
        let state = match flag {
            ' ' => SubmoduleState::Initialized,
            '+' => SubmoduleState::Modified,
            '-' => SubmoduleState::Uninitialized,
            'U' => SubmoduleState::Conflict,
            _ => SubmoduleState::Uninitialized,
        };

        // body = "<sha> <path> (<describe>)"
        let Some(space) = body.find(' ') else {
            continue;
        };
        let sha = &body[..space];
        let rest = &body[space + 1..];
        let (path, describe) = if let Some(open) = rest.rfind(" (") {
            (
                &rest[..open],
                Some(rest[open + 2..rest.len() - 1].to_string()),
            )
        } else {
            (rest, None)
        };
        map.insert(
            path.to_string(),
            StatusInfo {
                state,
                commit: Some(sha.to_string()),
                describe,
            },
        );
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    fn git_in(dir: &Path, args: &[&str]) {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(out.success, "git {args:?} 失败：{}", out.stderr);
    }

    /// 造一个本地"远端"仓库，作为子模块的源（避免网络）。
    fn make_remote() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        git_in(dir.path(), &["config", "user.name", "t"]);
        git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        fs::write(dir.path().join("lib.txt"), "lib v1\n").expect("write");
        git_in(dir.path(), &["add", "lib.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "feat: lib v1"]);
        dir
    }

    /// 临时把 `protocol.file.allow` 开成 always，让 git 允许用本地目录做子模块源。
    ///
    /// 真实仓库的子模块来自 https/ssh，不受此限制；这里只是为了让测试能在本地临时目录间克隆。
    /// 通过 `GIT_CONFIG_GLOBAL` 注入一个只含这条配置的临时文件，覆盖进程级的全局配置，
    /// 不碰用户真实 git 配置；guard 析构时清掉环境变量，不影响同进程里的其它测试模块。
    struct FileTransport {
        _dir: tempfile::TempDir,
    }
    impl FileTransport {
        fn enable() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let cfg = dir.path().join("gitconfig");
            process::run(
                None,
                &[
                    "config",
                    "--file",
                    cfg.to_str().expect("path"),
                    "protocol.file.allow",
                    "always",
                ],
            )
            .expect("写入测试用 gitconfig")
            .expect_success()
            .expect("写入测试用 gitconfig");
            std::env::set_var("GIT_CONFIG_GLOBAL", cfg.to_str().expect("path"));
            Self { _dir: dir }
        }
    }
    impl Drop for FileTransport {
        fn drop(&mut self) {
            std::env::remove_var("GIT_CONFIG_GLOBAL");
        }
    }

    /// 父仓库：先有一个根提交，再 add 一个子模块并提交。
    fn parent_repo() -> (FileTransport, tempfile::TempDir, tempfile::TempDir) {
        let _allow = FileTransport::enable();
        let remote = make_remote();
        let parent = tempfile::tempdir().expect("tempdir");
        git_in(parent.path(), &["init", "-q", "-b", "main", "."]);
        git_in(parent.path(), &["config", "user.name", "t"]);
        git_in(parent.path(), &["config", "user.email", "t@example.com"]);
        git_in(parent.path(), &["config", "core.autocrlf", "false"]);
        // 测试用本地目录做"远端"子模块源。新版 git 默认禁止 file:// 传输协议，
        // 真实仓库的子模块来自 https/ssh 不受影响，这里只是让测试能克隆本地临时目录。
        git_in(parent.path(), &["config", "protocol.file.allow", "always"]);
        fs::write(parent.path().join("root.txt"), "root\n").expect("write");
        git_in(parent.path(), &["add", "root.txt"]);
        git_in(parent.path(), &["commit", "-q", "-m", "feat: root"]);

        let url = remote.path().to_str().expect("path").replace('\\', "/");
        git_in(parent.path(), &["submodule", "add", &url, "libs/foo"]);
        git_in(
            parent.path(),
            &["commit", "-q", "-m", "feat: add submodule"],
        );
        (_allow, parent, remote)
    }

    #[test]
    fn lists_declared_submodule_with_initialized_state() {
        let (_allow, parent, _remote) = parent_repo();

        let entries = list(parent.path()).expect("list");
        assert_eq!(entries.len(), 1, "应该正好有一个子模块");
        let e = &entries[0];
        assert_eq!(e.name, "libs/foo");
        assert_eq!(e.path, "libs/foo");
        assert!(e.url.is_some(), "url 应来自 .gitmodules");
        assert_eq!(e.state, SubmoduleState::Initialized);
        let commit = e.current_commit.as_ref().expect("应有当前提交");
        assert_eq!(commit.len(), 40, "git submodule status 应输出 40 位 SHA");
    }

    #[test]
    fn deinit_then_init_round_trips_state() {
        let (_allow, parent, _remote) = parent_repo();

        run_action(parent.path(), SubmoduleAction::Deinit, Some("libs/foo")).expect("deinit");

        let deinit = list(parent.path()).expect("list");
        assert_eq!(
            deinit[0].state,
            SubmoduleState::Uninitialized,
            "deinit 后应为未初始化"
        );

        run_action(parent.path(), SubmoduleAction::Init, Some("libs/foo")).expect("init");

        let reinit = list(parent.path()).expect("list");
        assert_eq!(
            reinit[0].state,
            SubmoduleState::Initialized,
            "init 后应重新检出为已初始化"
        );
    }

    #[test]
    fn sync_is_safe_and_keeps_submodule_count() {
        let (_allow, parent, _remote) = parent_repo();
        run_action(parent.path(), SubmoduleAction::Sync, Some("libs/foo")).expect("sync");
        let entries = list(parent.path()).expect("list");
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn parse_rejects_unknown_action_and_traversal_path() {
        // 未知 action 在命令层被拒，这里直接验证纯函数层的拒绝
        let (_allow, parent, _remote) = parent_repo();
        let bad = run_action(parent.path(), SubmoduleAction::Update, Some("../escape"))
            .expect_err("含 .. 的路径必须被拒");
        assert!(matches!(bad, GitError::InvalidArgument { .. }), "{bad:?}");
    }

    #[test]
    fn action_parse_round_trips_known_variants() {
        assert_eq!(SubmoduleAction::parse("init"), Some(SubmoduleAction::Init));
        assert_eq!(
            SubmoduleAction::parse("update"),
            Some(SubmoduleAction::Update)
        );
        assert_eq!(SubmoduleAction::parse("sync"), Some(SubmoduleAction::Sync));
        assert_eq!(
            SubmoduleAction::parse("deinit"),
            Some(SubmoduleAction::Deinit)
        );
        assert_eq!(SubmoduleAction::parse("bogus"), None);
    }

    #[test]
    fn empty_repo_has_no_submodules() {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        let entries = list(dir.path()).expect("list");
        assert!(entries.is_empty(), "没有 .gitmodules 就应该是空列表");
    }
}
