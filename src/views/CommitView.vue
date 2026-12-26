<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import {
  NButton,
  NCheckbox,
  NDropdown,
  NEmpty,
  NIcon,
  NInput,
  NPopconfirm,
  NSelect,
  NTag,
  useMessage,
} from "naive-ui";
import CommitForm from "@/components/CommitForm.vue";
import SplitCommitWorkspace from "@/components/SplitCommitWorkspace.vue";
import FilePreview from "@/components/FilePreview.vue";
import PartialStage from "@/components/PartialStage.vue";
import SyncPanel from "@/components/SyncPanel.vue";
import { usePaneDivider } from "@/composables/usePaneDivider";
import { COMMIT_LAYOUT } from "@/lib/layout";
import { isTypingTarget } from "@/shortcuts";
import { provideShell } from "@/shell";
import { usePreviewStore, type PreviewSide } from "@/stores/preview";
import { useReposStore } from "@/stores/repos";
import { useVirtualList } from "@/composables/useVirtualList";
import { useWriteStore } from "@/stores/write";
import { commitScopes, specFor, type Spec } from "@/api/spec";
import {
  changelistAssign,
  changelistCreate,
  changelistDelete,
  changelistList,
  changelistRename,
  changelistSetActive,
  type Changelist,
} from "@/api/changelist";
import { wrapError } from "@/api/client";
import type { WorkingFile } from "@/api/status";

import RefreshIcon from "@vicons/tabler/es/Refresh";

/**
 * 提交页（§7.8）：左栏两列勾选——已暂存 / 变更，中间画选中文件的差异，右边规范表单。
 *
 * 一个文件可以同时出现在两列里（暂存了一半又改了），这时上列勾着、下列没勾：
 * 勾下列是把剩下那半也暂存，取消上列是把暂存那半退回工作区。勾选态一律以 git
 * 返回的整份列表为准，不做乐观更新。
 *
 * 中间那一栏是这一页的关键：**两列各画自己那一半**。不分开的话，"我到底要提交什么"
 * 就只能靠文件名和状态字去猜，而 `MM` 恰恰是最常见也最需要看清的一种状态。
 */
const repos = useReposStore();
const writes = useWriteStore();
const preview = usePreviewStore();

const repoId = computed(() => repos.currentId);
const staged = computed(() => repos.stagedFiles);
const changed = computed(() => repos.changedFiles);
/** 一次 IPC 能带一串路径，"全部"就是把它当成一次多文件操作 */
const busy = computed(() => repos.staging || writes.busy);

/**
 * 提交页有两种模式：普通提交（清单 + 表单）与页内拆分工作台。
 *
 * 普通区用 `v-show` 而不是 `v-if`：切去拆分时 CommitForm 不卸载，已写了一半的
 * 提交草稿、AI 结果都原样留着；切仓库或点「返回提交」回到普通模式。
 * 拆分成功后才换掉 formEpoch 重挂载表单，把失效的单条草稿清掉。
 */
const mode = ref<"commit" | "split">("commit");
const splitSpec = ref<Spec | null>(null);
const splitScopes = ref<string[]>([]);
const formEpoch = ref(0);

function exitSplit() {
  mode.value = "commit";
}

async function enterSplit() {
  const id = repoId.value;
  // 工作区干净时没有可拆的内容：入口按钮本身已置灰，这里再挡一道防状态滞后
  if (id === null || repos.interrupted || repos.workingFiles.length === 0) return;
  preview.close();
  partialOpen.value = false;
  mode.value = "split";
  try {
    const [loadedSpec, loadedScopes] = await Promise.all([
      specFor(id),
      commitScopes(id),
    ]);
    if (mode.value === "split" && repoId.value === id) {
      splitSpec.value = loadedSpec;
      splitScopes.value = loadedScopes;
    }
  } catch {
    // 规范读取失败不挡拆分：工作台仍能手输 type，Rust 侧 message_check 照样校验
  }
}

function onSplitCommitted() {
  formEpoch.value++;
  void repos.refreshAll();
}

/**
 * 整页容器。差异面板从底部弹出，高度按它的总高算比例、上缘一条分隔条可拖。
 */
const paneEl = ref<HTMLElement | null>(null);
const panel = usePaneDivider({
  container: paneEl,
  storageKey: "git-tidy:commit:panel",
  fallback: COMMIT_LAYOUT.panelDefault,
  min: COMMIT_LAYOUT.panelMin,
  max: COMMIT_LAYOUT.panelMax,
  unit: "ratio",
  axis: "y",
  // 底部面板：高度是从容器底边量过来的
  anchor: "end",
  // 纵向不走"补集下限"那套：min/max 两端已经同时保住面板与上部清单的可用高度
  containerMinWidth: 0,
});

/**
 * 分段暂存面板是否展开。它占的就是底部差异面板。
 *
 * 入口在差异面板的标题上而不是列表行里：那个按钮一个就要 48px（本体 + 间隔），
 * 正好是「变更」列最缺的一段，而它的语义本来就是"对正在看的这个文件挑几段"。
 */
