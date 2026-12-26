import { call } from "@/api/client";

/**
 * 一个 Git LFS 文件的信息，对应 Rust 侧 git/lfs.rs 的 Info。
 *
 * `oid` 是 sha256 的 64 位十六进制（不含 `sha256:` 前缀），`size` 是真实内容大小，
 * `downloaded` 表示本地 `.git/lfs/objects` 里有没有这个对象。
 */
export interface LfsInfo {
  oid: string;
  size: number;
  downloaded: boolean;
}

/** 仓库的 LFS 概况，对应 Rust 侧 git/lfs.rs 的 Status。 */
export interface LfsStatus {
  /** 本机有没有安装 git-lfs */
  installed: boolean;
  /** `git-lfs/3.7.1` 里的版本号 */
  version: string | null;
  /** 仓库是否在用 LFS（HEAD 里有指针文件，或根目录配置了 LFS 规则） */
  usesLfs: boolean;
  /** HEAD 里受 LFS 管理的文件数 */
  tracked: number;
  /** 这些文件里本地缺失对象的数量 */
  missing: number;
}

/** 仓库的 LFS 概况。只读，只读浏览仓库也能查 */
export function lfsStatus(repoId: number) {
  return call<LfsStatus>("lfs_status", { id: repoId });
}

/**
 * 拉取缺失的 LFS 对象并把工作区里的指针文件还原成真实内容（`git lfs pull`）。
 *
 * 会出网、会改写工作区里缺对象的指针文件，只在用户明确点按钮时调用；返回拉取后的概况。
 */
export function lfsPull(repoId: number) {
  return call<LfsStatus>("lfs_pull", { id: repoId });
}
