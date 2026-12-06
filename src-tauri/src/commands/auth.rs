use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::git::auth::{self, Probe};
use crate::store::prefs::Prefs;

/// 用当前配置连一次远端，回答设置页那个问题："填完了到底能不能用"。
///
/// 只认证、不访问仓库，所以远端有权限、仓库名不对都不影响结论。探测可能要等
/// `ConnectTimeout`，所以放到阻塞线程池里，别占着 IPC 的异步执行器。
#[tauri::command]
pub async fn ssh_probe(state: State<'_, Arc<Prefs>>, host: String) -> Result<Probe, GitError> {
    let prefs = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || auth::probe(&prefs.get().ssh, &host))
        .await
        .map_err(GitError::internal)
}

/// 本机 ssh 配置在哪。设置页要把路径摆出来——写用户自己的文件，得让他看得见写到哪。
#[tauri::command]
pub async fn ssh_config_path() -> Result<String, GitError> {
    Ok(auth::config_path()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default())
}