const partialOpen = ref(false);

/** 展开中的分段目标。只有选的是「变更」侧、且那个文件还在这一列时才成立 */
const partialFile = computed(() => {
  if (!partialOpen.value || preview.side !== "worktree" || preview.path === null) return null;
  return changed.value.find((file) => file.path === preview.path) ?? null;
});

/**
 * 能不能给当前这个文件分段。
 *
 * 三条判据：看的是未暂存那一半（分段暂存的输入正是它）、这一栏画的是差异而不是正文
 * （未跟踪文件走正文预览，它没有可分的暂存区版本）、预览没有给出取不到差异的原因。
 * 后两条都已经在 `preview` 里算过一次，这里不重算，免得两处口径漂移。
 */
const canPartial = computed(
  () =>
    preview.kind === "diff" &&
    preview.side === "worktree" &&
    preview.path !== null &&
    preview.blocked === null,
);

/** 预览里当前文件是不是冲突状态：决定差异栏标题上摆不摆「合并工具」 */
const previewConflict = computed(() => {
  const path = preview.path;
  if (path === null) return false;
  return repos.workingFiles.some((file) => file.path === path && file.conflict);
});

const STATUS_LABELS: Record<
  string,
  { text: string; type: "success" | "warning" | "info" | "default" }
> = {
  A: { text: "新增", type: "success" },
  M: { text: "修改", type: "info" },
  D: { text: "删除", type: "warning" },
  R: { text: "重命名", type: "info" },
  C: { text: "复制", type: "info" },
  "?": { text: "未跟踪", type: "default" },
  " ": { text: "仅暂存", type: "success" },
};

/**
 * 状态拆成两个纯取值函数，不在模板里 `statusOf(file).type` 又 `statusOf(file).text`——
 * 那样每行要 new 两个对象。冲突单列，因为它特例返回一个固定 pair。
 */
function statusCode(file: WorkingFile): string {
  if (file.conflict) return "conflict";
  // 索引列是"这次要提交的内容"，工作区列是"还没提交的部分"，界面只说最要紧的那个
  const code = file.staged && file.worktreeStatus === " " ? file.indexStatus : file.worktreeStatus;
  return code.trim() || " ";
}
function statusType(file: WorkingFile) {
  if (file.conflict) return "error" as const;
  return STATUS_LABELS[statusCode(file)]?.type ?? "default";
}
function statusText(file: WorkingFile): string {
  if (file.conflict) return "冲突";
  return STATUS_LABELS[statusCode(file)]?.text ?? statusCode(file);
}

function check(file: WorkingFile) {
  repos.stage([file.path]);
}

function uncheck(file: WorkingFile) {
  repos.unstage([file.path]);
}

function stageAll() {
  repos.stage(changed.value.map((file) => file.path));
}

function unstageAll() {
  repos.unstage(staged.value.map((file) => file.path));
}

const message = useMessage();
const listView = ref<"status" | "group">("status");
const lists = ref<Changelist[]>([]);
const newListName = ref("");
const editingId = ref<number | null>(null);
const editingName = ref("");
let listSeq = 0;

const viewOptions = [
  { label: "按状态", value: "status" },
  { label: "按分组", value: "group" },
];

const changedByPath = computed(() => new Map(changed.value.map((file) => [file.path, file])));
const assignedPaths = computed(() => new Set(lists.value.flatMap((list) => list.files)));
const groups = computed(() =>
  lists.value.map((list) => ({
    ...list,
    visible: list.files
      .filter((path) => changedByPath.value.has(path))
      .map((path) => changedByPath.value.get(path)!),
  })),
);
const ungrouped = computed(() =>
  changed.value.filter((file) => !assignedPaths.value.has(file.path)),
);

async function loadLists(id = repoId.value) {
  const mine = ++listSeq;
  if (id === null) {
    lists.value = [];
    return;
  }
  try {
    const got = await changelistList(id);
    if (mine === listSeq) lists.value = got;
  } catch (err) {
    if (mine === listSeq) message.error(wrapError(err).message);
  }
}

async function createGroup() {
  const id = repoId.value;
  const name = newListName.value.trim();
  if (id === null || !name) return;
  try {
    lists.value = await changelistCreate(id, name);
    newListName.value = "";
  } catch (err) {
    message.error(wrapError(err).message);
  }
}

async function commitRename(listId: number) {
  const id = repoId.value;
  const name = editingName.value.trim();
  editingId.value = null;
  if (id === null || !name) return;
  try {
    lists.value = await changelistRename(id, listId, name);
  } catch (err) {
    message.error(wrapError(err).message);
  }
}

async function removeGroup(listId: number) {
  const id = repoId.value;
  if (id === null) return;
  try {
    lists.value = await changelistDelete(id, listId);
  } catch (err) {
    message.error(wrapError(err).message);
  }
}

