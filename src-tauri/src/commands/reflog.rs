use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::reflog as reflog_git;
use crate::store::db::{query, Db};
use crate::store::repos;
use crate::write::guard;

/// reflog 浏览器：读取某个引用的 reflog 记录（默认 HEAD）。
///
/// 只接受注册仓库的 id（§7.1）。纯读操作，不经过 write_guard：它不改任何仓库状态。
/// `rev` 传某个分支/标签名可看那条引用的 reflog，不传就是 HEAD。
#[tauri::command]
pub async fn reflog_list(
    state: State<'_, Arc<Db>>,
    id: i64,
    rev: Option<String>,
    limit: Option<i32>,
) -> Result<Vec<reflog_git::ReflogEntry>, GitError> {
    let (path, _kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let limit = limit.unwrap_or(100).clamp(1, 200) as usize;

    tauri::async_runtime::spawn_blocking(move || reflog_git::list(&path, rev.as_deref(), limit))
        .await
        .map_err(GitError::internal)?
}

/// reflog 浏览器里的"回退到此"：把 HEAD 硬重置到选中的那条 reflog 提交。
///
/// 走 write_guard 的六步：前置校验要求工作区干净（`require_clean`），脏工作区会先被拒、
/// 不会无声抹掉改动；并做乐观并发校验（前端把当前 HEAD 传进来当作 `expected_head`）。
/// 还原点照常建立，随时能从日志里回到这次重置之前。
#[tauri::command]
pub async fn reflog_reset(
    state: State<'_, Arc<Db>>,
    id: i64,
    sha: String,
    expected_head: Option<String>,
) -> Result<guard::Outcome, GitError> {
    let sha = sha.trim();
    if sha.is_empty() {
        return Err(GitError::InvalidArgument {
            detail: "重置目标提交不能为空".into(),
        });
    }
    let db = state.inner().clone();
    let repo_path = query(db.clone(), move |conn| repos::ensure_worktree(conn, id)).await?;

    let mut body = || reflog_git::reset_to(&repo_path, sha);
    let request = guard::Request::new(id, repo_path.clone(), "reflog_reset")
        .clean()
        .expecting_head(expected_head.filter(|h| !h.is_empty()));
    guard::run(&db, request, &mut body)
}
