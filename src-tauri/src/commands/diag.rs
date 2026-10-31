use crate::git::call_log::{self, Call, LIMIT};

/// 最近的 git 进程调用，按时间升序。**还在跑的那些也在结果里**（哪怕 id 不比 `since` 大）。
///
/// `since` 是界面上"已经跑完的最大 id"，拿它做增量拉取；传 0 表示从头取一批。
/// 游标不能越过在途的行——它 id 不变、内容一直在变，越过就再也拿不到收尾那一版
/// （契约写在 `call_log::since`）。日志只在内存里、只用于排查，
/// 所以这里不做权限与仓库校验，也不进任何写路径。
#[tauri::command]
pub fn git_command_log(since: Option<u64>, limit: Option<usize>) -> Vec<Call> {
    call_log::since(since.unwrap_or(0), limit.unwrap_or(500).clamp(1, LIMIT))
}

/// 清空。界面上的「清空」按钮用，不影响仓库。
#[tauri::command]
pub fn git_command_log_clear() {
    call_log::clear();
}
