import { call } from "@/api/client";
import type { Commit } from "@/api/commit";
import type { WorkingFile } from "@/api/status";
import type { Outcome } from "@/api/write";

/** 与 Rust 侧 git/split.rs 的 Context 一一对应。 */
export interface SplitContext {
  files: WorkingFile[];
  /** 全部未提交改动的 diff；未跟踪文件由 Rust 侧补成伪 diff */
  diff: string;
  head: string | null;
  /** 读不到正文的未跟踪文件（二进制 / 超大 / 读失败） */
  omitted: string[];
}

/** 与 Rust 侧 git/split.rs 的 Group 一一对应。 */
export interface SplitGroup {
  subject: string;
  body: string;
  footer: string;
  paths: string[];
}

export interface SplitReport extends Outcome {
  commits: Commit[];
}

export function splitContext(repoId: number) {
  return call<SplitContext>("commit_split_context", { id: repoId });
}

/**
 * 一次提交多组。`expectedHead` 用读取上下文时看到的 HEAD：
 * 中间若有人在终端或 IDE 里提交过，Rust 侧会整体拒绝而不是接着往上叠。
 */
export function commitSplit(repoId: number, groups: SplitGroup[], expectedHead: string | null) {
  return call<SplitReport>("commit_split", { id: repoId, groups, expectedHead });
}
