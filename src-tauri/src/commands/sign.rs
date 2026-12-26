use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::sign;
use crate::store::db::{query, Db};
use crate::store::repos;

#[tauri::command]
pub async fn sign_status(state: State<'_, Arc<Db>>, id: i64) -> Result<sign::Status, GitError> {
    let (repo_path, _kind) =
        query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    tauri::async_runtime::spawn_blocking(move || sign::status(&repo_path))
        .await
        .map_err(GitError::internal)
}

#[tauri::command]
pub async fn sign_verify(
    state: State<'_, Arc<Db>>,
    id: i64,
    sha: String,
) -> Result<sign::Signature, GitError> {
    let (repo_path, _kind) =
        query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    tauri::async_runtime::spawn_blocking(move || sign::verify(&repo_path, &sha))
        .await
        .map_err(GitError::internal)?
}

#[tauri::command]
pub async fn sign_configure(
    state: State<'_, Arc<Db>>,
    id: i64,
    enabled: bool,
    format: String,
    key: Option<String>,
) -> Result<sign::Status, GitError> {
    let repo_path = query(state.inner().clone(), move |conn| {
        repos::ensure_worktree(conn, id)
    })
    .await?;
    tauri::async_runtime::spawn_blocking(move || {
        sign::configure(&repo_path, enabled, &format, key.as_deref())
    })
    .await
    .map_err(GitError::internal)?
}
