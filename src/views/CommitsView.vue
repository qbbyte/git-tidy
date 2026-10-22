<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import dayjs from "dayjs";
import {
  NAlert,
  NButton,
  NDropdown,
  NEmpty,
  NSpace,
  NSpin,
  NTag,
  useDialog,
  useMessage,
  type DropdownOption,
} from "naive-ui";
import CommitGraphPanel from "@/components/CommitGraphPanel.vue";
import CommitDetail from "@/components/CommitDetail.vue";
import FilterBar from "@/components/FilterBar.vue";
import { useCommitStore } from "@/stores/commits";
import { useDetailStore } from "@/stores/detail";
import { useReposStore } from "@/stores/repos";
import { useWriteStore } from "@/stores/write";
import { specFor } from "@/api/spec";
import { usePrefsStore } from "@/stores/prefs";
import { usePaneDivider } from "@/composables/usePaneDivider";
import { useColumnResize } from "@/composables/useColumnResize";
import { isTypingTarget } from "@/shortcuts";
import type { Commit, CommitFilter, GraphRow } from "@/api/commit";

const repos = useReposStore();
const prefsStore = usePrefsStore();
const commitStore = useCommitStore();
const detail = useDetailStore();
const writes = useWriteStore();
const dialog = useDialog();
const message = useMessage();

const repoId = computed(() => repos.currentId);
const filterBar = ref<InstanceType<typeof FilterBar> | null>(null);

const prefs = computed(
  () =>
    prefsStore.prefs?.columns ?? { refs: true, author: true, time: true, sha: true },
);

const selectedCommit = computed(() => {
  const sha = detail.sha;
  if (sha === null) return null;
  return commitStore.commits.find((c) => c.id === sha) ?? detail.row;
});

const typeOptions = ref<string[]>([]);
const FALLBACK_TYPES = ["feat", "fix", "docs", "refactor", "style", "test", "perf", "build", "ci", "chore", "revert"];
const hasRows = computed(() => commitStore.commits.length > 0);
const LOAD_AHEAD_PX = 600;

function loadMore() {
  if (repoId.value !== null) commitStore.loadMore(repoId.value);
}

/** 唯一的滚动容器：分支图与提交列表共享，不需要手动同步滚动 */
const scrollEl = ref<HTMLElement | null>(null);

/**
 * 大仓库虚拟化的滚动窗口。分支图（CommitGraphPanel）拿到这两个值后只画可见行，
 * 不再随加载页数线性增长 SVG 节点；提交列表这边同样按它裁行（见 `visible`）。
 * 两个值都 null 时分支图退回全量渲染。
 * scrollTop 高频变化，用 rAF 节流到每帧一次，避免一帧内多次重算图元与渲染窗口。
 */
const scrollTop = ref(0);
const graphViewportHeight = ref<number | null>(null);
let scrollRaf = 0;
function scheduleScroll() {
  if (scrollRaf !== 0) return;
  scrollRaf = requestAnimationFrame(() => {
    scrollRaf = 0;
    const el = scrollEl.value;
    if (el) scrollTop.value = el.scrollTop;
  });
}
function measureViewport() {
  const el = scrollEl.value;
  if (el) graphViewportHeight.value = el.clientHeight;
}

/**
 * 提交列表的窗口化：只把「可视 ± OVERSCAN 行」放进 DOM，上下各垫一块等高占位把
 * 滚动条撑到全量高度——滚动条长度、分支图对齐都跟不裁剪时一模一样。
 *
 * 为什么不引 `n-virtual-list`：它要接管整块滚动容器，而这个滚动区是分支图与列表
 * 共享的（里面还混着 sticky 列头、分节标题、错误条），交出去就得把整块结构改成它
 * 要的形状。这里只需要裁行，不动结构，代价是窗口与滚动位置自己算（约 30 行）。
 *
 * 行高写死 36 而不是量：`.commit-row` 加了 `box-sizing: border-box`（含 1px 下边框），
 * 与分支图用的 `COMMIT_ROW_HEIGHT` 是同一个数——两边用同一个数才不会错行。
 */
