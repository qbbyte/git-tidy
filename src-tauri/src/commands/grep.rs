use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::grep::{self, GrepResult, GrepScope};
use crate::store::db::{query, Db};
use crate::store::repos;

/// 在仓库里搜代码内容，返回按文件分组的结果（§补充：对齐 LazyGit 的 grep 面板）。
///
/// 只接受注册仓库的 id（§7.1）。纯读操作，不经过 write_guard：它不改任何仓库状态。
/// 参数在命令层先校验，空 pattern / 未知 scope / 缺 rev 都直接拒，不会落到 git 那边。
///
/// 参数是扁平的，因为 IPC 那边就是这么传的：前端一次 `invoke` 交一个普通对象，
/// 收成一个结构体会连带改掉前端的调用形状，收益只是让这个 lint 闭嘴。
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn grep_search(
    state: State<'_, Arc<Db>>,
    id: i64,
    pattern: String,
    ignore_case: Option<bool>,
    fixed: Option<bool>,
    scope: Option<String>,
    rev: Option<String>,
    path_filter: Option<String>,
) -> Result<GrepResult, GitError> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Err(GitError::InvalidArgument {
            detail: "搜索内容不能为空".into(),
        });
    }
    if let Some(scope) = scope.as_deref() {
        if !matches!(scope, "worktree" | "index" | "rev") {
            return Err(GitError::InvalidArgument {
                detail: format!("未知搜索范围：{scope}（应为 worktree / index / rev）"),
            });
        }
    }
    if let Some(rev) = rev.as_deref() {
        if rev.trim().is_empty() {
            return Err(GitError::InvalidArgument {
                detail: "指定了 rev 范围但提交引用为空".into(),
            });
        }
    }

    let resolved = match scope.as_deref().unwrap_or("worktree") {
        "index" => GrepScope::Index,
        "rev" => GrepScope::Rev,
        _ => GrepScope::Worktree,
    };

    let (path, _kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;

    // 这几个值在 spawn_blocking 的闭包里要用，move 进去做所有权转移
    let pattern = pattern.to_string();
    let rev = rev.filter(|r| !r.trim().is_empty());
    let path_filter = path_filter.filter(|p| !p.trim().is_empty());

    tauri::async_runtime::spawn_blocking(move || -> Result<GrepResult, GitError> {
        grep::search(
            &path,
            &pattern,
            ignore_case.unwrap_or(false),
            fixed.unwrap_or(false),
            resolved,
            rev.as_deref(),
            path_filter.as_deref(),
        )
    })
    .await
    .map_err(GitError::internal)?
}