async function activateGroup(listId: number) {
  const id = repoId.value;
  if (id === null) return;
  try {
    lists.value = await changelistSetActive(id, listId);
  } catch (err) {
    message.error(wrapError(err).message);
  }
}

function assignOptions(currentId: number | null) {
  return [
    { key: "none", label: "未分组", disabled: currentId === null },
    ...lists.value.map((list) => ({
      key: list.id,
      label: list.name,
      disabled: list.id === currentId,
    })),
  ];
}

async function onAssign(key: string | number, path: string) {
  const id = repoId.value;
  if (id === null) return;
  try {
    lists.value = await changelistAssign(id, [path], key === "none" ? null : Number(key));
  } catch (err) {
    message.error(wrapError(err).message);
  }
}

function stageGroup(list: Changelist) {
  const paths = list.files.filter((path) => changedByPath.value.has(path));
  if (paths.length) repos.stage(paths);
}

function pathLabel(file: WorkingFile) {
  return file.fromPath ? `${file.fromPath} → ${file.path}` : file.path;
}

function baseName(path: string): string {
  const cut = path.lastIndexOf("/");
  return cut === -1 ? path : path.slice(cut + 1);
}

/**
 * 一行的路径拆成「目录」与「文件名」两段渲染，好让目录先被省略。
 *
 * 不拆的话整体右截断吃掉的是文件名，而它才是识别一个文件的唯一依据：
 * `src-tauri/src/comman...` 底下藏着 diff.rs 和 commit.rs 两个不同的文件。
 * 拆开之后目录带自己的省略号，文件名保持完整（完整路径仍挂在 title 上）。
 */
function dirOf(file: WorkingFile): string {
  const cut = file.path.lastIndexOf("/");
  return cut === -1 ? "" : file.path.slice(0, cut + 1);
}

/** 改名显示"旧名 → 新名"：只留新名字就看不出它原来叫什么，而那正是这条记录的全部 */
function nameOf(file: WorkingFile): string {
  const name = baseName(file.path);
  return file.fromPath ? `${baseName(file.fromPath)} → ${name}` : name;
}

/**
 * 点一行就是"看这个文件的这一半"，差异面板从底部弹出。再点一次正在看的那一份
 * 就是收起——面板弹出后这是最顺手的一条退路，和 Esc、标题上的 ✕ 等价。
 * 换文件时退出分段模式，否则面板还停在上一个文件上。
 */
function select(file: WorkingFile, side: PreviewSide) {
  const id = repoId.value;
  if (id === null) return;
  partialOpen.value = false;
  if (preview.path === file.path && preview.side === side) {
    preview.close();
    return;
  }
  void preview.open(id, file, side);
}

/** 「分段暂存」：中间那一栏从"看差异"换成"逐块勾选"，再点一次换回来 */
function togglePartial() {
  partialOpen.value = !partialOpen.value;
}

/**
 * 进来不自动选文件。
 *
 * 差异面板只在真的点了某个文件之后才从底部弹出：没点的时候整块收起，
 * 清单吃满左区——用户先扫一遍"改了哪些文件"，要看哪个再点哪个，不替他做决定。
 * 已有选中（比如从别的页签切回来）就保持：那一次选择是用户自己做的。
 */
const previewVisible = computed(() => preview.path !== null);

// ---------------------------------------------------------------- 键盘导航（§7.23）

/** 两列的滚动容器。键盘移动之后要把选中的那一行滚进视口 */
const stagedList = ref<HTMLElement | null>(null);
const changedList = ref<HTMLElement | null>(null);

/**
 * 左栏两份清单各自窗口化：只把「可视 ± OVERSCAN 行」放进 DOM，上下各垫一块等高占位
 * 把滚动条撑到全量高度。大仓库（几百~上千改动文件）滚动也不掉帧——和已落地的历史页
 * 是同一套手法，只不过这里有两列、各管各的滚动容器。
 *
 * 行高写死 28（`.file-row` 要 `box-sizing: border-box` 与之对齐）：列表行没有分节标题
 * 之类会显隐的东西压在前面，所以不用像历史页那样按 DOM 量 rowsTop。
 */
const ROW_HEIGHT = 28;
const OVERSCAN = 8;
const stagedV = useVirtualList(stagedList, () => staged.value.length, ROW_HEIGHT, OVERSCAN);
const changedV = useVirtualList(changedList, () => changed.value.length, ROW_HEIGHT, OVERSCAN);
const {
  start: stagedStart,
  end: stagedEnd,
  padTop: stagedPadTop,
  padBottom: stagedPadBottom,
  onScroll: stagedOnScroll,
  scrollToIndex: stagedScrollTo,
  resetScroll: stagedReset,
} = stagedV;
const {
  start: changedStart,
  end: changedEnd,
  padTop: changedPadTop,
  padBottom: changedPadBottom,
  onScroll: changedOnScroll,
  scrollToIndex: changedScrollTo,
  resetScroll: changedReset,
} = changedV;

