use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::submodule as submodule_git;
use crate::store::db::{query, Db};
use crate::store::repos;
use crate::write::guard;

/// 读取父仓库里所有子模块：声明（来自 .gitmodules）叠加上实际状态（来自 `git submodule status`）。
///
/// 只接受注册仓库的 id（§7.1）。纯读操作，不经过 write_guard：它不改任何仓库状态。
#[tauri::command]
pub async fn submodule_list(
    state: State<'_, Arc<Db>>,
    id: i64,
) -> Result<Vec<submodule_git::SubmoduleEntry>, GitError> {
    let (path, _kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    tauri::async_runtime::spawn_blocking(move || submodule_git::list(&path))
        .await
        .map_err(GitError::internal)?
}

/// 对子模块执行 init / update / sync / deinit。
///
/// 走 write_guard 的六步：建还原点 + 记日志，随时能从日志里找回这一步。
/// 这些操作改的是工作区与子模块引用，**不**要求工作区干净（LazyGit 也不拦），
/// 也**不**做 tree 校验——init/update 本就会移动子模块的 gitlink，tree 必然变。
///
/// `path` 可选：不传作用于全部子模块，传了只作用于那个路径。
#[tauri::command]
pub async fn submodule_run(
    state: State<'_, Arc<Db>>,
    id: i64,
    action: String,
    path: Option<String>,
) -> Result<guard::Outcome, GitError> {
    let action = submodule_git::SubmoduleAction::parse(&action).ok_or_else(|| {
        GitError::InvalidArgument {
            detail: format!("不支持的子模块操作：{action}（支持 init / update / sync / deinit）"),
        }
    })?;
    let db = state.inner().clone();
    let repo_path = query(db.clone(), move |conn| repos::ensure_worktree(conn, id)).await?;

    let mut body = || submodule_git::run_action(&repo_path, action, path.as_deref());
    let request = guard::Request::new(id, repo_path.clone(), "submodule_run");
    guard::run(&db, request, &mut body)
}
