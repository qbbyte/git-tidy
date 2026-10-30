import { call } from "./client";

/** 子模块状态（对齐 Rust 的 `SubmoduleState`，kebab-case 序列化 → 小写下划线） */
export type SubmoduleState =
  | "initialized"
  | "modified"
  | "uninitialized"
  | "conflict";

/** 一个子模块：声明信息叠加上实际状态（对齐 Rust 的 `SubmoduleEntry`） */
export interface SubmoduleEntry {
  name: string;
  path: string;
  url: string | null;
  branch: string | null;
  state: SubmoduleState;
  currentCommit: string | null;
  describe: string | null;
}

/** submodule_run 写操作的结果（对齐 write_guard::Outcome） */
export interface SubmoduleRunOutcome {
  action: string;
  backupRef: string;
  headBefore: string | null;
  headAfter: string | null;
  journalId: number;
}

/** 读取父仓库里所有子模块（声明 + 实际状态）。 */
export async function submoduleList(id: number) {
  return call<SubmoduleEntry[]>("submodule_list", { id });
}

/** 对子模块执行 init / update / sync / deinit。path 不传则作用于全部子模块。 */
export async function submoduleRun(
  id: number,
  action: "init" | "update" | "sync" | "deinit",
  path?: string,
) {
  return call<SubmoduleRunOutcome>("submodule_run", { id, action, path });
}