/**
 * 左栏的行序：已暂存在上、变更在下，就是屏幕上看到的那个顺序。
 *
 * 两列合成一条序列，是为了让 ↑ 在「变更」的第一行上继续走到「已暂存」的最后一行。
 * 分两段各管各的话，走到列尾得先想一下该按哪个键。
 */
const rows = computed<{ file: WorkingFile; side: PreviewSide }[]>(() => [
  ...staged.value.map((file) => ({ file, side: "staged" as const })),
  ...changed.value.map((file) => ({ file, side: "worktree" as const })),
]);

const selectedIndex = computed(() =>
  rows.value.findIndex((row) => row.side === preview.side && row.file.path === preview.path),
);

/**
 * 某一行的元素。用 DOM 查询而不是给每行挂 ref：两列各有几十行，`v-for` 上的 ref
 * 一旦写成函数形式，每次重渲染都会换一次身份、把旧的那条以 null 回调进来，
 * 取到的反而可能是已经卸载的那个。
 */
function selectAt(index: number) {
  const row = rows.value[index];
  if (row === undefined) return;
  select(row.file, row.side);
  // 键盘往下走时视口不会自己跟：窗口化之后不在窗口里的那一行根本没进 DOM，
  // 不能靠 scrollIntoView，得按列把对应容器滚到那一行的位置
  const local = row.side === "staged" ? index : index - staged.value.length;
  (row.side === "staged" ? stagedScrollTo : changedScrollTo)(local);
}

/** Space：把这一行勾上或取消掉。两列的方向正好相反，那就是它们各自的语义 */
function toggleChecked(row: { file: WorkingFile; side: PreviewSide }) {
  if (row.side === "staged") uncheck(row.file);
  else check(row.file);
}

/**
 * 提交页的键盘导航。
 *
 * 这一页的核心循环是"走一遍清单、逐个勾选"，纯鼠标做很累；历史页早有 ↑/↓ 选行，
 * 这里补上同一套语义（没选过时 ↓ = 选第一条，而不是跳过第一条）。
 *
 * 四条边界：
 * - 输入框里不劫持（`isTypingTarget`），否则写提交信息时按空格会跑去勾文件；
 * - **Space 只在焦点落在 body 上时才算勾选**：焦点在按钮或列头全选框上时那是"按这个控件"，
 *   抢过来会让整列的一次性全选按不动；
 * - 分段面板开着时 Space 归它，那一栏里勾的是 hunk 而不是整个文件；
 * - **弹层开着时不管**：naive-ui 的弹层自己收方向键与 Esc。历史页那边也没有这道闸，
 *   代价是弹层里按 ↑↓ 会把背后的列表也选走一行——这里沿用同一口径，不另立标准。
 */
function onKeyDown(event: KeyboardEvent) {
  if (mode.value !== "commit") return;
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  if (isTypingTarget(event.target)) return;

  if (event.key === "Escape") {
    // 分段面板先收：它叠在差异上面，收掉之后才谈得上收差异
    if (partialOpen.value) {
      partialOpen.value = false;
      event.preventDefault();
      return;
    }
    if (preview.path === null) return;
    preview.close();
    event.preventDefault();
    return;
  }

  if (rows.value.length === 0) return;
  const at = selectedIndex.value;

  if (event.key === "ArrowDown" || event.key === "j") {
    selectAt(at === -1 ? 0 : Math.min(at + 1, rows.value.length - 1));
    event.preventDefault();
    return;
  }
  if (event.key === "ArrowUp" || event.key === "k") {
    selectAt(at === -1 ? rows.value.length - 1 : Math.max(at - 1, 0));
    event.preventDefault();
    return;
  }

  if (event.key !== " " || event.target !== document.body) return;
  const row = rows.value[at];
  if (row === undefined || busy.value || partialOpen.value) return;
  toggleChecked(row);
  event.preventDefault();
}

/**
 * 暂存 / 取消暂存之后对一次账：选中的文件可能换了列，差异也不再是原来那一份。
 *
 * 放在 watch 里而不是每个勾选动作里各写一次：勾选有三个入口（单行、两列的「全部」、
 * 分段暂存的「暂存选中的 N 段」），逐个去接早晚漏一个。
 */
watch(
  () => repos.workingFiles,
  (files) => {
    const id = repoId.value;
    if (id !== null) preview.sync(id, files);
    // 这个文件整份都进索引之后就不在「变更」列了，分段面板跟着收起来
    if (partialOpen.value && partialFile.value === null) partialOpen.value = false;
  },
);

/** 换仓库时中间那栏必须清空：留着上一个仓库的 diff 比空着危险得多 */
watch(repoId, () => {
  mode.value = "commit";
  editingId.value = null;
  void loadLists();
  preview.close();
  partialOpen.value = false;
  // 切仓库时两份清单的滚动位置也归零，免得停在上一仓库的某一行高度上
  stagedReset();
  changedReset();
});