const ROW_HEIGHT = 36;
/** 上下各多渲染几行：滚到边缘时新行已经画好了，不会先闪一段空白 */
const OVERSCAN = 8;

/**
 * 行区顶端相对滚动内容顶端的偏移：上面压着「传出的更改」分节标题与 sticky 列头，
 * 两者都会显隐，所以按 DOM 量，不按 CSS 推（推出来的数早晚会和样式改动脱节）。
 */
const rowsEl = ref<HTMLElement | null>(null);
const rowsTop = ref(0);
function measureRowsTop() {
  const el = rowsEl.value;
  const sc = scrollEl.value;
  if (!el || !sc) return;
  const next = el.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop;
  if (Math.abs(next - rowsTop.value) > 0.5) rowsTop.value = next;
}

function measure() {
  measureViewport();
  measureRowsTop();
}

/** 当前该渲染 [start, end) 这一段 */
const visible = computed(() => {
  const total = commitStore.commits.length;
  if (total === 0) return { start: 0, end: 0 };
  // 首帧还没量到视口高度时先按一屏的量给，别让用户先看见一段空白
  const height = graphViewportHeight.value ?? ROW_HEIGHT * 40;
  const from = scrollTop.value - rowsTop.value;
  const start = Math.max(0, Math.floor(from / ROW_HEIGHT) - OVERSCAN);
  const end = Math.min(total, Math.ceil((from + height) / ROW_HEIGHT) + OVERSCAN);
  return { start, end: Math.max(start, end) };
});
const padTop = computed(() => visible.value.start * ROW_HEIGHT);
const padBottom = computed(() =>
  Math.max(0, (commitStore.commits.length - visible.value.end) * ROW_HEIGHT),
);
const visibleCommits = computed(() =>
  commitStore.commits.slice(visible.value.start, visible.value.end),
);

/**
 * 把某一行滚进视口。窗口化之后这是必须的：不在窗口里的行根本没进 DOM，
 * 不滚就永远看不见（顺带补上原先键盘导航就缺的"选中即滚动"）。
 */
function revealIndex(index: number) {
  const el = scrollEl.value;
  if (!el || index < 0) return;
  const top = rowsTop.value + index * ROW_HEIGHT;
  const bottom = top + ROW_HEIGHT;
  if (top < el.scrollTop) el.scrollTop = top;
  else if (bottom > el.scrollTop + el.clientHeight) el.scrollTop = bottom - el.clientHeight;
  // 同步更新窗口：等 scroll 事件那一帧才更新的话，按方向键会先闪一下空白
  scrollTop.value = el.scrollTop;
}

/** 换仓库 / 换分支 / 换筛选：列表整个重来，滚动位置与窗口一起归零 */
function resetScroll() {
  const el = scrollEl.value;
  if (el) el.scrollTop = 0;
  scrollTop.value = 0;
}

function onScroll() {
  const el = scrollEl.value;
  if (!el) return;
  scheduleScroll();
  if (el.scrollHeight - el.scrollTop - el.clientHeight > LOAD_AHEAD_PX) return;
  loadMore();
}

function pick(sha: string) {
  const commit = commitStore.commits.find((c) => c.id === sha) ?? null;
  if (detail.sha === sha) { detail.close(); return; }
  if (repoId.value === null) return;
  void detail.open(repoId.value, sha, commit);
}

/** 提交列表的列定义——主体列 flex 占满，其余列可拖拽调宽 */
const columns = useColumnResize("history", [
  { key: "subject", defaultWidth: 0, minWidth: 0, flex: true },
  { key: "sha", defaultWidth: 80, minWidth: 50 },
  { key: "author", defaultWidth: 100, minWidth: 50 },
  { key: "time", defaultWidth: 120, minWidth: 60 },
]);

