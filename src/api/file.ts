import { call } from "@/api/client";
import type { CommitPage } from "@/api/commit";
import type { LfsInfo } from "@/api/lfs";

/** 与 Rust 侧 git/tree.rs 的 EntryKind 一一对应（serde 小写）。 */
export type EntryKind = "blob" | "commit";

/** 某个修订里的一个文件，对应 Rust 侧 git/tree.rs 的 Entry。 */
export interface TreeEntry {
  path: string;
  /** 树里的 mode（100644 / 100755 / 120000 / 160000），可执行位变了要能看出来 */
  mode: string;
  kind: EntryKind;
  oid: string;
  /** blob 字节数；LFS 文件给的是指针里记录的真实内容大小。子模块指针没有（Rust 侧省略这个字段） */
  size?: number;
  /** 这是一份 Git LFS 指针：`size` 已换成真实内容大小，界面据此标出 LFS 与对象是否已下载 */
  lfs?: LfsInfo;
}

/** 某个修订里一个文件的正文，对应 Rust 侧 git/tree.rs 的 Content。 */
export interface FileContent {
  path: string;
  /** 二进制、超阈值、LFS 指针时 Rust 侧不给这个字段 */
  text?: string;
  /** 内容大小；LFS 指针文件给的是指针里记录的真实内容大小 */
  size: number;
  binary: boolean;
  truncated: boolean;
  /** 内容是一份 Git LFS 指针：界面换成 LFS 提示卡，不把指针文本当正文画 */
  lfs?: LfsInfo;
}

/** 一行的归属，对应 Rust 侧 git/blame.rs 的 BlameLine。 */
export interface BlameLine {
  line: number;
  sha: string;
  author: string;
  /** 作者时间，Unix 秒 */
  time: number;
  text: string;
  /** 边界提交：那一端的提交在本仓库里可能查不到，界面上不给它开跳转 */
  boundary: boolean;
}

/** 逐行归属，对应 Rust 侧 git/blame.rs 的 Blame。 */
export interface Blame {
  path: string;
  lines: BlameLine[];
  /** 文件过大，只 blame 了开头一段 */
  truncated: boolean;
  /** 这次忽略了哪些修订（`.blame-ignore-revs` + 勾选的）。归属因此与原始 blame 不同 */
  ignored: string[];
}

/** 逐行归属（§7.6）。rev 可以是提交号，也可以是 `HEAD~2` 这类表达式 */
export function fileBlame(repoId: number, rev: string, path: string, ignoreRevs?: string[]) {
  return call<Blame>("file_blame", { id: repoId, rev, path, ignoreRevs: ignoreRevs ?? null });
}

/** 一个文件的全部改动记录。Rust 侧走 `--follow`，历史跟着改名走 */
export function fileHistory(repoId: number, path: string, skip = 0, limit = 200) {
  return call<CommitPage>("file_history", { id: repoId, path, skip, limit });
}

/** 某个修订的文件树。扁平列表，按路径排序，前端自己缩进 */
export function fileTree(repoId: number, rev: string) {
  return call<TreeEntry[]>("file_tree", { id: repoId, rev });
}

/** 某个修订里一个文件的正文 */
export function fileContent(repoId: number, rev: string, path: string) {
  return call<FileContent>("file_content", { id: repoId, rev, path });
}

/**
 * 工作区里一个文件的正文（未跟踪文件在提交页里的预览）。
 *
 * 与 `fileContent` 分开：那个读的是某个修订里的对象，这个读的是磁盘上的当前内容。
 * 未跟踪文件两边都取不到差异，于是这里成了它唯一的预览入口。
 */
export function worktreeFileContent(repoId: number, path: string) {
  return call<FileContent>("worktree_file_content", { id: repoId, path });
}