/**
 * 从别的页签再进来时对一次账。
 *
 * 预览状态活在 store 里，不会随组件卸载消失；而这一页的 watch 只在工作区状态变化时
 * 才跑，重新进来时它并没有变过。
 */
/** F5 在这一页的落点：和刷新图标同一个动作（见 refreshWorktree） */
let releaseRefresh: (() => void) | undefined;

onMounted(() => {
  window.addEventListener("keydown", onKeyDown);
  // 只对账、不代选：预览是用户点出来的，没点过就保持中间栏收起（见 previewVisible）
  const id = repoId.value;
  if (id !== null) preview.sync(id, repos.workingFiles);
  void loadLists();
  releaseRefresh = provideShell("refresh", refreshWorktree);
});

onBeforeUnmount(() => {
  window.removeEventListener("keydown", onKeyDown);
  releaseRefresh?.();
});

/**
 * 重读工作区。清单不会自动感知外部改动（编辑器里改了文件、终端里做了 git 操作），
 * 这条是唯一的手动对账入口——走 `refreshAll` 而不是只刷文件列表：外部若做过提交
 * 或切分支，refs 与 ahead/behind 也一起对齐，和提交完成后的刷新同一语义。
 */
function refreshWorktree() {
  if (repoId.value !== null) void repos.refreshAll();
}
</script>

