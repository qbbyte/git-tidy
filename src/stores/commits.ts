import { computed, ref, shallowRef, triggerRef } from "vue";
import { acceptHMRUpdate, defineStore } from "pinia";
import { GitTidyError } from "@/api/client";
import {
  fetchGraph,
  filterIsEmpty,
  listCommits,
  type Commit,
  type CommitFilter,
  type GraphRow,
} from "@/api/commit";

/** 与需求五第 9 条一致：一次 200 条，禁止全量拉取 */
const PAGE_SIZE = 200;
const IPC_TIMEOUT_MS = 12_000;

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
  /**
   * 解析层筛选扫到上限时 Rust 会置位：这时"共 N 条"与实得条数可能对不上，
   * 界面必须写明"只扫了前一段"，不能让人以为那就是全部。
   */
  const truncated = ref(false);
  /**
   * 分页到底的可靠闸门：某次返回的行数不足一页，就说明后面没有更多了。
   * 不能只信 total——total 是 git 数出来的总数，分段扫描(truncated)或分页边界
   * 都可能让它比实际能拿到的多，那时末段会一直返回空页，触底监听无限
   * 触发 loadMore，底部 spinner 转个不停。这个标志兜住这种死循环。
   */
  const reachedEnd = ref(false);

  /**
   * 当前筛选条件（§7.7）。它同时喂给列表和图两次 IPC——两边必须用同一份，
   * 否则会拿到未筛选那份列表配筛选那份泳道，行对不上。
   */
  const filter = ref<CommitFilter>({});
  const filtering = computed(() => !filterIsEmpty(filter.value));

  /**
   * 图列状态。这里的行号是"当前这次 HEAD 遍历"里的位置，不是仓库全历史的绝对位置：
   * 提交或克隆补全之后老行可能整个从 HEAD 上消失（被砍掉、或不再可达），而 sha 不会重用，
   * 旧行删掉后新行会从 0 开始重排，下标照样撞车。所以每次重新载入列表就整批作废，
   * 作废的判据是 generation 计数，不是 sha。
   */
  const graphRows = shallowRef(new Map<string, GraphRow>());
  const graphGeneration = ref(0);
  const graphLanes = ref(0);
  const graphReady = ref(false);
  const graphError = ref<GitTidyError | null>(null);
  const graphOutstanding = ref(0);

  const loadedAll = computed(() => reachedEnd.value || commits.value.length >= total.value);
  const graphLoading = computed(() => graphOutstanding.value > 0);

  /** 渲染期读 graphRows.value，所以整批 set 完要 triggerRef 通知一次 */
  function rowFor(sha: string): GraphRow | undefined {
    return graphRows.value.get(sha);
  }

  let requestSeq = 0;

  async function fetchPage(repoId: number, skip: number, replace: boolean) {
    const mySeq = ++requestSeq;
    loading.value = true;
    error.value = null;
    if (replace) {
      graphRows.value = new Map();
      graphGeneration.value += 1;
      graphLanes.value = 0;
      graphReady.value = false;
      graphError.value = null;
      reachedEnd.value = false;
    }
    // 两次 IPC 各拿一份快照：期间用户又改了筛选条件的话，发出去的是旧条件，
    // 结果落地时靠下面的请求序号 / 条件比对丢掉
    const shot = { ...filter.value };
    try {
      const page = await withTimeout(
        listCommits(repoId, skip, PAGE_SIZE, shot, replace),
        IPC_TIMEOUT_MS,
      );
      if (mySeq !== requestSeq || !sameFilter(shot, filter.value)) return;
      commits.value = replace ? page.commits : commits.value.concat(page.commits);
      triggerRef(commits);
      total.value = page.total;
      truncated.value = page.truncated ?? false;
      // 末段不足一页即视为到底：total 可能比实际能拿到的多（见 reachedEnd 注释），
      // 只靠 total 比对会让触底监听在空页上无限翻页、spinner 一直转。
      if (page.commits.length < PAGE_SIZE) reachedEnd.value = true;
      // 图列跟列表要同一扇窗口，所以放在列表落地之后发：本页实际有几行就取几行。
      // 这一步不 await：图那一层要读的比这一页多得多，让它自己到齐。
      loadGraphWindow(repoId, skip, page.commits.length, shot);
    } catch (err) {
      if (mySeq !== requestSeq || !sameFilter(shot, filter.value)) return;
      error.value =
        err instanceof GitTidyError ? err : new GitTidyError("unknown", String(err));
    } finally {
      // 只有最新那次请求能关 loading：并发的旧请求先收尾时若把 loading 关掉，
      // 触底监听会趁新请求还在飞时再发一页，结果互相覆盖、状态行一直转。
      if (mySeq === requestSeq) loading.value = false;
    }
  }

  /** 换仓库时先清空，否则新仓库的第一页会追加到上一个仓库的记录后面 */
  function open(repoId: number) {
    commits.value = [];
    triggerRef(commits);
    total.value = 0;
    return fetchPage(repoId, 0, true);
  }

  function loadMore(repoId: number, force = false) {
    if (loading.value || loadedAll.value || (!force && error.value !== null)) {
      return Promise.resolve();
    }
    return fetchPage(repoId, commits.value.length, false);
  }

  /**
   * 换筛选条件：整批重取。**图也一起作废重算**——可见集合变了，泳道就得按新集合算，
   * 而列宽是"整条历史的最宽值"，所以第一扇窗口落地之前图列不画（§7.2 的老规矩不变）。
   */
  function applyFilter(repoId: number, next: CommitFilter) {
    filter.value = next;
    commits.value = [];
    triggerRef(commits);
    total.value = 0;
    return fetchPage(repoId, 0, true);
  }

  function clearFilter(repoId: number) {
    return applyFilter(repoId, {});
  }

  async function loadGraphWindow(
    repoId: number,
    skip: number,
    count: number,
    shot: CommitFilter,
  ) {
    if (count <= 0) return;
    const myGeneration = graphGeneration.value;
    graphOutstanding.value += 1;
    try {
      const window = await withTimeout(fetchGraph(repoId, skip, count, shot), IPC_TIMEOUT_MS);
      if (myGeneration !== graphGeneration.value || !sameFilter(shot, filter.value)) return;
      for (const row of window.rows) graphRows.value.set(row.sha, row);
      triggerRef(graphRows);
      graphLanes.value = Math.max(graphLanes.value, window.lanes);
      // 列宽只在第一扇窗口定案后才对外给：给早了，后面的行会整体横移
      if (skip === 0) graphReady.value = true;
    } catch (err) {
      if (myGeneration !== graphGeneration.value) return;
      graphError.value =
        err instanceof GitTidyError ? err : new GitTidyError("unknown", String(err));
      // 失败也算定案：列表不该为了一个画不出来的图列一直等着
      if (skip === 0) graphReady.value = true;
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
    loadedAll,
    graphLanes,
    graphReady,
    graphLoading,
    graphError,
    rowFor,
    open,
    loadMore,
    applyFilter,
    clearFilter,
  };
});

/** 两份筛选条件是不是同一组：JSON 比一遍，顺序也算（Rust 侧按顺序组参数） */
function sameFilter(a: CommitFilter, b: CommitFilter): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

// dev 下编辑本文件时，让已经建出来的 store 实例换上新 action。
// 没有这段，改完 store 不刷新窗口就会撞上 "xxx is not a function"：
// Vite 只替换了模块，Pinia 缓存的还是旧定义产出的那个实例。
if (import.meta.hot) {
  import.meta.hot.accept(acceptHMRUpdate(useCommitStore, import.meta.hot));
}
