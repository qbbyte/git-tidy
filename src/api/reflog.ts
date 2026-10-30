import { call } from "./client";

/** reflog 里的一条记录（对齐 Rust 的 `ReflogEntry`，camelCase 序列化） */
export interface ReflogEntry {
  /** 完整提交号，reset --hard 的目标 */
  hash: string;
  /** 缩写提交号，界面显示用 */
  shortHash: string;
  /** reflog 选择器，如 HEAD@{0} */
  selector: string;
  /** reflog 主题，如 "commit: feat: x" / "reset: moving to …" */
  subject: string;
}

/** reflog_reset 写操作的结果（对齐 write_guard::Outcome） */
export interface ReflogResetOutcome {
  action: string;
  backupRef: string;
  headBefore: string | null;
  headAfter: string | null;
  journalId: number;
}

/** 读取某个引用的 reflog（默认 HEAD）。rev 传分支/标签名可看那条引用的 reflog。 */
export async function reflogList(id: number, rev?: string, limit = 100) {
  return call<ReflogEntry[]>("reflog_list", { id, rev, limit });
}

/** 把 HEAD 硬重置到选中的 reflog 提交（"回退到此"）。expectedHead 用于乐观并发校验。 */
export async function reflogReset(id: number, sha: string, expectedHead?: string) {
  return call<ReflogResetOutcome>("reflog_reset", { id, sha, expectedHead });
}