const gridCols = computed(() => columns.gridTemplate());

/** 详情栏的分栏宽度 */
const splitContainer = ref<HTMLElement | null>(null);
const divider = usePaneDivider({
  container: splitContainer,
  storageKey: "git-tidy:history:detail",
  fallback: 0.4,
  min: 0.2,
  max: 0.6,
  unit: "ratio",
  containerMinWidth: 400,
});
const showDetail = computed(() => detail.sha !== null);

const outgoingBranch = computed(() => repos.repoState?.branch ?? null);
const firstUnpushedIndex = computed(() =>
  commitStore.commits.findIndex((c) => c.unpushed),
);

const TYPE_COLORS: Record<string, "success" | "error" | "warning" | "info"> = {
  feat: "success", fix: "error", perf: "warning", refactor: "warning",
  docs: "info", test: "info", build: "info", ci: "info",
};
function typeColor(commit: Commit) {
  return commit.commitType ? (TYPE_COLORS[commit.commitType] ?? "default") : "default";
}
function typeLabel(commit: Commit) {
  return commit.commitType ?? "非规范";
}

/* ---- 键盘导航 ---- */
const selectedIndex = computed(() => {
  const sha = detail.sha;
  if (sha === null) return -1;
  return commitStore.commits.findIndex((c) => c.id === sha);
});

function selectAt(index: number) {
  const commit = commitStore.commits[index];
  if (!commit || repoId.value === null) return;
  void detail.open(repoId.value, commit.id, commit);
  revealIndex(index);
}

function onKeyDown(event: KeyboardEvent) {
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  if (isTypingTarget(event.target)) return;
  if (event.key === "Escape") {
    if (detail.sha === null) return;
    detail.close();
    event.preventDefault();
    return;
  }
  const commits = commitStore.commits;
  if (!commits.length) return;
  const at = selectedIndex.value;
  if (event.key === "ArrowDown" || event.key === "j") {
    selectAt(at === -1 ? 0 : Math.min(at + 1, commits.length - 1));
    event.preventDefault();
  } else if (event.key === "ArrowUp" || event.key === "k") {
    selectAt(at === -1 ? commits.length - 1 : Math.max(at - 1, 0));
    event.preventDefault();
  }
}

/* ---- 右键菜单 ---- */
const menu = reactive({ show: false, x: 0, y: 0, sha: "" });

function openMenu(event: MouseEvent, sha: string) {
  const commit = commitStore.commits.find((c) => c.id === sha) ?? null;
  if (repoId.value !== null && detail.sha !== sha) {
    void detail.open(repoId.value, sha, commit);
  }
  menu.sha = sha;
  menu.x = event.clientX;
  menu.y = event.clientY;
  menu.show = true;
}

function closeMenu() { menu.show = false; }

const menuOptions = computed<DropdownOption[]>(() => {
  const commit = commitStore.commits.find((c) => c.id === menu.sha);
  if (!commit) return [];
  const writable = writes.canWrite;
  return [
    { label: "摘取到当前分支", key: "pick", disabled: !writable },
    {
      label: commit.merge ? "回滚这条（合并提交需在详情里选主线）" : "回滚这条",
      key: "revert",
      disabled: !writable || commit.merge,
    },
    {
      label: "重置到这条",
      key: "reset",
      children: [
        { label: "soft：改动回到暂存区", key: "reset:soft", disabled: !writable },
        { label: "mixed：改动回到工作区", key: "reset:mixed", disabled: !writable },
        { label: "hard：丢弃这条之后的一切", key: "reset:hard", disabled: !writable },
      ],
    },
    { label: "复制 sha", key: "copy-sha" },
    { label: "复制标题", key: "copy-subject" },
  ];
});

async function copyText(text: string, what: string) {
  try {
    await navigator.clipboard.writeText(text);
    message.success(`已复制${what}`);
  } catch {
    message.warning(`复制失败，${what}：${text}`);
  }
}

