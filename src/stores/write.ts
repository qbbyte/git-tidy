import { listen } from "@tauri-apps/api/event";
import { computed, ref, shallowRef } from "vue";
import { acceptHMRUpdate, defineStore } from "pinia";
import { GitTidyError, wrapError } from "@/api/client";
import {
  abortOperation,
  branchCreate,
  branchDelete,
  branchDeletable,
  branchRename,
  branchSwitch,
  cherryPick,
  conflictAcceptDeletion,
  conflictContinue,
  conflictList,
  conflictMarkResolved,
  conflictReset,
  conflictResolve,
  conflictSaveDraft,
  conflictUndoResolve,
  remoteDeleteBranch,
  remoteFetch,
  remotePull,
  remotePush,
  remotePushTag,
  resetTo,
  revertCommit,
  tagCreate,
  tagDelete,
  upstreamSet,
  SYNC_PROGRESS_EVENT,
  type Conflict,
  type Deletable,
  type Outcome,
  type ResolutionChoice,
  type ResolvedConflict,
  type SyncProgress,
} from "@/api/write";
import { useReposStore } from "@/stores/repos";
import { usePrefsStore } from "@/stores/prefs";

/**
 * 写操作的状态层（M2）。
 *
 * 三件事都在这里收口，别处不直接调 IPC：
 * - 一次只跑一个写操作（`busy`）：并发点两次"删分支"的结果没人能预测；
 * - 每次写完重读仓库信息、引用与待提交文件（HEAD 与工作区都可能变了）；
 * - 写操作日志与撤销跟写操作一起刷新——"撤销上一步"必须在操作之后立刻可用。
 */
