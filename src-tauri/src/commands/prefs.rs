use std::path::PathBuf;
use std::sync::Arc;

use tauri::{AppHandle, Manager, State};

use crate::error::GitError;
use crate::store::paths::{self, Storage, StorageSource};
use crate::store::prefs::{Preferences, Prefs};
use crate::store::usage::{Usage, UsageRecord, UsageTotals};

/// 读个人偏好（需求 6.7 的第二层）。纯读，界面每次进设置页都能调。
#[tauri::command]
pub async fn prefs_get(state: State<'_, Arc<Prefs>>) -> Result<Preferences, GitError> {
    let mut prefs = state.inner().get();
    // API key 不随通用偏好返回前端：减少在 IPC / 日志 / 截图里暴露的面
    prefs.ai.api_key = String::new();
    Ok(prefs)
}

/// 整份覆盖并落盘。返回的是**实际存进去的值**（含夹取后的窗口尺寸），
/// 界面据此显示真值，而不是把用户填的数再显示一遍。
#[tauri::command]
pub async fn prefs_update(
    state: State<'_, Arc<Prefs>>,
    next: Preferences,
) -> Result<Preferences, GitError> {
    let prefs = state.inner().clone();
    let saved = tauri::async_runtime::spawn_blocking(move || prefs.replace(next))
        .await
        .map_err(GitError::internal)??;
    // 认证方式改了就立刻生效：下一次 fetch/push 用的是新钥匙，不用重启
    crate::git::auth::apply(&saved.ssh);
    // 勾了"同时写入本机"就同步一份到 ~/.ssh/config；取消勾选/切回系统则把那块撤掉
    crate::git::auth::sync_system(&saved.ssh)?;
    Ok(saved)
}

/// 恢复默认。同样走一次覆盖，好让内存与磁盘保持一致。
#[tauri::command]
pub async fn prefs_reset(state: State<'_, Arc<Prefs>>) -> Result<Preferences, GitError> {
    let prefs = state.inner().clone();
    let saved = tauri::async_runtime::spawn_blocking(move || prefs.replace(Preferences::default()))
        .await
        .map_err(GitError::internal)??;
    // 恢复默认也包括认证方式回到"跟随系统"
    crate::git::auth::apply(&saved.ssh);
    crate::git::auth::sync_system(&saved.ssh)?;
    Ok(saved)
}

/// 设置文件的位置。设置页要把它显示出来：用户得知道自己在改哪个文件。
#[tauri::command]
pub async fn prefs_path(state: State<'_, Arc<Prefs>>) -> Result<String, GitError> {
    Ok(state.inner().path().to_string_lossy().into_owned())
}

/// 存储来源与实际数据目录。来源决定设置页怎么解释"想换位置该动什么"。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageInfo {
    source: StorageSource,
    data_dir: String,
}

#[tauri::command]
pub async fn storage_info(storage: State<'_, Storage>) -> Result<StorageInfo, GitError> {
    Ok(StorageInfo {
        source: storage.source,
        data_dir: storage.data_dir.to_string_lossy().into_owned(),
    })
}

/// 设置页改存储根：写进**默认**配置目录的 `storage.json`，**下一次启动生效**。
///
/// 不搬旧数据——索引库正被 sqlite 占着，边跑边拷会拷出半截文件，不如让界面把这件事写明。
/// 目录先在这里建出来并确认可写，免得"重启才发现这个位置根本不能用"。
#[tauri::command]
pub async fn storage_set_data_dir(app: AppHandle, path: String) -> Result<(), GitError> {
    let root = PathBuf::from(&path);
    if !root.is_absolute() {
        return Err(GitError::Internal(format!("存储目录要用绝对路径：{path}")));
    }
    std::fs::create_dir_all(&root).map_err(|err| {
        GitError::Internal(format!(
            "无法创建数据目录 {}：{err}。请检查路径是否存在、是否有写权限",
            root.display()
        ))
    })?;
    let default_config = app
        .path()
        .app_config_dir()
        .map_err(|err| GitError::Internal(format!("无法定位配置目录：{err}")))?;
    paths::write_config(&default_config, &root)
}

/// 清掉设置页指定的存储根：下次启动按 `--data-dir` > 环境变量 > 便携标记 > 系统默认走。
#[tauri::command]
pub async fn storage_clear_data_dir(app: AppHandle) -> Result<(), GitError> {
    let default_config = app
        .path()
        .app_config_dir()
        .map_err(|err| GitError::Internal(format!("无法定位配置目录：{err}")))?;
    paths::clear_config(&default_config)
}

/// 单独取 API key。前端只在发起 AI 请求的那一刻调它，不混在通用偏好里。
#[tauri::command]
pub async fn ai_api_key_get(state: State<'_, Arc<Prefs>>) -> Result<String, GitError> {
    let prefs = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || prefs.get_api_key())
        .await
        .map_err(GitError::internal)?
}

/// 单独存 API key。不落 preferences.json，存在独立的 `.ai_key` 文件。
#[tauri::command]
pub async fn ai_api_key_set(state: State<'_, Arc<Prefs>>, key: String) -> Result<(), GitError> {
    let prefs = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || prefs.set_api_key(&key))
        .await
        .map_err(GitError::internal)?
}

/// 本机 AI 用量记录，按时间从旧到新返回（最多 2000 条）。
#[tauri::command]
pub async fn ai_usage_list(state: State<'_, Arc<Usage>>) -> Result<Vec<UsageRecord>, GitError> {
    Ok(state.inner().list())
}

/// 全部历史的累计用量：明细超过上限被裁剪后，累计仍从这里读。
#[tauri::command]
pub async fn ai_usage_totals(state: State<'_, Arc<Usage>>) -> Result<UsageTotals, GitError> {
    Ok(state.inner().totals())
}

/// 记一条 AI 请求用量。请求由前端发出，所以由前端在拿到结果（或失败）后回调这里。
#[tauri::command]
pub async fn ai_usage_record(
    state: State<'_, Arc<Usage>>,
    record: UsageRecord,
) -> Result<(), GitError> {
    let usage = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || usage.record(record))
        .await
        .map_err(GitError::internal)?
}

/// 清空本机 AI 用量记录（明细与累计一起清）。
#[tauri::command]
pub async fn ai_usage_clear(state: State<'_, Arc<Usage>>) -> Result<(), GitError> {
    let usage = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || usage.clear())
        .await
        .map_err(GitError::internal)?
}

/// 把界面生成的 CSV 写到用户用保存对话框选定的路径。
/// 内容由前端按当前记录拼好；这里只负责校验路径并落盘，不碰仓库。
#[tauri::command]
pub async fn ai_usage_export(path: String, content: String) -> Result<(), GitError> {
    let target = PathBuf::from(path.trim());
    if target.as_os_str().is_empty() {
        return Err(GitError::Internal("没有选择导出路径".into()));
    }
    if target.is_dir() {
        return Err(GitError::Internal("选中的是一个目录，不是文件".into()));
    }
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(dir) = target.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir).map_err(GitError::internal)?;
            }
        }
        std::fs::write(&target, content.as_bytes()).map_err(GitError::internal)
    })
    .await
    .map_err(GitError::internal)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writing_through_the_store_updates_both_memory_and_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let prefs = Prefs::load(dir.path());
        let mut next = prefs.get();
        next.auto_update = false;
        prefs.replace(next).expect("write");

        assert!(!prefs.get().auto_update, "内存立刻生效");
        let reopened = Prefs::load(dir.path());
        assert!(!reopened.get().auto_update, "重启后也还在");
    }
}
