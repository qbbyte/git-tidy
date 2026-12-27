import { computed, ref, shallowRef, triggerRef } from "vue";
import { acceptHMRUpdate, defineStore } from "pinia";
import { GitTidyError } from "@/api/client";
import {
  fetchGraph,
  filterIsEmpty,
  listAllCommits,
  type Commit,
  type CommitFilter,
  type GraphRow,
} from "@/api/commit";

const IPC_TIMEOUT_MS = 12_000;
const GRAPH_TIMEOUT_MS = 30_000;

function withTimeout<T>(promise: Promise<T>, ms: number): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new GitTidyError("command_timeout", `读取提交数据超时（${ms / 1000} 秒），请重试`));
    }, ms);
    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (err) => {
        clearTimeout(timer);
        reject(err);
      },
    );
  });
}

export const useCommitStore = defineStore("commits", () => {
  const commits = shallowRef<Commit[]>([]);
  const total = ref(0);
  const loading = ref(false);
  const error = ref<GitTidyError | null>(null);
  /** 列表与图都只取最近 MAX_HISTORY 条：超了要明说，不能让人以为看到了全量 */
  const truncated = ref(false);
  const filter = ref<CommitFilter>({ allBranches: true });
  const filtering = computed(() => !filterIsEmpty(filter.value));

  const graphRows = shallowRef(new Map<string, GraphRow>());
  const graphGeneration = ref(0);
  const graphLanes = ref(0);
  const graphReady = ref(false);
  const graphError = ref<GitTidyError | null>(null);
  const graphOutstanding = ref(0);

  const graphLoading = computed(() => graphOutstanding.value > 0);

  function rowFor(sha: string): GraphRow | undefined {
    return graphRows.value.get(sha);
  }

  let requestSeq = 0;

  async function loadAll(repoId: number) {
    const mySeq = ++requestSeq;
    loading.value = true;
    error.value = null;
    truncated.value = false;
    graphRows.value = new Map();
    graphGeneration.value += 1;
    graphLanes.value = 0;
    graphReady.value = false;
    graphError.value = null;

    const shot = { ...filter.value };
    try {
      const page = await withTimeout(listAllCommits(repoId, shot, true), IPC_TIMEOUT_MS);
      if (mySeq !== requestSeq || !sameFilter(shot, filter.value)) return;
      commits.value = page.commits;
      triggerRef(commits);
      total.value = page.total;
      truncated.value = page.truncated ?? false;
      loadGraphWindow(repoId, page.commits.length, shot);
    } catch (err) {
      if (mySeq !== requestSeq || !sameFilter(shot, filter.value)) return;
      error.value =
        err instanceof GitTidyError ? err : new GitTidyError("unknown", String(err));
    } finally {
      if (mySeq === requestSeq) loading.value = false;
    }
  }

  function open(repoId: number) {
    commits.value = [];
    triggerRef(commits);
    total.value = 0;
    return loadAll(repoId);
  }

  /**
   * 后台刷新（自动抓取后）用：不清空旧列表，新数据回来再替换。
   * `open` 会先把 commits 置空，放在定时任务里会让列表闪一下空白。
   */
  function reload(repoId: number) {
    return loadAll(repoId);
  }

  function applyFilter(repoId: number, next: CommitFilter) {
    filter.value = next;
    commits.value = [];
    triggerRef(commits);
    total.value = 0;
    return loadAll(repoId);
  }

  function clearFilter(repoId: number) {
    // 清空筛选回到默认视图（所有分支），不是退回只看 HEAD
    return applyFilter(repoId, { allBranches: true });
  }

  async function loadGraphWindow(repoId: number, count: number, shot: CommitFilter) {
    if (count <= 0) {
      graphReady.value = true;
      return;
    }
    const myGeneration = graphGeneration.value;
    graphOutstanding.value += 1;
    try {
      const window = await withTimeout(fetchGraph(repoId, 0, count, shot), GRAPH_TIMEOUT_MS);
      if (myGeneration !== graphGeneration.value || !sameFilter(shot, filter.value)) return;
      for (const row of window.rows) graphRows.value.set(row.sha, row);
      triggerRef(graphRows);
      graphLanes.value = Math.max(graphLanes.value, window.lanes);
      graphReady.value = true;
    } catch (err) {
      if (myGeneration !== graphGeneration.value) return;
      graphError.value =
        err instanceof GitTidyError ? err : new GitTidyError("unknown", String(err));
      graphReady.value = true;
    } finally {
      graphOutstanding.value -= 1;
    }
  }

  return {
    commits,
    total,
    loading,
    error,
    truncated,
    filter,
    filtering,
    graphLanes,
    graphReady,
    graphLoading,
    graphError,
    rowFor,
    open,
    reload,
    applyFilter,
    clearFilter,
  };
});

function sameFilter(a: CommitFilter, b: CommitFilter): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

if (import.meta.hot) {
  import.meta.hot.accept(acceptHMRUpdate(useCommitStore, import.meta.hot));
}