<template>
  <div v-if="repoId === null || !repos.canCommit" class="placeholder">
    <n-empty
      :description="
        repos.current && repos.current.kind === 'browse'
          ? '这是只读浏览的仓库，先「克隆到本地」才能暂存和提交'
          : '在左侧打开一个本地仓库'
      "
    />
  </div>

  <template v-else>
  <div
    v-show="mode === 'commit'"
    ref="paneEl"
    class="pane"
    :class="{ resizing: panel.dragging.value }"
  >
    <!-- 上部：清单 + 表单两栏。差异面板从底部弹出，这里永远完整摆着 -->
    <div class="upper">
    <!--
      清单吃满上部左区（flex:1）：差异不再横向挤进来，宽度只跟表单栏的下限走。
    -->
    <section class="column">
    <!--
      左栏两列各自是一张完整卡片（头部 + 滚动清单）：与右栏 n-card 同顶、同边框圆角、
      同 12px 卡片间距——左右两栏的顶部起点和卡片节奏完全一致，不再一裸一卡。
    -->
    <section class="list-card">
      <header class="list-head">
        <!--
          列头的全选框就是这一列的"全部"：勾它 = 把这列的每一份一次 git add 进去，
          取消它 = 一次 git reset 全部退回。和每行前面那颗框是同一套语义，
          只是范围从一行变成整列——行前的框本来就表示"这一半在不在暂存区"。
          原先这两个入口是「全部暂存」「全部取消暂存」两个文字按钮，占宽且不显眼。
        -->
        <span class="head-title">
          <n-checkbox
            :checked="staged.length > 0"
            :disabled="busy || !staged.length"
            title="一次 git reset 把已暂存的全部退回工作区"
            @update:checked="unstageAll"
          />
          已暂存（{{ staged.length }}）
        </span>
      </header>
      <div ref="stagedList" class="file-list" @scroll="stagedOnScroll">
        <template v-if="staged.length">
          <div :style="{ height: `${stagedPadTop}px` }" />
          <div
            v-for="file in staged.slice(stagedStart, stagedEnd)"
            :key="`staged-${file.path}`"
            class="file-row"
            :data-path="file.path"
            :class="{ picked: preview.side === 'staged' && preview.path === file.path }"
            @click="select(file, 'staged')"
          >
            <!--
              勾选框单独停掉冒泡：点它是"取消暂存"，同时也是在选中这一行的话，
              同一次点击会既把它退回工作区、又把中间那栏换成退回之后的内容。
            -->
            <n-checkbox
              :checked="true"
              :disabled="busy"
              @click.stop
              @update:checked="uncheck(file)"
            />
            <n-tag :type="statusType(file)" size="small" :bordered="false">
              {{ statusText(file) }}
            </n-tag>
            <!-- 目录与文件名分开：省略号落在目录上，文件名一直看得见（见 dirOf 的注释） -->
            <code class="file-path" :title="pathLabel(file)">
              <span v-if="dirOf(file)" class="dir">{{ dirOf(file) }}</span>
              <span class="name">{{ nameOf(file) }}</span>
            </code>
          </div>
          <div :style="{ height: `${stagedPadBottom}px` }" />
        </template>
        <p v-else class="list-empty">暂存区是空的，勾选下面的文件加进来</p>
      </div>
    </section>

    <section class="list-card fill" :class="{ 'is-empty': !changed.length }">
      <header class="list-head">
        <span class="head-title">
          <n-checkbox
            :checked="false"
            :disabled="busy || !changed.length"
            title="一次 git add 把这一列全部加进暂存区"
            @update:checked="stageAll"
          />
          变更（{{ changed.length }}）
        </span>
        <span class="head-ops">
          <n-select
            v-model:value="listView"
            :options="viewOptions"
            size="tiny"
            class="view-select"
            title="切换工作区改动的组织方式"
          />
          <!-- 刷新作用于两份清单与整个页面状态，挂在主清单（变更）的头部；
               走 circle 图标钮：全选框就在列头左侧，右边只留图标才不挤 -->
          <n-button
            size="tiny"
            quaternary
            circle
            :loading="repos.loading"
            title="重读工作区（F5）"
            aria-label="重读工作区"
            @click="refreshWorktree"
          >
            <template #icon><n-icon :component="RefreshIcon" /></template>
          </n-button>
        </span>
      </header>
      <div
        ref="changedList"
        class="file-list"
        @scroll="changedOnScroll"
      >
        <template v-if="listView === 'status'">
          <template v-if="changed.length">
            <div :style="{ height: `${changedPadTop}px` }" />
            <div
              v-for="file in changed.slice(changedStart, changedEnd)"
              :key="`changed-${file.path}`"
              class="file-row"
              :data-path="file.path"
              :class="{ picked: preview.side === 'worktree' && preview.path === file.path }"
              @click="select(file, 'worktree')"
            >
              <n-checkbox
                :checked="false"
                :disabled="busy"
                @click.stop
                @update:checked="check(file)"
              />
              <n-tag :type="statusType(file)" size="small" :bordered="false">
                {{ statusText(file) }}
              </n-tag>
              <!-- 分段暂存的入口在差异栏标题上：这里每行省下的 48px 都归文件名 -->
              <code class="file-path" :title="pathLabel(file)">
                <span v-if="dirOf(file)" class="dir">{{ dirOf(file) }}</span>
                <span class="name">{{ nameOf(file) }}</span>
              </code>
            </div>
            <div :style="{ height: `${changedPadBottom}px` }" />
          </template>
          <p v-else class="list-empty">工作区干净，没有待提交的改动</p>
        </template>

        <div v-else class="group-view">
          <div class="group-toolbar">
            <n-input
              v-model:value="newListName"
              size="tiny"
              placeholder="新建分组名"
              @keyup.enter="createGroup"
            />
            <n-button size="tiny" quaternary :disabled="!newListName.trim()" @click="createGroup">
              新建
            </n-button>
          </div>
          <section v-for="group in groups" :key="group.id" class="cl">
            <header class="cl-head">
              <span
                class="cl-dot"
                :class="{ on: group.active }"
                :title="group.active ? '当前活动分组' : '设为活动分组'"
                @click="activateGroup(group.id)"
              />
              <n-input
                v-if="editingId === group.id"
                v-model:value="editingName"
                size="tiny"
                class="cl-name-edit"
                @keyup.enter="commitRename(group.id)"
                @blur="commitRename(group.id)"
              />
              <span
                v-else
                class="cl-name"
                title="双击重命名"
                @dblclick="editingId = group.id; editingName = group.name"
              >
                {{ group.name }}
              </span>
              <span class="cl-count">{{ group.visible.length }}</span>
              <n-button
                size="tiny"
                quaternary
                :disabled="busy || !group.visible.length"
                @click="stageGroup(group)"
              >
                暂存
              </n-button>
              <n-popconfirm
                positive-text="删除"
                negative-text="算了"
                @positive-click="removeGroup(group.id)"
              >
                <template #trigger>
                  <n-button size="tiny" quaternary circle title="删除分组，文件回到未分组">
                    ×
                  </n-button>
                </template>
                删除「{{ group.name }}」？组内文件会回到未分组，工作区改动不会丢。
              </n-popconfirm>
            </header>
            <div
              v-for="file in group.visible"
              :key="`cl-${group.id}-${file.path}`"
              class="file-row cl-row"
              :class="{ picked: preview.side === 'worktree' && preview.path === file.path }"
              @click="select(file, 'worktree')"
            >
              <n-tag :type="statusType(file)" size="small" :bordered="false">
                {{ statusText(file) }}
              </n-tag>
              <code class="file-path" :title="pathLabel(file)">
                <span v-if="dirOf(file)" class="dir">{{ dirOf(file) }}</span>
                <span class="name">{{ nameOf(file) }}</span>
              </code>
              <n-dropdown
                :options="assignOptions(group.id)"
                @select="(key) => onAssign(key, file.path)"
              >
                <n-button size="tiny" quaternary @click.stop>移动</n-button>
              </n-dropdown>
            </div>
          </section>
          <section v-if="ungrouped.length" class="cl">
            <header class="cl-head">
              <span class="cl-name muted">未分组</span>
              <span class="cl-count">{{ ungrouped.length }}</span>
            </header>
            <div
              v-for="file in ungrouped"
              :key="`ungrouped-${file.path}`"
              class="file-row cl-row"
              :class="{ picked: preview.side === 'worktree' && preview.path === file.path }"
              @click="select(file, 'worktree')"
            >
              <n-tag :type="statusType(file)" size="small" :bordered="false">
                {{ statusText(file) }}
              </n-tag>
              <code class="file-path" :title="pathLabel(file)">
                <span v-if="dirOf(file)" class="dir">{{ dirOf(file) }}</span>
                <span class="name">{{ nameOf(file) }}</span>
              </code>
              <n-dropdown :options="assignOptions(null)" @select="(key) => onAssign(key, file.path)">
                <n-button size="tiny" quaternary @click.stop>移动</n-button>
              </n-dropdown>
            </div>
          </section>
          <p v-if="!changed.length" class="list-empty">工作区干净，没有待提交的改动</p>
        </div>
      </div>
    </section>
    </section>

    <section class="form-column">
      <commit-form
        :key="`form-${formEpoch}`"
        :repo-id="repoId"
        :locked="repos.interrupted"
        :splitting="mode === 'split'"
        :empty="repos.workingFiles.length === 0"
        @committed="repos.refreshAll()"
        @open-split="enterSplit"
      />
      <!-- 提交与推送是连着的两步：提交完 `ahead` 一变，这里立刻显示「↑ N 待推送」 -->
      <sync-panel />
    </section>
    </div>

    <!--
      底部差异面板：点清单里的文件才弹出，横向占满整行——diff 最需要的正是宽度；
      上缘一条分隔条可拖高度。收起的三条路等价：Esc、面板标题上的 ✕、再点一次选中行。
    -->
    <template v-if="previewVisible">
      <div
        class="panel-divider"
        role="separator"
        aria-orientation="horizontal"
        :aria-valuenow="Math.round(panel.size.value * 100)"
        title="拖动调整面板高度，双击恢复默认"
        @pointerdown="panel.onPointerDown"
        @dblclick="panel.reset"
      />
      <section class="preview-pane" :style="{ height: `${panel.size.value * 100}%` }">
        <!-- 分段暂存自己带滚动与内边距，这里只负责给它一块够宽的地方；
             「返回差异」由它自己 emit close——入口替换了 FilePreview，退路也得跟着它走 -->
        <div v-if="partialFile" class="scrolling">
          <partial-stage :file="partialFile" @close="partialOpen = false" />
        </div>
        <file-preview
          v-else
          :can-partial="canPartial"
          :partial-open="partialOpen"
          :conflict="previewConflict"
          @toggle-partial="togglePartial"
          @close="preview.close()"
        />
      </section>
    </template>
  </div>

  <!-- 页内拆分工作台：替换上面整块普通提交区，返回或切仓库即回到普通模式 -->
  <split-commit-workspace
    v-if="mode === 'split' && repoId !== null"
    :repo-id="repoId"
    :spec="splitSpec"
    :scopes="splitScopes"
    :locked="repos.interrupted"
    @back="exitSplit"
    @committed="onSplitCommitted"
  />
  </template>
