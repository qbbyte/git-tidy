import { call } from "@/api/client";
import type { Diff } from "@/api/detail";
import type { WorkingFile } from "@/api/status";

/** 写操作的结果，对应 Rust 侧 `write::guard::Outcome`。 */
export interface Outcome {
  /** 还原 ref 的名字。界面要一直显示它：这是"怎么回去"的答案（§4） */
  backupRef: string;
  headBefore: string | null;
  headAfter: string | null;
  journalId: number;
}

/** 一个分支/标签引用，对应 Rust 侧 `git::branch::Deletable`。 */
export interface Deletable {
  /** 还没并进基准分支的提交数。`-D` 之前界面要先把"会丢多少"摆出来 */
  unmerged: number | null;
  merged: boolean;
}

/** 一次远程操作的结果，对应 Rust 侧 `git::sync::SyncReport`。 */
export interface SyncReport {
  action: string;
  summary: string[];
  updated: string[];
}

/** 这个文件能不能行级暂存，以及不能做时的原因（§7.8 的硬边界）。 */
export interface PartialSupport {
  supported: boolean;
  reason: string;
}

/** 选中的一段改动：`lines` 为空表示整个 hunk */
export interface HunkSelection {
  hunk: number;
  lines: number[];
}

/** 整文件暂存之外，逐行/分块暂存用。返回最新的整份工作区状态 */
export interface StagedFiles extends Outcome {
  files: WorkingFile[];
}

/**
 * 工作区里某个文件的未暂存改动（索引 → 工作区），逐行暂存的界面靠它。
 *
 * 与 `stagedFileDiff` 是同一次改动的两半：一个文件两边都有改动时状态是 `MM`，
 * 两个命令各画自己那一半，合起来才是工作区里的全部改动。
 *
 * `oldPath` 只在改名时给。两个路径一起当 pathspec 传下去，git 才把改名配成一段；
 * 只给新路径时那一端不在候选集里，配不成一对，改了一行的文件会画成整个文件新增。
 */
export function worktreeFileDiff(
  repoId: number,
  path: string,
  oldPath: string | null = null,
  ignoreWhiteSpace = false,
) {
  return call<Diff>("worktree_file_diff", { id: repoId, path, oldPath, ignoreWhiteSpace });
}

/**
 * 已暂存的那一半（HEAD → 索引）。提交页「已暂存」列的预览靠它。
 *
 * 参数与 `worktreeFileDiff` 逐项对齐：两列之间切换时传的是同一个文件对象，
 * 形状不一样就得在两处各拼一次。
 */
export function stagedFileDiff(
  repoId: number,
  path: string,
  oldPath: string | null = null,
  ignoreWhiteSpace = false,
) {
  return call<Diff>("staged_file_diff", { id: repoId, path, oldPath, ignoreWhiteSpace });
}

export function filePartialSupport(repoId: number, path: string) {
  return call<PartialSupport>("file_partial_support", { id: repoId, path });
}

export function filesStageHunks(repoId: number, path: string, hunks: HunkSelection[]) {
  return call<StagedFiles>("files_stage_hunks", { id: repoId, path, hunks });
}

export function filesDiscard(repoId: number, paths: string[]) {
  return call<StagedFiles>("files_discard", { id: repoId, paths });
}

export function filesDiscardHunks(repoId: number, path: string, hunks: HunkSelection[]) {
  return call<StagedFiles>("files_discard_hunks", { id: repoId, path, hunks });
}

// ---------------------------------------------------------------- 分支与标签（§7.10）

export function branchCreate(
  repoId: number,
  name: string,
  start: string | null,
  switchToIt: boolean,
  expectedHead: string | null,
) {
  return call<Outcome>("branch_create", {
    id: repoId,
    name,
    start,
    switchToIt,
    expectedHead,
  });
}

/** 删之前先问会丢多少。这条是读操作，不进 write_guard。 */
export function branchDeletable(repoId: number, name: string) {
  return call<Deletable>("branch_deletable", { id: repoId, name });
}

export function branchDelete(repoId: number, name: string, force: boolean) {
  return call<Outcome>("branch_delete", { id: repoId, name, force });
}

export function branchRename(repoId: number, from: string, to: string) {
  return call<Outcome>("branch_rename", { id: repoId, from, to });
}

export function branchSwitch(
  repoId: number,
  name: string,
  create: boolean,
  start: string | null,
  expectedHead: string | null,
) {
  return call<Outcome>("branch_switch", { id: repoId, name, create, start, expectedHead });
}

export function upstreamSet(repoId: number, name: string, upstream: string | null) {
  return call<Outcome>("upstream_set", { id: repoId, name, upstream });
}

export function tagCreate(repoId: number, name: string, message: string | null) {
  return call<Outcome>("tag_create", { id: repoId, name, message });
}

