import { call } from "@/api/client";

/** 新建工作树的方式，与 Rust 侧 git/worktree.rs 的 AddMode 对应（snake_case 字符串）。 */
export type WorktreeAddMode = "new_branch" | "existing_branch" | "detached";

/** 一个工作树条目，对应 Rust 侧 git/worktree.rs 的 WorktreeEntry（camelCase）。 */
export interface WorktreeEntry {
  /** 工作树根目录（git 输出原样；Windows 下为正斜杠） */
  path: string;
  head: string | null;
  /** 检出的本地分支短名；游离 HEAD 或裸仓库为 null */
  branch: string | null;
  detached: boolean;
  bare: boolean;
  /** 锁定原因；null = 未锁定，空串 = 已锁但没写原因 */
  locked: string | null;
  /** 可清理原因（目录缺失等）；null = 正常 */
  prunable: string | null;
  /** 当前打开仓库所处的工作树 */
  isCurrent: boolean;
  /** 主工作树（git 不允许 remove） */
  isMain: boolean;
  /** 工作区改动数（含未跟踪）；目录缺失 / 裸仓库为 null */
  dirty: number | null;
}

export function listWorktrees(repoId: number) {
  return call<WorktreeEntry[]>("worktree_list", { id: repoId });
}

export function addWorktree(
  repoId: number,
  input: {
    path: string;
    mode: WorktreeAddMode;
    branch?: string;
    startPoint?: string;
  },
) {
  return call<void>("worktree_add", {
    id: repoId,
    path: input.path,
    mode: input.mode,
    branch: input.branch ?? null,
    startPoint: input.startPoint ?? null,
  });
}

/** force=false 时脏工作树会返回 not_clean，界面二次确认后再带 force=true 重试 */
export function removeWorktree(repoId: number, path: string, force = false) {
  return call<void>("worktree_remove", { id: repoId, path, force });
}

/** 清理目录已缺失的失效登记；不删除任何现存文件 */
export function pruneWorktrees(repoId: number) {
  return call<void>("worktree_prune", { id: repoId });
}
