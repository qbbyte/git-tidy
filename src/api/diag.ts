import { call } from "@/api/client";

/**
 * 一次 git 进程调用，对应 Rust 侧 `git::call_log::Call`。
 *
 * 与 `write_journal` 不是一回事：那张表记的是"用户做了一次什么写操作"，
 * 这里记的是进程实际跑了哪条命令——读命令（status / diff / rev-list）也在里面，
 * 排查"为什么没刷新 / 为什么慢"靠的是这一份。
 */
export interface GitCall {
  id: number;
  /** Unix 毫秒 */
  atMs: number;
  /** 在哪个目录下跑的。null 表示不依赖仓库（`git --version` 之类） */
  cwd: string | null;
  /** 已脱敏、已截断的参数（不含开头的 `git`） */
  args: string;
  durationMs: number;
  /** 被信号终止时没有退出码 */
  code: number | null;
  success: boolean;
  stderr: string;
}

/**
 * 增量拉取：只要 id 比 `since` 新的记录，按时间升序。
 * 传 `since = 0` 就是取最近一批。日志只在内存里，不带仓库参数。
 */
export function gitCallLog(since = 0, limit = 500) {
  return call<GitCall[]>("git_command_log", { since, limit });
}

export function gitCallLogClear() {
  return call<void>("git_command_log_clear");
}