export const useWriteStore = defineStore("write", () => {
  /** 拉取策略的默认值来自个人偏好，所以这个 store 也读偏好 */
  const prefsStore = usePrefsStore();
  const repos = useReposStore();

  const busy = ref(false);
  const error = ref<GitTidyError | null>(null);
  /** 最近一次写操作的还原 ref。界面上要一直显示：这是"怎么回去"的答案 */
  const lastBackupRef = ref<string | null>(null);

  /** 未合并文件。空数组 = 没有冲突，不是"没读"（§7.13） */
  const conflicts = shallowRef<Conflict[]>([]);
  /** 远程命令的逐行输出，最近几条。界面上当进度条文本显示 */
  const syncLines = ref<string[]>([]);
  const syncAction = ref<string | null>(null);
  /** 删分支前查到的"会丢多少" */
  const deletable = shallowRef<Record<string, Deletable>>({});

  /**
   * 中断态下能做的事只有一件：退回（§3 的 M2 边界）。
   * 切换仓库期间也全关：此刻界面挂的还是上一个仓库的快照，动了就会操作错仓库。
   */
  const canWrite = computed(() => repos.canCommit && !repos.interrupted && !repos.switching);

  /** 有没有没解决的冲突。界面据此把「续跑」以外的写入口全禁掉 */
  const hasConflicts = computed(() => conflicts.value.length > 0);

  async function run<T>(task: () => Promise<T>): Promise<T | null> {
    busy.value = true;
    error.value = null;
    try {
      const done = await task();
      await refreshAfterWrite();
      return done;
    } catch (err) {
      error.value = wrapError(err);
      return null;
    } finally {
      busy.value = false;
    }
  }

  /** 写操作之后：仓库信息、引用、中断态都要跟上，否则界面摆的是过期状态 */
  async function refreshAfterWrite() {
    await repos.refreshAll();
    await loadConflicts();
  }

  /** 乐观并发的判据：界面加载时的 HEAD。空仓库与没加载过时传 null（不校验）。 */
  function expectedHead(): string | null {
    return repos.info?.headCommit ?? null;
  }

  /** 读未合并文件。这条只在中断态里有东西，读不到就当没有——
   *  正常仓库里 `ls-files -u` 是空的，treeless 仓库上则是这条命令直接失败 */
  async function loadConflicts() {
    const id = repos.currentId;
    if (id === null || !repos.canCommit) {
      conflicts.value = [];
      return;
    }
    try {
      conflicts.value = await conflictList(id);
    } catch {
      conflicts.value = [];
    }
  }

  /** 换仓库时把列表清掉：上一个仓库的冲突挂在界面上会误导 */
  function clearForRepo() {
    conflicts.value = [];
    deletable.value = {};
    lastBackupRef.value = null;
    syncLines.value = [];
    syncAction.value = null;
  }

  async function loadAll() {
    await loadConflicts();
  }

  /** 记住一次写操作的还原 ref */
  function remember(outcome: Outcome | null) {
    lastBackupRef.value = outcome?.backupRef ?? null;
  }

  function requireId(): number | null {
    const id = repos.currentId;
    if (id === null) {
      error.value = new GitTidyError("no_repo", "还没有打开仓库");
      return null;
    }
    return id;
  }

  // ---------------------------------------------------------------- 分支与标签

  async function createBranch(name: string, start: string | null, switchToIt: boolean) {
    const id = requireId();
    if (id === null) return null;
    const outcome = await run(() => branchCreate(id, name, start, switchToIt, expectedHead()));
    remember(outcome);
    return outcome;
  }

  async function switchBranch(name: string, create: boolean, start: string | null = null) {
    const id = requireId();
    if (id === null) return null;
    const outcome = await run(() => branchSwitch(id, name, create, start, expectedHead()));
    remember(outcome);
    return outcome;
  }

  async function renameBranch(from: string, to: string) {
    const id = requireId();
    if (id === null) return null;
    return run(() => branchRename(id, from, to));
  }

  /** 删分支。先查未合并提交数，界面据此决定要不要 `-D` 二次确认（§7.10）。 */
  async function deleteBranch(name: string, force: boolean) {
    const id = requireId();
    if (id === null) return null;
    const outcome = await run(() => branchDelete(id, name, force));
    if (outcome !== null) delete deletable.value[name];
    return outcome;
  }

  async function probeDeletable(name: string) {
    const id = requireId();
    if (id === null) return null;
    try {
      const probe = await branchDeletable(id, name);
      deletable.value = { ...deletable.value, [name]: probe };
      return probe;
    } catch (err) {
      error.value = wrapError(err);
      return null;
    }
  }

  async function setUpstream(name: string, upstream: string | null) {
    const id = requireId();
    if (id === null) return null;
    return run(() => upstreamSet(id, name, upstream));
  }

  async function createTag(name: string, message: string | null) {
    const id = requireId();
    if (id === null) return null;
    return run(() => tagCreate(id, name, message));
  }

  async function deleteTag(name: string) {
    const id = requireId();
    if (id === null) return null;
    return run(() => tagDelete(id, name));
  }

  // ---------------------------------------------------------------- 摘取 / 回滚 / 复位

  async function pick(sha: string, recordSource = true) {
    const id = requireId();
    if (id === null) return null;
    return run(() => cherryPick(id, [sha], recordSource, expectedHead()));
  }

  /** 回滚。合并提交必须显式给主线号（`mainline`），界面不给默认值（§7.11） */
  async function revert(sha: string, mainline: number | null) {
    const id = requireId();
    if (id === null) return null;
    return run(() => revertCommit(id, sha, mainline, expectedHead()));
  }

  async function reset(mode: "soft" | "mixed" | "hard", target: string) {
    const id = requireId();
    if (id === null) return null;
    return run(() => resetTo(id, mode, target, expectedHead()));
  }

  /** 中断态的一键退回。M2 只给这一条，不给逐块解决（§3） */
  async function abort() {
    const id = requireId();
    if (id === null) return null;
    return run(() => abortOperation(id));
  }

  // ---------------------------------------------------------------- 冲突解决器（§7.13）

  /**
   * 续跑收尾。
   *
   * `finished` 为 false 不是失败：下一个提交也冲突了，中断态还在，界面要接着显示剩余卡片。
   */
  async function continueOperation(message: string | null = null) {
    const id = requireId();
    if (id === null) return null;
    const outcome = await run(() => conflictContinue(id, message));
    remember(outcome);
    return outcome;
  }

  /**
   * 解决类写操作的公共外壳：返回结果里已经带着最新冲突列表，直接覆盖本地，不必再拉一次。
   * 仍要刷新仓库状态——文件被 `git add` 之后工作区列表就变了。
   */
  async function conflictRun(task: () => Promise<ResolvedConflict>): Promise<ResolvedConflict | null> {
    busy.value = true;
    error.value = null;
    try {
      const done = await task();
      conflicts.value = done.conflicts;
      remember(done);
      await repos.refreshAll();
      return done;
    } catch (err) {
      error.value = wrapError(err);
      return null;
    } finally {
      busy.value = false;
    }
  }

  async function resolveConflict(path: string, choice: ResolutionChoice) {
    const id = requireId();
    if (id === null) return null;
    return conflictRun(() => conflictResolve(id, path, choice));
  }

  async function acceptConflictDeletion(path: string) {
    const id = requireId();
    if (id === null) return null;
    return conflictRun(() => conflictAcceptDeletion(id, path));
  }

  async function resetConflict(path: string) {
    const id = requireId();
    if (id === null) return null;
    return conflictRun(() => conflictReset(id, path));
  }

  /** 把已解决（git add 过）的文件退回未解决；快照只在当次中断里有效 */
  async function undoResolvedConflict(path: string) {
    const id = requireId();
    if (id === null) return null;
    return conflictRun(() => conflictUndoResolve(id, path));
  }

  /** 外部编辑器改完后只做 `git add -A -- path`，不改写正文 */
  async function markResolvedConflict(path: string) {
    const id = requireId();
    if (id === null) return null;
    return conflictRun(() => conflictMarkResolved(id, path));
  }

  /** 保存草稿不改冲突列表也不改 git 状态，只写工作区；成功返回 true */
  async function saveConflictDraft(path: string, text: string): Promise<boolean> {
    const id = requireId();
    if (id === null) return false;
    error.value = null;
    try {
      await conflictSaveDraft(id, path, text);
      return true;
    } catch (err) {
      error.value = wrapError(err);
      return false;
    }
  }

  // ---------------------------------------------------------------- 远程

  async function fetch(remote: string | null = null) {
    const id = requireId();
    if (id === null) return null;
    syncLines.value = [];
    syncAction.value = "fetch";
    try {
      return await remoteFetch(id, remote);
    } catch (err) {
      error.value = wrapError(err);
      return null;
    } finally {
      syncAction.value = null;
      await repos.refreshRefs();
    }
  }

  /**
   * 拉取。`strategy` 不传就用个人偏好里的拉取策略（设置页可改，默认只快进）。
   * 界面上仍然可以临时换一次——所以“默认”与“本次”得分得开，不能写成同一个字段。
   */
  async function pull(
    remote: string | null = null,
    strategy?: "ff_only" | "rebase" | "merge",
  ) {
    const id = requireId();
    if (id === null) return null;
    const chosen = strategy ?? prefsStore.prefs?.pullStrategy ?? "ff_only";
    syncLines.value = [];
    syncAction.value = "pull";
    try {
      const outcome = await run(() => remotePull(id, remote, chosen, expectedHead()));
      return outcome;
    } finally {
      syncAction.value = null;
    }
  }

  async function push(remote: string, branch: string, setUpstream: boolean, forceWithLease = false) {
    const id = requireId();
    if (id === null) return null;
    syncLines.value = [];
    syncAction.value = "push";
    try {
      const report = await remotePush(id, remote, branch, setUpstream, forceWithLease);
      await repos.refreshRefs();
      return report;
    } catch (err) {
      error.value = wrapError(err);
      return null;
    } finally {
      syncAction.value = null;
    }
  }

  /**
   * 发布：先建附注标签，再把它推到远端。
   *
   * 两步分开、但收在一个方法里，是因为"标建好了没推上去"是个真实存在且必须能解释的
   * 中间态：下一步只要重试推送，标签不必重建。所以推送失败时返回 `{ tag, pushed: false }`
   * 而不是一句 null，界面才有东西可说。
   */
  async function publishTag(remote: string, name: string, message: string) {
    const id = requireId();
    if (id === null) return null;
    const created = await createTag(name, message);
    if (created === null) return null;
    syncLines.value = [];
    syncAction.value = "tag_push";
    try {
      const report = await remotePushTag(id, remote, name);
      await repos.refreshRefs();
      return { tag: name, pushed: true, report };
    } catch (err) {
      error.value = wrapError(err);
      return { tag: name, pushed: false, report: null };
    } finally {
      syncAction.value = null;
    }
  }

  /** 标签建好了但推送失败时的补救：只推标签，不再建一次 */
  async function pushTag(remote: string, name: string) {
    const id = requireId();
    if (id === null) return null;
    syncLines.value = [];
    syncAction.value = "tag_push";
    try {
      const report = await remotePushTag(id, remote, name);
      await repos.refreshRefs();
      return report;
    } catch (err) {
      error.value = wrapError(err);
      return null;
    } finally {
      syncAction.value = null;
    }
  }

  /** 删远程分支。属于远程写，确认强度按 §7.12：界面要求手输分支名 */
  async function deleteRemoteBranch(remote: string, branch: string) {
    const id = requireId();
    if (id === null) return null;
    syncLines.value = [];
    syncAction.value = "delete_remote_branch";
    try {
      const report = await remoteDeleteBranch(id, remote, branch);
      await repos.refreshRefs();
      return report;
    } catch (err) {
      error.value = wrapError(err);
      return null;
    } finally {
      syncAction.value = null;
    }
  }

  /**
   * 订阅远程命令的进度。返回取消订阅函数。
   *
   * 必须在命令发出**之前**挂上：fetch 的头几行进度可能在 promise 落地前就到了。
   */
  async function watchProgress() {
    return listen<SyncProgress>(SYNC_PROGRESS_EVENT, (event) => {
      const payload = event.payload;
      if (payload.repoId !== repos.currentId) return;
      syncAction.value = payload.action;
      syncLines.value = [...syncLines.value.slice(-4), payload.line];
    });
  }

  return {
    busy,
    error,
    canWrite,
    hasConflicts,
    lastBackupRef,
    conflicts,
    deletable,
    syncLines,
    syncAction,
    loadAll,
    loadConflicts,
    clearForRepo,
    watchProgress,
    createBranch,
    switchBranch,
    renameBranch,
    deleteBranch,
    probeDeletable,
    setUpstream,
    createTag,
    deleteTag,
    publishTag,
    pushTag,
    pick,
    revert,
    reset,
    abort,
    continueOperation,
    resolveConflict,
    acceptConflictDeletion,
    resetConflict,
    undoResolvedConflict,
    markResolvedConflict,
    saveConflictDraft,
    fetch,
    pull,
    push,
    deleteRemoteBranch,
  };
});

// dev 下编辑本文件时，让已经建出来的 store 实例换上新 action。
// 没有这段，改完 store 不刷新窗口就会撞上 "xxx is not a function"：
// Vite 只替换了模块，Pinia 缓存的还是旧定义产出的那个实例。
if (import.meta.hot) {
  import.meta.hot.accept(acceptHMRUpdate(useWriteStore, import.meta.hot));
}