</template>

<style scoped>
/* 整页纵向分：上部两栏（清单 + 表单），底部按需弹出差异面板 */
.pane {
  display: flex;
  flex-direction: column;
  height: 100%;
}

/* 上部两栏：清单 flex:1 吃满左区，表单栏按自己的宽度预算让位 */
.upper {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  gap: 12px;
}

.column {
  display: flex;
  flex-direction: column;
  /* 与右栏表单的卡片间距同一节奏：两栏的卡片上下起点、间隔完全一致 */
  gap: 12px;
  flex: 1;
  min-width: 0;
  min-height: 0;
}

/*
 * 清单卡片：与右栏 n-card 同一套壳（surface 底 + 1px 边框 + 6px 圆角），
 * 顶部从 pane 顶端起——左右两栏第一张卡片同一水平线。
 * flex 允许收缩（0 1 auto）：底部面板弹出来挤掉上部高度时，卡片内部转入滚动，
 * 而不是把表单栏顶出屏幕。
 */
.list-card {
  display: flex;
  flex-direction: column;
  flex: 0 1 auto;
  min-height: 0;
  max-height: 38vh;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}

/* 变更这一张吃掉剩余高度：它才是这一页的主清单 */
.list-card.fill {
  flex: 1 1 0;
  max-height: none;
}

/* 空卡片不撑满整栏：一行灰字就够了，剩下的高度留白比一大片空心框安静 */
.list-card.is-empty {
  flex: 0 0 auto;
}

/*
 * 卡片头部。与 naive 卡片头同一形态：字重、底边框、28px 高。
 * 左内边距 9px = 1px 卡片边框 + 8px 清单内边距，标题文字与下面勾选框起点对齐。
 */
