use std::path::PathBuf;
use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::tools;
use crate::store::db::{query, Db};
use crate::store::prefs::Prefs;
use crate::store::repos;

/// 外部工具命令的入口闸门：必须是带工作区的本地仓库（只读浏览仓库没有工作区文件可开）。
/// 仓库路径一律由注册表按 id 解析，前端传不了任意仓库路径。
async fn worktree_repo(db: &Arc<Db>, id: i64) -> Result<PathBuf, GitError> {
    query(db.clone(), move |conn| repos::ensure_worktree(conn, id)).await
}

/// 用外部编辑器打开仓库内文件（`line` / `col` 从 1 开始，可省略）。
/// 命令模板来自偏好里的「外部工具」，按独立参数启动，不经过 shell。
#[tauri::command]
pub async fn editor_open_file(
    state: State<'_, Arc<Db>>,
    prefs: State<'_, Arc<Prefs>>,
    id: i64,
    path: String,
    line: Option<u32>,
    col: Option<u32>,
) -> Result<String, GitError> {
    let repo = worktree_repo(state.inner(), id).await?;
    let template = prefs.inner().get().tools.editor;
    tauri::async_runtime::spawn_blocking(move || {
        tools::open_in_editor(&repo, &path, line, col, &template)
    })
    .await
    .map_err(GitError::internal)?
}

/// 用 `git mergetool --no-prompt` 打开一个冲突文件。工具名来自偏好，留空则沿用 git 的
/// `merge.tool`。调用会等到合并工具退出后才返回，期间界面保持 loading。
#[tauri::command]
pub async fn mergetool_run(
    state: State<'_, Arc<Db>>,
    prefs: State<'_, Arc<Prefs>>,
    id: i64,
    path: String,
) -> Result<(), GitError> {
    let repo = worktree_repo(state.inner(), id).await?;
    let tool = prefs.inner().get().tools.merge_tool;
    tauri::async_runtime::spawn_blocking(move || tools::run_mergetool(&repo, &path, Some(&tool)))
        .await
        .map_err(GitError::internal)?
}