function onMenuSelect(key: string) {
  const commit = commitStore.commits.find((c) => c.id === menu.sha);
  closeMenu();
  if (!commit) return;
  if (key === "copy-sha") { void copyText(commit.id, "提交号"); return; }
  if (key === "copy-subject") { void copyText(commit.subject, "标题"); return; }
  const run = async () => {
    if (key === "pick") await writes.pick(commit.id);
    else if (key === "revert") await writes.revert(commit.id, null);
    else if (key.startsWith("reset:")) await writes.reset(key.slice("reset:".length) as "soft" | "mixed" | "hard", commit.id);
  };
  if (key === "reset:hard") {
    dialog.warning({
      title: "重置到这条提交（hard）",
      content: `会扔掉 ${commit.id.slice(0, 8)} 之后的全部提交，以及工作区里未提交的改动。`,
      positiveText: "确认丢弃",
      negativeText: "算了",
      onPositiveClick: run,
    });
    return;
  }
  void run();
}

function applyFilter(next: CommitFilter) {
  if (repoId.value === null) return;
  detail.close();
  resetScroll();
  void commitStore.applyFilter(repoId.value, next);
}

function clearFilter() {
  if (repoId.value === null) return;
  detail.close();
  resetScroll();
  void commitStore.clearFilter(repoId.value);
}

async function loadTypes() {
  const id = repoId.value;
  if (id === null) return;
  try {
    const spec = await specFor(id);
    if (repoId.value !== id) return;
    typeOptions.value = spec.types.length > 0 ? [...spec.types] : [...FALLBACK_TYPES];
  } catch {
    if (repoId.value !== id) return;
    typeOptions.value = [...FALLBACK_TYPES];
  }
}

/** 分支图所需的 GraphRow 列表（只含有数据的行） */
const graphRows = computed<GraphRow[]>(() => {
  const result: GraphRow[] = [];
  for (const commit of commitStore.commits) {
    const row = commitStore.rowFor(commit.id);
    if (row) result.push(row);
  }
  return result;
});

/** 未推送提交的 sha 集合——传给分支图面板整行改色 */
const unpushedShas = computed(
  () => new Set(commitStore.commits.filter((c) => c.unpushed).map((c) => c.id)),
);

/** 合并提交的 sha 集合——传给分支图面板画成空心圆环 */
const mergeShas = computed(
  () => new Set(commitStore.commits.filter((c) => c.merge).map((c) => c.id)),
);

onMounted(async () => {
  if (repos.repos.length === 0) await repos.load();
  detail.close();
  if (repoId.value !== null) {
    resetScroll();
    void commitStore.open(repoId.value);
    void loadTypes();
  }
});

watch(repoId, (id) => {
  detail.close();
  resetScroll();
  if (id === null) return;
  void commitStore.open(id);
  void loadTypes();
});

// 切换分支后 repoId 不变，但 HEAD 指向的提交变了，历史列表必须重拉
watch(
  () => repos.repoState?.branch,
  () => {
    if (repoId.value === null) return;
    resetScroll();
    void commitStore.open(repoId.value);
  },
);

onMounted(() => {
  window.addEventListener("keydown", onKeyDown);
});
/**
 * 滚动区本身是 `v-if` 出来的（没选仓库时整块不存在），所以量尺寸不能只在
 * onMounted 做——那一刻 `scrollEl` 往往还是 null，首屏就永远量不到，分支图的
 * 裁剪会静默退回全量（实测：5000 条仓库里圆点照样画满 200 个）。元素一出现就挂
 * ResizeObserver，分栏拖动、窗口缩放、布局落定都会再量一次。
 */
