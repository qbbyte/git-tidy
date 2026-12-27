import { computed, reactive, watch } from "vue";
import { acceptHMRUpdate, defineStore } from "pinia";
import { remoteFetchBg } from "@/api/write";
import { useReposStore } from "@/stores/repos";
import { usePrefsStore } from "@/stores/prefs";
import { useWriteStore } from "@/stores/write";
import { useCommitStore } from "@/stores/commits";

/**
 * 后台自动抓取（对齐 IDEA 的后台 fetch）。
 *
 * IDEA 的日志能直接看到远程新提交，不是因为它不拉取，而是它在后台定时执行
 * `git fetch`（只更新 `refs/remotes/*`，不碰本地分支和工作区）。这里做同一件事：
 * - 打开 / 切换仓库时抓一次
 * - 窗口回到前台时抓一次（节流，避免频繁切窗口打爆远程）
 * - 定时抓一次（间隔读偏好 `fetchIntervalMin`，默认 5 分钟）
 * - 只有远程引用真的变了才重读引用、状态与提交列表
 *
 * 失败不弹 toast（后台任务不该打断人），但按仓库记下最近一次的结果：
 * 顶栏「拉取」的悬停提示会显示上次抓取时间或失败原因，凭据过期时不至于毫无察觉。
 * 手动抓取 / 推送 / 提交进行中（`writes.busy` / `syncAction`）时跳过，避免和用户操作抢锁。
 */
const MIN_GAP_MS = 60_000;
const FOCUS_THROTTLE_MS = 30_000;
const MAX_ERROR_CHARS = 120;

export interface AutoFetchState {
  /** 最近一次尝试的时间（毫秒时间戳） */
  at: number;
  ok: boolean;
  changed: boolean;
  error: string | null;
}

export const useAutoFetchStore = defineStore("autoFetch", () => {
  const repos = useReposStore();
  const prefs = usePrefsStore();
  const writes = useWriteStore();
  const commits = useCommitStore();

  /** 正在抓取的仓库 id（按仓库记，A 卡住不挡 B） */
  const runningIds = reactive(new Set<number>());
  /** 每个仓库最近一次抓取结果：切仓库后提示跟着当前仓库走 */
  const states = reactive(new Map<number, AutoFetchState>());

  let timer: ReturnType<typeof setInterval> | undefined;
  const inFlight = new Set<number>();
  let lastFocusAt = 0;
  let started = false;
  const lastAttemptByRepo = new Map<number, number>();
  const stops: Array<() => void> = [];

  const enabled = () => prefs.prefs?.autoFetch ?? true;
  const intervalMs = () => Math.max(1, prefs.prefs?.fetchIntervalMin ?? 5) * 60_000;

  const running = computed(
    () => repos.currentId !== null && runningIds.has(repos.currentId),
  );

  const lastState = computed<AutoFetchState | null>(() => {
    const id = repos.currentId;
    return id === null ? null : states.get(id) ?? null;
  });

  /**
   * `fromFocus` 为真时由这里更新焦点节流时间：只有在真正发起抓取时才算数，
   * 否则因 `writes.busy` 等被跳过也会白白吃掉 30 秒。
   */
  async function runNow(force = false, fromFocus = false) {
    if (!enabled()) return;
    const id = repos.currentId;
    if (id === null || repos.current?.kind !== "worktree") return;
    if (writes.busy || writes.syncAction) return;
    if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
    if (inFlight.has(id)) return;
    const now = Date.now();
    const last = lastAttemptByRepo.get(id) ?? 0;
    if (!force && now - last < MIN_GAP_MS) return;
    lastAttemptByRepo.set(id, now);
    if (fromFocus) lastFocusAt = now;
    inFlight.add(id);
    runningIds.add(id);
    try {
      // 远程交给 Rust 的 resolve_remote 选（当前分支上游远程 > origin > 第一个远程）：
      // 前端从 refs 猜有两个坑——切仓库瞬间 refs 还是上一个仓库的，多远程时又会按字母序抓错
      const result = await remoteFetchBg(id, null);
      states.set(id, { at: Date.now(), ok: true, changed: result.changed, error: null });
      if (!result.changed || repos.currentId !== id) return;
      await repos.refreshRefs();
      await repos.refreshStatus();
      if (repos.currentId !== id) return;
      await commits.reload(id);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      const short =
        message.length > MAX_ERROR_CHARS ? `${message.slice(0, MAX_ERROR_CHARS)}…` : message;
      states.set(id, { at: Date.now(), ok: false, changed: false, error: short || null });
    } finally {
      inFlight.delete(id);
      runningIds.delete(id);
    }
  }

  function restartTimer() {
    if (timer !== undefined) {
      clearInterval(timer);
      timer = undefined;
    }
    if (!started || !enabled()) return;
    timer = setInterval(() => void runNow(), intervalMs());
  }

  function onFocus() {
    if (Date.now() - lastFocusAt < FOCUS_THROTTLE_MS) return;
    void runNow(false, true);
  }

  function onVisibility() {
    if (document.visibilityState === "visible") onFocus();
  }

  function start() {
    if (started) return;
    started = true;
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibility);
    stops.push(
      // 等切换流程走完（refs/状态都读完了）再抓：否则 pick 远程、判 kind 都可能读到旧值
      watch(
        () => (repos.switching ? null : repos.currentId),
        (id) => {
          if (id !== null) void runNow();
        },
      ),
      watch(
        () => prefs.prefs?.autoFetch,
        () => restartTimer(),
      ),
      watch(
        () => prefs.prefs?.fetchIntervalMin,
        () => restartTimer(),
      ),
    );
    if (repos.currentId !== null && !repos.switching) void runNow();
    restartTimer();
  }

  function stop() {
    if (!started) return;
    started = false;
    window.removeEventListener("focus", onFocus);
    document.removeEventListener("visibilitychange", onVisibility);
    for (const release of stops.splice(0)) release();
    if (timer !== undefined) {
      clearInterval(timer);
      timer = undefined;
    }
  }

  /** 顶栏提示用：当前仓库最近一次尝试的时间，例如「14:32」 */
  const lastAtLabel = computed(() => {
    const at = lastState.value?.at;
    if (at === undefined) return null;
    return new Date(at).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
  });

  return { running, lastState, lastAtLabel, runNow, start, stop };
});

if (import.meta.hot) {
  import.meta.hot.accept(acceptHMRUpdate(useAutoFetchStore, import.meta.hot));
}
