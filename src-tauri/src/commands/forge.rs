use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::{forge, process};
use crate::store::db::{query, Db};
use crate::store::repos;

#[tauri::command]
pub async fn forge_urls(
    state: State<'_, Arc<Db>>,
    id: i64,
    sha: Option<String>,
    branch: Option<String>,
    from: Option<String>,
    to: Option<String>,
) -> Result<forge::ForgeUrls, GitError> {
    let (repo_path, _kind) =
        query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let remote = process::run(Some(&repo_path), &["remote", "get-url", "origin"])
            .ok()
            .filter(|out| out.success)
            .map(|out| out.stdout.trim().to_string())
            .or_else(|| {
                let list = process::run(Some(&repo_path), &["remote"]).ok()?;
                let first = list.stdout.lines().next()?.trim();
                if first.is_empty() {
                    return None;
                }
                let out = process::run(Some(&repo_path), &["remote", "get-url", first]).ok()?;
                out.success.then(|| out.stdout.trim().to_string())
            })
            .unwrap_or_default();
        Ok(forge::urls(
            &remote,
            sha.as_deref(),
            branch.as_deref(),
            from.as_deref(),
            to.as_deref(),
        ))
    })
    .await
    .map_err(GitError::internal)?
}