watch(
  scrollEl,
  (el, _prev, onCleanup) => {
    if (!el) return;
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => measure());
    observer.observe(el);
    onCleanup(() => observer.disconnect());
  },
  { immediate: true },
);
// 行区上方那两块（分节标题 / 列头）会显隐，显隐之后行区顶端的位置就变了，
// 得在 DOM 落定后补量一次，否则窗口会整体偏掉
watch(
  [hasRows, () => firstUnpushedIndex.value >= 0],
  () => void nextTick(measureRowsTop),
);
onBeforeUnmount(() => {
  window.removeEventListener("keydown", onKeyDown);
  if (scrollRaf !== 0) cancelAnimationFrame(scrollRaf);
});

import { provideShell } from "@/shell";
let releaseSearch: (() => void) | undefined;
let releaseRefresh: (() => void) | undefined;
onMounted(() => {
  releaseSearch = provideShell("focusSearch", () => filterBar.value?.focusSearch());
  releaseRefresh = provideShell("refresh", () => {
    if (repoId.value !== null) void commitStore.open(repoId.value);
  });
});
onBeforeUnmount(() => {
  releaseSearch?.();
  releaseRefresh?.();
});
</script>

<template>
  <div class="page">
    <n-empty v-if="repoId === null" description="在左侧添加或打开一个仓库" class="placeholder" />

    <template v-else>
      <filter-bar
        ref="filterBar"
        :filter="commitStore.filter"
        :refs="repos.refs"
        :types="typeOptions"
        :busy="commitStore.loading"
        @apply="applyFilter"
        @clear="clearFilter"
      />

      <div ref="splitContainer" class="history-body">
        <!-- 左右共享滚动区：分支图 + 提交列表 -->
        <div ref="scrollEl" class="scroll-area" @scroll="onScroll">
          <n-alert
            v-if="commitStore.error && !hasRows"
            type="error"
            :title="commitStore.error.message"
            class="banner-error"
          >
            <div>错误码：{{ commitStore.error.code }}</div>
            <pre v-if="commitStore.error.detail" class="raw-output">{{ commitStore.error.detail }}</pre>
          </n-alert>

          <n-empty
            v-if="!commitStore.loading && commitStore.commits.length === 0"
            description="空仓库，尚无提交"
            class="empty-state"
          />

          <template v-if="hasRows">
            <!-- 分支图（左列，sticky 定位使其在水平方向不随列表滚动） -->
            <div class="graph-column">
              <n-alert
                v-if="commitStore.graphError"
                type="warning"
                :title="`图列读取失败：${commitStore.graphError.message}`"
                class="graph-error"
              >
                <div>错误码：{{ commitStore.graphError.code }}</div>
              </n-alert>
              <!-- 与列表行区顶端对齐：列表上方压着列头（+分节标题），图列垫同样高 -->
              <div class="graph-pad" :style="{ height: `${rowsTop}px` }" />
              <commit-graph-panel
                v-if="commitStore.graphReady"
                :rows="graphRows"
                :lanes="commitStore.graphLanes"
                :selected-sha="detail.sha"
                :unpushed-shas="unpushedShas"
                :merge-shas="mergeShas"
                :scroll-top="scrollTop"
                :offset-top="rowsTop"
                :viewport-height="graphViewportHeight"
              />
              <div v-else-if="!commitStore.graphError" class="graph-loading">
                <n-spin size="small" />
              </div>
            </div>

            <!-- 提交列表（右列） -->
            <div class="list-column">
              <!-- "传出的更改" 分节标题 -->
              <div v-if="firstUnpushedIndex >= 0" class="outgoing-divider">
                <span class="outgoing-marker" />
                <span class="outgoing-label">传出的更改</span>
                <code v-if="outgoingBranch" class="outgoing-branch">{{ outgoingBranch }}</code>
              </div>

              <!-- 列标题行：标题文字 + 列宽拖拽手柄 -->
              <div class="col-header" :style="{ gridTemplateColumns: gridCols }">
                <span class="hdr-subject">
                  描述
                  <i
                    class="hdr-resize"
                    title="拖动调整 SHA 列宽度"
                    @pointerdown="columns.startResize($event, 'sha', -1)"
                    @dblclick="columns.resetColumn('sha')"
                  />
                </span>
                <span class="hdr-sha">
                  SHA
                  <i
                    class="hdr-resize"
                    title="拖动调整 SHA 列宽度"
                    @pointerdown="columns.startResize($event, 'sha')"
                    @dblclick="columns.resetColumn('sha')"
                  />
                </span>
                <span class="hdr-author">
                  作者
                  <i
                    class="hdr-resize"
                    title="拖动调整作者列宽度"
                    @pointerdown="columns.startResize($event, 'author')"
                    @dblclick="columns.resetColumn('author')"
                  />
                </span>
                <span class="hdr-time">
                  时间
                  <i
                    class="hdr-resize"
                    title="拖动调整时间列宽度"
                    @pointerdown="columns.startResize($event, 'time')"
                    @dblclick="columns.resetColumn('time')"
                  />
                </span>
              </div>

              <!-- 窗口化：上占位块把行区顶到该在的位置，下面那个撑出剩余高度 -->
              <div ref="rowsEl" class="rows-pad" :style="{ height: `${padTop}px` }" />
              <div
                v-for="commit in visibleCommits"
                :key="commit.id"
                class="commit-row"
                :class="{ selected: commit.id === detail.sha }"
                :style="{ gridTemplateColumns: gridCols }"
                @click="pick(commit.id)"
                @contextmenu.prevent="openMenu($event, commit.id)"
              >
                <!-- 描述列（flex 占满） -->
                <div class="col-subject">
                  <n-tag :type="typeColor(commit)" size="small" :bordered="false" class="type-tag">
                    {{ typeLabel(commit) }}
                  </n-tag>
                  <n-tag v-if="commit.scope" size="small" :bordered="false">{{ commit.scope }}</n-tag>
                  <n-tag v-if="commit.breaking" type="error" size="small" :bordered="false">!</n-tag>
                  <n-tag v-if="commit.merge" type="warning" size="small" :bordered="false">merge</n-tag>
                  <template v-if="prefs.refs">
                  <span v-if="commit.head && !commit.refs.some((b) => b.head)" class="badge current">HEAD</span>
                  <span
                    v-for="badge in commit.refs.slice(0, 4)"
                    :key="`${badge.kind}:${badge.name}`"
                    class="badge"
                    :class="[badge.kind, { head: badge.head }]"
                  >{{ badge.name }}</span>
                  <span v-if="commit.refs.length > 4" class="badge more">+{{ commit.refs.length - 4 }}</span>
                  </template>
                  <span class="subject" :title="commit.subject">{{ commit.subject }}</span>
                </div>
                <!-- SHA 列 -->
                <code v-if="prefs.sha" class="col-sha">{{ commit.id.slice(0, 8) }}</code>
                <div v-else class="col-sha" />
                <!-- 作者列 -->
                <span v-if="prefs.author" class="col-author">{{ commit.authorName }}</span>
                <div v-else class="col-author" />
                <!-- 时间列 -->
                <span v-if="prefs.time" class="col-time">{{ dayjs(commit.time * 1000).format("MM-DD HH:mm") }}</span>
                <div v-else class="col-time" />
              </div>
              <div class="rows-pad" :style="{ height: `${padBottom}px` }" />
            </div>
          </template>
        </div>

        <!-- 分隔条 -->
        <div
          v-if="showDetail"
          class="divider"
          :class="{ dragging: divider.dragging.value }"
          @pointerdown="divider.onPointerDown"
          @dblclick="divider.reset"
        />

        <!-- 提交详情面板 -->
        <div
          v-if="showDetail"
          class="detail-pane"
          :style="{ flexBasis: `${divider.size.value * 100}%` }"
        >
          <div class="detail-head">
            <span class="detail-title">提交详情</span>
            <n-button quaternary size="tiny" title="关闭" @click="detail.close()">✕</n-button>
          </div>
          <div class="detail-scroll">
            <commit-detail :repo-id="repoId" :commit="selectedCommit" />
          </div>
        </div>
      </div>

      <!-- 状态行 -->
      <n-space align="center" class="status-line">
        <span class="muted">共 {{ commitStore.total }} 条</span>
        <span v-if="commitStore.commits.length" class="muted">已读出 {{ commitStore.commits.length }} 条</span>
        <span v-if="commitStore.graphLoading" class="muted">历史走向读取中…</span>
        <span v-if="commitStore.truncated" class="scanned">只扫了历史的前一段，下面可能还有</span>
        <template v-if="commitStore.error && hasRows">
          <span class="muted">读取下一页失败：{{ commitStore.error.message }}</span>
          <n-button size="small" @click="loadMore">重试</n-button>
        </template>
        <n-spin v-else-if="commitStore.loading" size="small" />
        <span v-else-if="hasRows && commitStore.loadedAll" class="muted">已全部加载</span>
      </n-space>

      <n-dropdown
        trigger="manual"
        placement="bottom-start"
        :show="menu.show"
        :x="menu.x"
        :y="menu.y"
        :options="menuOptions"
        @clickoutside="closeMenu"
        @select="onMenuSelect"
      />
    </template>
  </div>