export function tagDelete(repoId: number, name: string) {
  return call<Outcome>("tag_delete", { id: repoId, name });
}

// ---------------------------------------------------------------- 摘取 / 回滚 / 复位（§7.11）

export function cherryPick(
  repoId: number,
  shas: string[],
  recordSource: boolean,
  expectedHead: string | null,
) {
  return call<Outcome>("op_cherry_pick", { id: repoId, shas, recordSource, expectedHead });
}

export function revertCommit(
  repoId: number,
  sha: string,
  mainline: number | null,
  expectedHead: string | null,
) {
  return call<Outcome>("op_revert", { id: repoId, sha, mainline, expectedHead });
}

/** reset 三档。hard 会扔掉工作区里的东西，确认强度按 §7.11 走。 */
export function resetTo(
  repoId: number,
  mode: "soft" | "mixed" | "hard",
  target: string,
  expectedHead: string | null,
) {
  return call<Outcome>("op_reset", { id: repoId, mode, target, expectedHead });
}

/** 中断态的一键退回。M2 不给"逐块取舍"，只给这一条精确的退路。 */
export function abortOperation(repoId: number) {
  return call<{ aborted: string; branch: string | null }>("op_abort", { id: repoId });
}

// ---------------------------------------------------------------- 远程（§7.12）

export function remoteFetch(repoId: number, remote: string | null) {
  return call<SyncReport>("remote_fetch", { id: repoId, remote });
}

/** 后台静默抓取的结果：`changed` 只在远程引用或标签真的动了时为真 */
export interface FetchOutcome {
  changed: boolean;
  summary: string[];
}

/**
 * 后台静默抓取（不弹进度、不占写操作忙态）。失败由调用方静默处理。
 * 只更新远程跟踪引用与标签，不碰本地分支和工作区。
 */
export function remoteFetchBg(repoId: number, remote: string | null) {
  return call<FetchOutcome>("remote_fetch_bg", { id: repoId, remote });
}

export function remotePull(
  repoId: number,
  remote: string | null,
  strategy: "ff_only" | "rebase" | "merge",
  expectedHead: string | null,
) {
  return call<Outcome>("remote_pull", { id: repoId, remote, strategy, expectedHead });
}

export function remotePush(
  repoId: number,
  remote: string,
  branch: string,
  setUpstream: boolean,
  forceWithLease: boolean,
) {
  return call<SyncReport>("remote_push", {
    id: repoId,
    remote,
    branch,
    setUpstream,
    forceWithLease,
  });
}

export function remoteDeleteBranch(repoId: number, remote: string, branch: string) {
  return call<SyncReport>("remote_delete_branch", { id: repoId, remote, branch });
}

/**
 * 推送一个标签——"发布"的最后一步，CI 监听到 `v*` 就开跑。
 *
 * 没有 force 参数，也不会有：标签是已发布版本的承诺，远端重名时 git 会拒绝，
 * 界面只能换个版本号再发。
 */
export function remotePushTag(repoId: number, remote: string, tag: string) {
  return call<SyncReport>("remote_push_tag", { id: repoId, remote, tag });
}

// ---------------------------------------------------------------- 冲突解决器（§7.13）

/** 一边的正文。某一栏不存在（一方删了文件）时是 null */
export interface StageContent {
  text: string | null;
  size: number;
  binary: boolean;
}

/**
 * 冲突类型。降级穷举在 §7.13：
 * - `content` 三方都在，可以逐块取舍；
 * - `binary` / `submodule` / `renameRename` / `modifyDelete` / `deleteModify` / `bothAdded`
 *   只能选一边，界面不给逐块合并的入口。
 */
export type ConflictKind =
  | "content"
  | "modifyDelete"
  | "deleteModify"
  | "bothAdded"
  | "renameRename"
  | "binary"
  | "submodule";

/** 三方内容。三栏都可能缺，界面按缺哪一栏决定画几栏 */
export interface ConflictSides {
  /** 共同祖先 */
  base?: StageContent;
  /** 我方 = HEAD */
  ours?: StageContent;
  /** 对方 = 被合进来的那一支 */
  theirs?: StageContent;
  binary: boolean;
}

/** 一个未合并条目 */
export interface Conflict {
  path: string;
  /** porcelain v1 的两位状态，`UU` / `UD` / `DU` / `AA` */
  status: string;
  kind: ConflictKind;
  /** `kind` 的中文说法，直接显示 */
  label: string;
  /**
   * 能不能逐块合并。**用这个，不要从 `sides` 反推**——Rust 侧是看过索引里三个
   * stage 才得出的结论，界面自己猜会在改删、子模块这类三栏不全的情形下猜错，
   * 然后开出一个拼不出正确结果的合并区。
   */
  threeWay: boolean;
  /** 只能选一边（`threeWay` 的反面，一起给是为了界面不必自己取反） */
  pickSideOnly: boolean;
  /** 双改名时对端的路径 */
  otherPath?: string;
  /** 双改名时的原路径（stage 1 所在的老名字） */
  renameFrom?: string;
  /** 工作区里那份带 `<<<<<<<` 标记的草稿 */
  worktreeText?: string;
  sides: ConflictSides;
}

