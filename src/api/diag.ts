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
  /** 被信号终止时没有退出码；`running` 为 true 时同样是 null（还没有退出码） */
  code: number | null;
  /** 还在跑时为 false——别拿它判失败，先看 `running` */
  success: boolean;
  /** 还在跑时是已经收到的那部分输出（只有流式调用边收边写） */
  stderr: string;
  /** 进程还在跑。id 不变、这一路内容一直在变，拉回来要按 id 覆盖同一行 */
  running: boolean;
}

/**
 * 增量拉取：id 比 `since` 新的记录，**外加还没跑完的老记录**，按时间升序。
 * 传 `since = 0` 就是取最近一批。日志只在内存里，不带仓库参数。
 *
 * `since` 只能停在已经收尾（`running` 为 false）的最大 id 上：进行中的行内容一直在变，
 * 游标越过它之后就再也收不到它的收尾那一版，界面会停在一条假"进行中"上。
 */
export function gitCallLog(since = 0, limit = 500) {
  return call<GitCall[]>("git_command_log", { since, limit });
}

export function gitCallLogClear() {
  return call<void>("git_command_log_clear");
}