</template>

<style scoped>
.page {
  display: flex;
  flex-direction: column;
  gap: 8px;
  height: 100%;
}

/* ---- 历史主体：滚动区 + 详情面板 ---- */
.history-body {
  flex: 1;
  min-height: 0;
  display: flex;
  overflow: hidden;
}

/* ---- 唯一的滚动区：分支图与列表共享 ---- */
.scroll-area {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  overflow-x: hidden;
  display: flex;
  gap: 0;
}

/* ---- 左列：分支图（sticky 让它在水平方向不动） ---- */
.graph-column {
  flex: none;
  position: sticky;
  left: 0;
  z-index: 1;
  background: var(--surface-app);
  border-right: 1px solid var(--border);
  min-width: 0;
}

.graph-error {
  margin: 8px;
  flex: none;
}

.graph-loading {
  display: flex;
  justify-content: center;
  padding: 40px 8px;
}

/* ---- 右列：提交列表 ---- */
.list-column {
  flex: 1;
  min-width: 0;
}

/* ---- 分隔条 ---- */
.divider {
  flex: none;
  width: 3px;
  cursor: col-resize;
  background: var(--border);
  position: relative;
  transition: background 120ms ease;
}

.divider:hover,
.divider.dragging {
  background: var(--accent);
}

.divider::after {
  content: "";
  position: absolute;
  display: block;
  inset: 0 -6px;
}