/** 续跑的结果。`finished` 为 false 时说明下一个提交又冲突了，中断态还在 */
export interface Continued {
  backupRef: string;
  headBefore: string | null;
  headAfter: string | null;
  journalId: number;
  finished: boolean;
  /** 还停在哪一种中断态上 */
  stillInterrupted: "none" | "merge" | "rebase" | "cherryPick" | "revert";
  /** 变基时被变基的分支 */
  branch: string | null;
}

export function conflictList(repoId: number) {
  return call<Conflict[]>("conflict_list", { id: repoId });
}

/** 逐块合并里一个块的性质 */
export type MergeBlockKind = "unchanged" | "ours" | "theirs" | "both" | "conflict";

/**
 * 三方合并的一个块，对应 Rust 侧 `git::conflict::MergeBlock`。
 * `ours` / `theirs` 是这一块在两侧的正文，行号是 0 基半开区间。
 */
export interface MergeBlock {
  id: number;
  kind: MergeBlockKind;
  ours: string;
  theirs: string;
  oursStart: number;
  oursEnd: number;
  theirsStart: number;
  theirsEnd: number;
  baseStart: number;
  baseEnd: number;
}

/** 解决方式：直接选一边，或交回一份拼好的完整正文 */
export type ResolutionChoice =
  | { how: "ours" }
  | { how: "theirs" }
  | { how: "text"; text: string };

/** 一次解决 / 还原之后带回来的最新状态 */
export interface ResolvedConflict extends Outcome {
  remaining: number;
  conflicts: Conflict[];
}

/** 一个文件的逐块合并数据。只对 `threeWay` 的冲突有意义 */
export function conflictBlocks(repoId: number, path: string, ignoreWhiteSpace = false) {
  return call<MergeBlock[]>("conflict_blocks", { id: repoId, path, ignoreWhiteSpace });
}

/** 工作区里这个冲突文件当前内容的哈希；文件不存在（被外部删了）为 null */
export function conflictWorktreeHash(repoId: number, path: string) {
  return call<string | null>("conflict_worktree_hash", { id: repoId, path });
}

/** 读工作区当前文件内容（外部改过文件后，把外部内容载入结果编辑器） */
export function conflictWorktreeContent(repoId: number, path: string) {
  return call<string | null>("conflict_worktree_content", { id: repoId, path });
}

/** 写回一份正文并标记已解决（`git add`）。逐块拼好的结果走这里 */
export function conflictResolve(repoId: number, path: string, choice: ResolutionChoice) {
  return call<ResolvedConflict>("conflict_resolve", { id: repoId, path, how: choice });
}

/** 改删 / 删改冲突里接受删除那一方 */
export function conflictAcceptDeletion(repoId: number, path: string) {
  return call<ResolvedConflict>("conflict_accept_deletion", { id: repoId, path });
}

/** 只写工作区草稿，不标记已解决（保存并关闭） */
export function conflictSaveDraft(repoId: number, path: string, text: string) {
  return call<void>("conflict_save_draft", { id: repoId, path, text });
}

/** 只标已解决（`git add -A -- path`），不改正文：外部编辑器改完后走这条 */
export function conflictMarkResolved(repoId: number, path: string) {
  return call<ResolvedConflict>("conflict_mark_resolved", { id: repoId, path });
}

/** 还原冲突解决：按索引里的三个 stage 重写工作区草稿 */
export function conflictReset(repoId: number, path: string) {
  return call<ResolvedConflict>("conflict_reset", { id: repoId, path });
}

/** 把已经解决（git add 过）的文件退回未解决：恢复索引三方版本与冲突草稿 */
export function conflictUndoResolve(repoId: number, path: string) {
  return call<ResolvedConflict>("conflict_undo_resolve", { id: repoId, path });
}

/**
 * 全部标记完之后续跑。
 *
 * 不是 `finished` 不代表出错：下一个提交也可能冲突，那时要接着解。
 */
export function conflictContinue(repoId: number, message: string | null = null) {
  return call<Continued>("conflict_continue", { id: repoId, message });
}

/** 远程命令的进度事件名，与 Rust 侧 `commands::write::SYNC_PROGRESS_EVENT` 一致 */
export const SYNC_PROGRESS_EVENT = "sync-progress";

export interface SyncProgress {
  repoId: number;
  action: string;
  line: string;
}