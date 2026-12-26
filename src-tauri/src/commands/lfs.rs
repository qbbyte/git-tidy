use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::lfs;
use crate::store::db::{query, Db};
use crate::store::repos;

/// 仓库的 Git LFS 概况：本机有没有 git-lfs、HEAD 里有多少受管文件、本地缺多少对象。
/// 只读浏览仓库也能看（识别只看 blob 内容与根目录的规则文件）。
#[tauri::command]
pub async fn lfs_status(state: State<'_, Arc<Db>>, id: i64) -> Result<lfs::Status, GitError> {
    let (repo_path, _kind) =
        query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    tauri::async_runtime::spawn_blocking(move || lfs::status(&repo_path))
        .await
        .map_err(GitError::internal)
}

/// 拉取当前检出 ref 缺失的 LFS 对象，并把工作区里的指针文件还原成真实内容。
///
/// 出网面里显式枚举的一项，只由用户点「拉取缺失对象」触发；只读浏览仓库没有工作区，
/// 走 `ensure_worktree` 直接拒绝。与 fetch / pull 一样不进 write_guard：它只补齐
/// `.git/lfs/objects` 与缺对象的指针文件，不覆盖已修改的工作区内容，也不动任何引用。
#[tauri::command]
pub async fn lfs_pull(state: State<'_, Arc<Db>>, id: i64) -> Result<lfs::Status, GitError> {
    let repo_path = query(state.inner().clone(), move |conn| {
        repos::ensure_worktree(conn, id)
    })
    .await?;
    tauri::async_runtime::spawn_blocking(move || lfs::pull(&repo_path))
        .await
        .map_err(GitError::internal)?
}
