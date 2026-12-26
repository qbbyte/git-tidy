use std::sync::Arc;

use tauri::State;

use super::file::{check_path, check_rev};
use crate::error::GitError;
use crate::git::{detail, diff};
use crate::store::db::{query, Db};
use crate::store::repos;

#[tauri::command]
pub async fn compare_changes(
    state: State<'_, Arc<Db>>,
    id: i64,
    from: String,
    to: String,
) -> Result<detail::ChangesSummary, GitError> {
    let (repo_path, _kind) =
        query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let from = check_rev(&from)?;
    let to = check_rev(&to)?;

    tauri::async_runtime::spawn_blocking(move || detail::changes_between(&repo_path, &from, &to))
        .await
        .map_err(GitError::internal)?
}

#[tauri::command]
pub async fn compare_file_diff(
    state: State<'_, Arc<Db>>,
    id: i64,
    from: String,
    to: String,
    path: String,
    old_path: Option<String>,
    ignore_white_space: bool,
) -> Result<diff::Diff, GitError> {
    let (repo_path, _kind) =
        query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let from = check_rev(&from)?;
    let to = check_rev(&to)?;
    let path = check_path(&path)?;
    let old_path = old_path.as_deref().map(check_path).transpose()?;

    tauri::async_runtime::spawn_blocking(move || {
        diff::read_between(
            &repo_path,
            &from,
            &to,
            &path,
            old_path.as_deref(),
            ignore_white_space,
        )
    })
    .await
    .map_err(GitError::internal)?
}