.list-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex: none;
  height: 28px;
  padding: 0 9px;
  border-bottom: 1px solid var(--border);
  font-size: 12px;
  font-weight: 600;
  color: var(--text-3);
}

.head-title {
  display: flex;
  align-items: center;
  /* 与行内的「勾选框 → 状态标签」同一间距，列头这颗框才和下面一列框对得上 */
  gap: 8px;
}

.head-ops {
  display: flex;
  align-items: center;
  gap: 4px;
}

/* 滚动区：壳（边框/底色/圆角）都在卡片上，这里只管滚与行距 */
.file-list {
  flex: 1 1 auto;
  min-height: 0;
  overflow: auto;
  padding: 6px 8px;
}

/* 底部面板上缘的横向分隔条：拖动改面板高度（ratio 由 usePaneDivider 管） */
.panel-divider {
  position: relative;
  flex: none;
  height: 3px;
  margin: 7px 0 6px;
  cursor: row-resize;
  border-radius: 2px;
  transition: background 120ms ease;
}

/* 热区上下各扩 7px，不占布局——与横向分隔条同一条理由 */
.panel-divider::after {
  content: "";
  position: absolute;
  inset: -7px 0;
}

.panel-divider:hover,
.pane.resizing .panel-divider {
  background: var(--accent);
}

/*
 * 底部差异面板：横向占满整行，高度由拖出来的比例给定（style 内联），这里只兜底。
 * 里面自己滚：正文长起来不能把这一页撑出滚动条。
 */
.preview-pane {
  display: flex;
  flex-direction: column;
  flex: none;
  min-height: 160px;
  min-width: 0;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}

.scrolling {
  flex: 1;
  min-height: 0;
  overflow: auto;
}

/**
 * 表单栏。可以收窄到 290px：窗口窄时它和清单抢的是同一行的宽度，而清单的路径
 * 有自己的两级省略号，先让它一让。
 *
 * 290px 是表单里最宽那一行（type / scope 两个下拉并排）还铺得开的下限，再窄会开始折行。
 */
.form-column {
  flex: 0 1 430px;
  min-width: 290px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  max-height: 100%;
  overflow: auto;
}

/*
 * 空态只用一行小字，不再摆 n-empty 的大图标。
 *
 * 三列同时空着时（刚提交完、或仓库本来就干净），三个 48px 的空图标并排，
 * 看起来像三张加载失败的图，比"没有内容"这件事本身更抢眼。
 */
.list-empty {
  margin: 0;
  /* 左右 0：卡片 8px 内边距 + 行内 4px 的净效果，正好落在勾选框起点上 */
  padding: 9px 0;
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-3);
}

.file-row {
  display: flex;
  align-items: center;
  gap: 8px;
  /* 行高写死 28，与脚本里的 ROW_HEIGHT 对齐：窗口化按 28 一行算才准 */
  height: 28px;
  box-sizing: border-box;
  padding: 3px 4px;
  margin: 0 -4px;
  border-radius: 4px;
  font-size: 12px;
  cursor: pointer;
}

.file-row:hover {
  background: var(--surface-hover);
}

/* 选中态要够显眼：中间那一栏画的是"哪一个文件的哪一半"，认错了就是对着别的文件做决定 */
.file-row.picked {
  background: var(--surface-selected);
}

/**
 * 路径拆成两段渲染，省略号落在目录上。
 *
 * 两个收缩系数差 100 倍是关键：flex 按「系数 × 基准宽度」分摊缺额，所以目录先被压到 0，
 * 之后才轮到文件名。反过来（整体右截断）先没的是文件名，而 `commands/diff.rs` 与
 * `commands/commit.rs` 在只剩 `src-tauri/src/comman...` 的时候长得一模一样。
 *
 * 两段各带一个省略号，所以空间不够时的中间形态是 `src-tauri/s…/diff.rs`。
 */
.file-path {
  display: flex;
  align-items: baseline;
  flex: 1;
  min-width: 0;
}

.file-path .dir {
  flex: 0 100 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-3);
}

.file-path .name {
  flex: 0 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.placeholder {
  display: flex;
  align-items: center;
  justify-content: center;
  height: 60vh;
}

.view-select {
  width: 84px;
}

.group-toolbar {
  display: flex;
  align-items: center;
  gap: 4px;
  margin: 0 -4px 8px;
}

.cl + .cl {
  margin-top: 8px;
}

.cl-head {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 26px;
  padding: 0 4px;
  border-bottom: 1px solid var(--border-soft);
  font-size: 11px;
  font-weight: 600;
  color: var(--text-2);
}

.cl-dot {
  flex: none;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  border: 1px solid var(--border);
  cursor: pointer;
}

.cl-dot.on {
  background: var(--text-2);
  border-color: var(--text-2);
}

.cl-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cl-name-edit {
  flex: 1;
  min-width: 0;
}

.cl-count {
  flex: none;
  font-family: var(--font-mono);
  font-weight: 400;
  color: var(--text-3);
}
</style>