/* ---- 详情面板 ---- */
.detail-pane {
  flex: none;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.detail-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex: none;
  padding: 6px 10px;
  border-bottom: 1px solid var(--border);
  background: var(--surface);
}

.detail-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-2);
}

.detail-scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
}

/* 窗口化的上下占位块：只负责撑高度，别吃掉 hover / 点击 */
.rows-pad {
  pointer-events: none;
}

/* ---- 提交行 ---- */
.commit-row {
  display: grid;
  align-items: center;
  /* border-box：36px 含下边框，窗口化按 36 一行算才准（与 COMMIT_ROW_HEIGHT 一致） */
  box-sizing: border-box;
  height: 36px;
  padding: 0 8px 0 6px;
  border-bottom: 1px solid var(--border-soft);
  cursor: pointer;
  transition: background 100ms ease;
}

.commit-row:hover {
  background: var(--surface-hover);
}

.commit-row.selected {
  background: var(--surface-selected);
  box-shadow: inset 2px 0 0 var(--accent);
}

.col-header {
  display: grid;
  align-items: center;
  height: 28px;
  padding: 0 8px 0 6px;
  border-bottom: 1px solid var(--border);
  background: var(--surface);
  position: sticky;
  top: 0;
  z-index: 3;
  font-size: 11px;
  font-weight: 600;
  color: var(--text-3);
  text-transform: uppercase;
  letter-spacing: 0.5px;
}

