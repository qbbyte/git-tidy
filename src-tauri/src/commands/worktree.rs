use std::path::PathBuf;
use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::worktree::{self, AddMode, WorktreeEntry};
use crate::store::db::{query, Db};
use crate::store::repos;

/// 工作树命令的入口闸门：必须是带工作区的本地仓库（§7.1 / §7.5）。
/// 路径一律由注册表按 id 解析，前端传不了任意仓库路径。
async fn worktree_repo(db: &Arc<Db>, id: i64) -> Result<PathBuf, GitError> {
    query(db.clone(), move |conn| repos::ensure_worktree(conn, id)).await
}

/// 列出仓库的全部工作树（含主工作树与关联工作树），附分支、HEAD、脏改动数与
/// 锁定 / 失效状态。纯读操作，不经过 write_guard。
#[tauri::command]
pub async fn worktree_list(
    state: State<'_, Arc<Db>>,
    id: i64,
) -> Result<Vec<WorktreeEntry>, GitError> {
    let repo = worktree_repo(state.inner(), id).await?;
    tauri::async_runtime::spawn_blocking(move || worktree::list(&repo))
        .await
        .map_err(GitError::internal)?
}

/// 新建工作树：新分支 / 检出已有本地分支 / 游离 HEAD。
///
/// 不走 write_guard：它只新增目录与（可选）分支引用，不移动当前 HEAD；guard 的失败
/// 回滚与撤销是 `reset --hard` 当前工作区，套在这里反而会误伤主工作区的改动。
/// 需要用户确认的只有「移除」（见 `worktree_remove`）。
#[tauri::command]
pub async fn worktree_add(
    state: State<'_, Arc<Db>>,
    id: i64,
    path: String,
    mode: String,
    branch: Option<String>,
    start_point: Option<String>,
) -> Result<(), GitError> {
    let mode = AddMode::parse(&mode).ok_or_else(|| GitError::InvalidArgument {
        detail: format!(
            "未知的工作树创建方式：{mode}（应为 new_branch / existing_branch / detached）"
        ),
    })?;
    let repo = worktree_repo(state.inner(), id).await?;
    tauri::async_runtime::spawn_blocking(move || {
        worktree::add(
            &repo,
            mode,
            &path,
            branch.as_deref(),
            start_point.as_deref(),
        )
    })
    .await
    .map_err(GitError::internal)?
}

/// 移除一个关联工作树（`git worktree remove`）。分支保留。
///
/// `force` 默认 false：脏工作树由 Rust 侧返回 `not_clean`，界面二次确认后才带
/// `force = true` 重试。主工作树、当前打开的工作树、锁定/失效条目一律拒绝。
/// 目录删除无法由还原点找回，所以这里不做自动回滚，只做前置拦截与确认。
#[tauri::command]
pub async fn worktree_remove(
    state: State<'_, Arc<Db>>,
    id: i64,
    path: String,
    force: Option<bool>,
) -> Result<(), GitError> {
    let repo = worktree_repo(state.inner(), id).await?;
    let force = force.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || worktree::remove(&repo, &path, force))
        .await
        .map_err(GitError::internal)?
}

/// 清理 `.git/worktrees` 里目录已缺失的失效登记（`git worktree prune`）。
/// 不删除任何现存文件。
#[tauri::command]
pub async fn worktree_prune(state: State<'_, Arc<Db>>, id: i64) -> Result<(), GitError> {
    let repo = worktree_repo(state.inner(), id).await?;
    tauri::async_runtime::spawn_blocking(move || worktree::prune(&repo))
        .await
        .map_err(GitError::internal)?
}
