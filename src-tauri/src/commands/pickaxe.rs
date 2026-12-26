use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::pickaxe::{self, PickaxeResult};
use crate::store::db::{query, Db};
use crate::store::repos;

#[tauri::command]
pub async fn pickaxe_search(
    state: State<'_, Arc<Db>>,
    id: i64,
    pattern: String,
    ignore_case: Option<bool>,
    fixed: Option<bool>,
    rev: Option<String>,
    path_filter: Option<String>,
) -> Result<PickaxeResult, GitError> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Err(GitError::InvalidArgument {
            detail: "搜索内容不能为空".into(),
        });
    }
    const LIMIT: usize = 100;
    let (path, _kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let pattern = pattern.to_string();
    let rev = rev.filter(|r| !r.trim().is_empty());
    let path_filter = path_filter.filter(|p| !p.trim().is_empty());

    tauri::async_runtime::spawn_blocking(move || -> Result<PickaxeResult, GitError> {
        pickaxe::search(
            &path,
            &pattern,
            ignore_case.unwrap_or(false),
            fixed.unwrap_or(false),
            rev.as_deref(),
            path_filter.as_deref(),
            LIMIT,
        )
    })
    .await
    .map_err(GitError::internal)?
}