.col-header > span {
  position: relative;
  display: flex;
  align-items: center;
  height: 100%;
  gap: 4px;
  min-width: 0;
  padding-right: 10px;
  white-space: nowrap;
}

.col-header > span + span {
  padding-left: 8px;
}

.hdr-resize {
  position: absolute;
  top: 0;
  right: 0;
  z-index: 5;
  width: 11px;
  height: 100%;
  transform: translateX(50%);
  cursor: col-resize;
  background: transparent;
  touch-action: none;
}

/* 分割缝默认是 1px 浅灰；11px 透明区域负责承接鼠标，视觉和命中区分开 */
.hdr-resize::after {
  content: "";
  position: absolute;
  top: 0;
  bottom: 0;
  left: 50%;
  width: 1px;
  transform: translateX(-50%);
  background: var(--border);
  transition: width 120ms ease, background 120ms ease;
}

.hdr-resize:hover::after,
.hdr-resize:active::after {
  width: 2px;
  background: var(--accent);
}

.hdr-resize::before {
  content: "";
  position: absolute;
  inset: 0 -2px;
}
.col-subject {
  display: flex;
  align-items: center;
  gap: 4px;
  overflow: hidden;
  min-width: 0;
  padding-right: 8px;
}

.type-tag {
  flex: none;
  min-width: 44px;
  justify-content: center;
}

.subject {
  margin-left: 6px;
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  font-size: 13px;
  color: var(--text-1);
}

.badge {
  flex: none;
  max-width: 120px;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  padding: 0 6px;
  border-radius: 9px;
  font-size: 10px;
  line-height: 14px;
}

.badge.branch { color: var(--badge-branch-text); background: var(--badge-branch-bg); }
.badge.remote { color: var(--badge-remote-text); background: var(--badge-remote-bg); }
.badge.tag { color: var(--badge-tag-text); background: var(--badge-tag-bg); }
.badge.current { color: var(--badge-head-text); background: var(--badge-head-bg); }
.badge.head { font-weight: 600; box-shadow: inset 0 0 0 1px currentColor; }
.badge.more { color: var(--badge-more-text); background: var(--badge-more-bg); }

.col-sha {
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.col-author {
  font-size: 11.5px;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.col-time {
  font-size: 11.5px;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* 传出的更改 */
.outgoing-divider {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 36px;
  padding: 0 14px;
  background: var(--surface-hover);
  border-bottom: 1px solid var(--border);
  font-size: 12px;
}

.outgoing-marker {
  display: inline-block;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--outgoing);
}

.outgoing-label {
  font-weight: 600;
  color: var(--text-1);
}

.outgoing-branch {
  padding: 0 6px;
  border-radius: 9px;
  font-size: 11px;
  line-height: 15px;
  color: var(--badge-branch-text);
  background: var(--badge-branch-bg);
}

/* ---- 其他 ---- */
.banner-error {
  margin: 8px 14px;
  flex: none;
}

.empty-state {
  padding-top: 20vh;
}

.status-line {
  flex: none;
  min-height: 24px;
}

.placeholder {
  padding-top: 20vh;
}

.muted {
  font-size: 12px;
  opacity: 0.7;
}

.scanned {
  color: var(--warn-text);
  opacity: 1;
}

.raw-output {
  margin: 8px 0 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}

/* 窄容器：详情面板不再显示分隔条拖拽，改为占满一定比例 */
@media (max-width: 700px) {
  .scroll-area {
    flex-direction: column;
  }
  .graph-column {
    position: relative;
    border-right: none;
    border-bottom: 1px solid var(--border);
  }
}
</style>
