<script setup lang="ts">
import { computed, h, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import dayjs from "dayjs";
import {
  NAlert,
  NButton,
  NDropdown,
  NEmpty,
  NIcon,
  NSpace,
  NSpin,
  NTag,
  useDialog,
  useMessage,
  type DropdownOption,
} from "naive-ui";
import ChevronDownIcon from "@vicons/tabler/es/ChevronDown";
import ChevronRightIcon from "@vicons/tabler/es/ChevronRight";
import ShieldIcon from "@vicons/tabler/es/Shield";
import ShieldCheckIcon from "@vicons/tabler/es/ShieldCheck";
import ShieldXIcon from "@vicons/tabler/es/ShieldX";
import CommitGraphPanel from "@/components/CommitGraphPanel.vue";
import CommitDetail from "@/components/CommitDetail.vue";
import FilterBar from "@/components/FilterBar.vue";
import { useCommitStore } from "@/stores/commits";
import { useDetailStore } from "@/stores/detail";
import { useInlineDetail } from "@/composables/useInlineDetail";
import { useReposStore } from "@/stores/repos";
import { useWriteStore } from "@/stores/write";
import { specFor } from "@/api/spec";
import { signVerify } from "@/api/sign";
import { wrapError } from "@/api/client";
import { usePrefsStore } from "@/stores/prefs";
import { usePaneDivider } from "@/composables/usePaneDivider";
import { isTypingTarget } from "@/shortcuts";
import { formatBytes } from "@/format";
import type { Commit, CommitFilter } from "@/api/commit";
import type { Change, ChangeStatus } from "@/api/detail";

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

/**
 * 行内展开：一次只展开一条，展开面板插在该行下面。
 *
 * 它把列表的等高模型打破了——面板之后的所有行都要下移，滚动窗口的"第几行"
 * 也不能再直接拿 `y / 行高` 算。所以下面所有坐标都走 `rowTop()` / `indexAt()`
 * 这两个函数，而不是继续乘行高。分支图那边同步吃一个 `extra` prop，否则图和行会错开一整块。
 */
const inline = useInlineDetail();
const INLINE_LINE_H = 22;
const INLINE_MAX_FILES = 7;

const inlineIndex = computed(() => {
  const sha = inline.sha.value;
  if (sha === null) return -1;
  return commitStore.commits.findIndex((c) => c.id === sha);
});

/**
 * 面板高度按"已知的文件数"算，不等 DOM 量。
 *
 * 量的方式（ResizeObserver）会让滚动高度在渲染后跳一次，而且这个高度直接参与
 * 窗口计算，跳的那一帧会错位。文件的条数是拿得到的数据，按它算就是确定的：
 * 头 28 + 每条 22 + 折行提示 20 + 上下内边距 16。
 */
const inlineHeight = computed(() => {
  if (inline.sha.value === null) return 0;
  const head = 8 + 28 + 8;
  if (inline.loading.value || inline.error.value !== null || inline.detail.value === null) {
    return head + 22;
  }
  const total = inline.detail.value.totalChanges;
  const shown = Math.min(inline.changes.value.length, INLINE_MAX_FILES);
  const more = total > shown ? 20 : 0;
  return head + shown * INLINE_LINE_H + more;
});

const inlineExtra = computed(() =>
  inlineIndex.value >= 0 ? { index: inlineIndex.value, height: inlineHeight.value } : null,
);

/** 第 i 行顶部的 y（展开面板只顶开它后面的行） */
function rowTop(index: number): number {
  const shift = inlineIndex.value >= 0 && index > inlineIndex.value ? inlineHeight.value : 0;
  return index * ROW_HEIGHT + shift;
}

/** y 落在第几行：展开面板那一段算作"展开行的下一行" */
function indexAt(y: number): number {
  if (inlineIndex.value < 0 || inlineHeight.value === 0) return Math.floor(y / ROW_HEIGHT);
  const panelTop = (inlineIndex.value + 1) * ROW_HEIGHT;
  const panelBottom = panelTop + inlineHeight.value;
  if (y < panelTop) return Math.floor(y / ROW_HEIGHT);
  if (y < panelBottom) return inlineIndex.value + 1;
  return inlineIndex.value + 1 + Math.floor((y - panelBottom) / ROW_HEIGHT);
}

const listHeight = computed(
  () => commitStore.commits.length * ROW_HEIGHT + (inlineIndex.value >= 0 ? inlineHeight.value : 0),
);

/** 当前该渲染 [start, end) 这一段 */
const visible = computed(() => {
  const total = commitStore.commits.length;
  if (total === 0) return { start: 0, end: 0 };
  // 首帧还没量到视口高度时先按一屏的量给，别让用户先看见一段空白
  const height = graphViewportHeight.value ?? ROW_HEIGHT * 40;
  const from = scrollTop.value - rowsTop.value;
  const start = Math.max(0, indexAt(from) - OVERSCAN);
  const end = Math.min(total, indexAt(from + height) + 1 + OVERSCAN);
  return { start, end: Math.max(start, end) };
});
const padTop = computed(() => rowTop(visible.value.start));
const padBottom = computed(() =>
  Math.max(0, listHeight.value - rowTop(visible.value.end)),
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
  const top = rowTop(index);
  const bottom = top + ROW_HEIGHT;
  if (top < el.scrollTop) el.scrollTop = top;
  else if (bottom > el.scrollTop + el.clientHeight) el.scrollTop = bottom - el.clientHeight;
  // 同步更新窗口：等 scroll 事件那一帧才更新的话，按方向键会先闪一下空白
  scrollTop.value = el.scrollTop;
}

/* ---- 行内展开 ---- */

const STATUS_LETTER: Record<ChangeStatus, string> = {
  add: "A",
  modify: "M",
  delete: "D",
  rename: "R",
  copy: "C",
  typechange: "T",
};

function statusLetter(status: ChangeStatus) {
  return STATUS_LETTER[status];
}

function toggleInline(commit: Commit) {
  if (repoId.value === null) return;
  const opening = inline.sha.value !== commit.id;
  void inline.toggle(repoId.value, commit.id);
  if (!opening) return;
  // 行内展开和底部详情是同一份改动的两种看法：同时开会把列表纵向空间吃光，开一个就收另一个
  if (detail.sha !== null) detail.close();
  // 展开后把面板底边拉进视口：点在最后一行上时面板会落在屏幕外，看着像没反应
  void nextTick(() => {
    const el = scrollEl.value;
    const at = inlineIndex.value;
    if (!el || at < 0) return;
    const bottom = rowTop(at) + ROW_HEIGHT + inlineHeight.value;
    if (bottom > el.scrollTop + el.clientHeight) {
      el.scrollTop = bottom - el.clientHeight;
      scrollTop.value = el.scrollTop;
    }
  });
}

/** 点面板里的文件：下方详情栏打开这条提交并定位到该文件 */
function openInlineFile(commit: Commit, change: Change) {
  if (repoId.value === null || change.gitlink) return;
  // 点的是行内清单里的某个文件：交给 open 作为首选，清单落地后不会再跳回第一个文件
  void detail.open(repoId.value, commit.id, commit, change);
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
}

function pick(sha: string) {
  const commit = commitStore.commits.find((c) => c.id === sha) ?? null;
  if (detail.sha === sha) { detail.close(); return; }
  if (repoId.value === null) return;
  void detail.open(repoId.value, sha, commit);
  // 底部面板弹出会把列表视口从下方截掉一截：刚点的那行若靠下，会被面板盖住。
  // 等面板 DOM 落定、clientHeight 变小之后再把它滚回可视区。
  const index = commitStore.commits.findIndex((c) => c.id === sha);
  if (index >= 0) void nextTick(() => revealIndex(index));
}

/**
 * 提交列表的列宽——固定值，不提供拖拽。
 *
 * 主体列 `1fr` 吃掉剩余宽度，其余列定宽：描述本来就要尽量宽，其余四列的内容长度
 * （短 SHA、用户名、相对时间）都是可预期的，拖动改宽的实际收益比不上它的代价
 * ——窄窗口里拖两下就把描述挤没了，手柄还挡在表头文字右侧容易误触。
 */
const COLUMN_WIDTHS = { refs: 200, sha: 80, author: 100, time: 120 } as const;

/**
 * 列可见性。关掉的列在栅格里收敛成 0px，
 * 表头与单元格也一并条件渲染——只收宽度不摘节点的话，`col-header > span + span`
 * 的左内边距还会漏出来。
 */
const columnVisible = computed(() => ({
  refs: prefs.value.refs,
  sha: prefs.value.sha,
  author: prefs.value.author,
  time: prefs.value.time,
}));

const gridCols = computed(() => {
  const visible = columnVisible.value;
  const fixed = (key: keyof typeof COLUMN_WIDTHS) =>
    visible[key] ? `${COLUMN_WIDTHS[key]}px` : "0px";
  return ["1fr", fixed("refs"), fixed("sha"), fixed("author"), fixed("time")].join(" ");
});

/**
 * 引用列最多并排几个。
 *
 * 2 而不是 3：`main` + `origin/main` 这种常见组合已经占满 ~110px，
 * 再塞一个就会被压成 `origin/HE…`，反而谁也读不出来。多的折成 +N，
 * 整串名字（含被折掉的）挂在 title 上。
 */
const REF_SHOWN = 2;

function refTitle(commit: Commit): string {
  const names = commit.refs.map((b) => b.name);
  if (commit.head && !commit.refs.some((b) => b.head)) names.unshift("HEAD");
  return names.join("  ");
}

function signIcon(status: string) {
  if (status === "G") return ShieldCheckIcon;
  if (status === "B" || status === "X" || status === "Y") return ShieldXIcon;
  return ShieldIcon;
}

async function verifySignature(sha: string) {
  if (repoId.value === null) return;
  try {
    const sig = await signVerify(repoId.value, sha);
    dialog.info({
      title: `提交验签 · ${sig.label}`,
      content: () =>
        h("div", { style: "display:flex;flex-direction:column;gap:8px;font-size:12px" }, [
          sig.signer ? h("div", `签名者：${sig.signer}`) : null,
          sig.fingerprint ? h("div", `指纹：${sig.fingerprint}`) : null,
          h(
            "pre",
            {
              style:
                "white-space:pre-wrap;word-break:break-all;margin:0;font-family:var(--font-mono);max-height:280px;overflow:auto",
            },
            sig.output,
          ),
        ]),
    });
  } catch (err) {
    message.error(wrapError(err).message);
  }
}

/**
 * 详情栏的分栏高度（底部面板）。
 *
 * 详情放在列表下方而不是右侧：历史列表的列宽是 "描述 1fr + 四个定宽列"，
 * 右侧再插一栏会把描述列挤到只剩两枚标签（窗口 1440 时列表只剩 ~700px）。
 * 底部面板横向占满内容区，列表列宽不再随详情开合变化；代价是纵向列表可见行数变少。
 *
 * 默认 48%、下限 25%（再低 diff 只剩几行）、上限 68%（再高列表明细就读不成）。
 * 纵向不套"补集下限"：min/max 两端已经同时保住面板与列表的可用高度。
 *
 * 键名带 v2：旧的 45% 偏好是在没有提交头内联关闭按钮、正文不折叠的版本下拖出来的，
 * 换新键让默认高度按这版的视觉重新生效；用户再拖仍然会记住。
 */
const splitContainer = ref<HTMLElement | null>(null);
const divider = usePaneDivider({
  container: splitContainer,
  storageKey: "git-tidy:history:detail-bottom-v2",
  fallback: 0.48,
  min: 0.25,
  max: 0.68,
  unit: "ratio",
  // 底部面板：高度是从容器底边量过来的，不写这个，拖动会跟手反着走
  axis: "y",
  anchor: "end",
  containerMinWidth: 0,
});
const showDetail = computed(() => detail.sha !== null);

// 底部详情打开时收起行内展开面板，避免两个文件清单同时占纵向空间
watch(showDetail, (open) => {
  if (open) inline.close();
});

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

/**
 * 提交时间的相对格式（对齐 IDEA 的写法）：今天 / 昨天 带前缀，同年省年份，
 * 跨年才写全。原来统一 `MM-DD HH:mm` 有个实在的问题——一次 rebase 出来的
 * 十几条时间完全相同，看不出先后；加了「今天/昨天」至少能把"刚提交的"挑出来。
 */
function formatTime(ts: number): string {
  const at = dayjs(ts * 1000);
  const now = dayjs();
  const days = now.startOf("day").diff(at.startOf("day"), "day");
  if (days === 0) return `今天 ${at.format("HH:mm")}`;
  if (days === 1) return `昨天 ${at.format("HH:mm")}`;
  if (at.isSame(now, "year")) return at.format("MM-DD HH:mm");
  return at.format("YYYY-MM-DD");
}

function fullTime(ts: number): string {
  return dayjs(ts * 1000).format("YYYY-MM-DD HH:mm:ss");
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
  // 详情从关闭变为打开时，面板会占掉列表下方一截；等它落定后再确认一次选中行可见
  void nextTick(() => revealIndex(index));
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
  inline.close();
  resetScroll();
  void commitStore.applyFilter(repoId.value, next);
}

function clearFilter() {
  if (repoId.value === null) return;
  detail.close();
  inline.close();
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

/** 分支图所需的图行不在这里铺成数组：面板按可见窗口现查 store 的 Map，翻页时不必全量重组 */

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
  inline.close();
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
            <n-button size="small" class="banner-retry" @click="commitStore.open(repoId)">重试</n-button>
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
                :commits="commitStore.commits"
                :row-for="commitStore.rowFor"
                :lanes="commitStore.graphLanes"
                :selected-sha="detail.sha"
                :scroll-top="scrollTop"
                :offset-top="rowsTop"
                :viewport-height="graphViewportHeight"
                :extra="inlineExtra"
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

              <!-- 列标题行：只读，列宽固定（拖动改宽在窄窗口里容易拽半截、也容易误触） -->
              <div class="col-header" :style="{ gridTemplateColumns: gridCols }">
                <span class="hdr-subject">描述</span>
                <span v-if="prefs.refs" class="hdr-refs">引用</span>
                <span v-if="prefs.sha" class="hdr-sha">SHA</span>
                <span v-if="prefs.author" class="hdr-author">作者</span>
                <span v-if="prefs.time" class="hdr-time">时间</span>
              </div>

              <!-- 窗口化：上占位块把行区顶到该在的位置，下面那个撑出剩余高度 -->
              <div ref="rowsEl" class="rows-pad" :style="{ height: `${padTop}px` }" />
              <!--
                行与展开面板成对渲染：面板是行的兄弟节点而不是子节点，否则那 36px
                的固定行高会被撑破，虚拟化的等高模型与分支图的 y 坐标就全乱了。
              -->
              <template v-for="commit in visibleCommits" :key="commit.id">
                <div
                  class="commit-row"
                  :class="{ selected: commit.id === detail.sha, 'merge-row': commit.merge }"
                  :style="{ gridTemplateColumns: gridCols }"
                  @click="pick(commit.id)"
                  @contextmenu.prevent="openMenu($event, commit.id)"
                >
                  <!-- 描述列（flex 占满） -->
                  <div class="col-subject">
                    <button
                      class="row-caret"
                      :class="{ open: inline.sha.value === commit.id }"
                      :title="inline.sha.value === commit.id ? '收起改动清单' : '就地查看改动文件'"
                      :aria-expanded="inline.sha.value === commit.id"
                      @click.stop="toggleInline(commit)"
                    >
                      <n-icon
                        :component="inline.sha.value === commit.id ? ChevronDownIcon : ChevronRightIcon"
                        size="14"
                      />
                    </button>
                    <n-tag :type="typeColor(commit)" size="small" :bordered="false" class="type-tag">
                      {{ typeLabel(commit) }}
                    </n-tag>
                    <n-tag v-if="commit.scope" size="small" :bordered="false" class="scope-tag" :title="commit.scope">
                      {{ commit.scope }}
                    </n-tag>
                    <n-tag v-else-if="commit.merge" type="warning" size="small" :bordered="false" class="scope-tag">merge</n-tag>
                    <span v-else class="scope-tag ghost" />
                    <n-tag v-if="commit.breaking" type="error" size="small" :bordered="false">!</n-tag>
                    <span class="subject" :title="commit.subject">{{ commit.subject }}</span>
                    <button
                      v-if="commit.signature"
                      class="sign-mark"
                      :class="commit.signature.status"
                      :title="`${commit.signature.label}${commit.signature.signer ? ` · ${commit.signature.signer}` : ''}｜点击验签`"
                      @click.stop="verifySignature(commit.id)"
                    >
                      <n-icon :component="signIcon(commit.signature.status)" size="13" />
                    </button>
                  </div>
                  <!-- 引用列：右对齐，紧贴作者列，描述因此能整列左对齐 -->
                  <div v-if="prefs.refs" class="col-refs" :title="refTitle(commit)">
                    <span v-if="commit.head && !commit.refs.some((b) => b.head)" class="badge current">HEAD</span>
                    <span
                      v-for="badge in commit.refs.slice(0, REF_SHOWN)"
                      :key="`${badge.kind}:${badge.name}`"
                      class="badge"
                      :class="[badge.kind, { head: badge.head }]"
                    >{{ badge.name }}</span>
                    <span v-if="commit.refs.length > REF_SHOWN" class="badge more">
                      +{{ commit.refs.length - REF_SHOWN }}
                    </span>
                  </div>
                  <!-- SHA 列 -->
                  <code v-if="prefs.sha" class="col-sha">{{ commit.id.slice(0, 8) }}</code>
                  <div v-else class="col-sha" />
                  <!-- 作者列 -->
                  <span v-if="prefs.author" class="col-author">{{ commit.authorName }}</span>
                  <div v-else class="col-author" />
                  <!-- 时间列 -->
                  <span v-if="prefs.time" class="col-time" :title="fullTime(commit.time)">{{ formatTime(commit.time) }}</span>
                  <div v-else class="col-time" />
                </div>

                <!-- 行内展开：高度必须与 `inlineHeight` 的算式逐像素对上 -->
                <div
                  v-if="inline.sha.value === commit.id"
                  class="inline-panel"
                  :style="{ height: `${inlineHeight}px` }"
                >
                  <div class="inline-head">
                    <span class="inline-count">
                      {{ inline.detail.value?.totalChanges ?? 0 }} 个文件
                    </span>
                    <span v-if="inline.detail.value" class="inline-stat">
                      <b class="plus">+{{ inline.detail.value.addedTotal }}</b>
                      <b class="minus">−{{ inline.detail.value.deletedTotal }}</b>
                    </span>
                    <span v-if="inline.detail.value?.merge" class="inline-note">相对第一父</span>
                    <span class="grow" />
                    <n-button quaternary size="tiny" @click.stop="inline.close()">收起</n-button>
                  </div>
                  <div v-if="inline.loading.value" class="inline-hint">读取改动清单…</div>
                  <div v-else-if="inline.error.value" class="inline-hint err">
                    {{ inline.error.value.message }}
                  </div>
                  <template v-else>
                    <button
                      v-for="change in inline.changes.value.slice(0, INLINE_MAX_FILES)"
                      :key="`${change.status}:${change.path}`"
                      class="inline-file"
                      :title="`${change.path}${change.oldPath ? `（原 ${change.oldPath}）` : ''}`"
                      @click.stop="openInlineFile(commit, change)"
                    >
                      <span class="file-status" :class="change.status">{{ statusLetter(change.status) }}</span>
                      <span class="file-path">
                        {{ change.oldPath ? `${change.oldPath} → ${change.path}` : change.path }}
                      </span>
                      <span v-if="change.lfs" class="file-stat muted">LFS · {{ formatBytes(change.lfs.size) }}</span>
                      <span v-else-if="change.binary" class="file-stat muted">二进制</span>
                      <span v-else-if="change.added !== null" class="file-stat">
                        <b class="plus">+{{ change.added }}</b>
                        <b class="minus">−{{ change.deleted ?? 0 }}</b>
                      </span>
                    </button>
                    <div
                      v-if="(inline.detail.value?.totalChanges ?? 0) > INLINE_MAX_FILES"
                      class="inline-more"
                    >
                      还有
                      {{ (inline.detail.value?.totalChanges ?? 0) - INLINE_MAX_FILES }}
                      个文件，点下方详情看全部
                    </div>
                  </template>
                </div>
              </template>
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

        <!-- 提交详情面板（底部）：横向占满，高度由分隔条拖动；标题与关闭按钮并入提交头 -->
        <div
          v-if="showDetail"
          class="detail-pane"
          :style="{ height: `${divider.size.value * 100}%` }"
        >
          <div class="detail-scroll">
            <commit-detail
              :repo-id="repoId"
              :commit="selectedCommit"
              @verify="verifySignature"
              @close="detail.close()"
            />
          </div>
        </div>
      </div>

      <!-- 状态行 -->
      <n-space align="center" class="status-line">
        <span class="muted">共 {{ commitStore.total }} 条</span>
        <span v-if="commitStore.commits.length" class="muted">已读出 {{ commitStore.commits.length }} 条</span>
        <span v-if="commitStore.graphLoading" class="muted">历史走向读取中…</span>
        <span v-if="commitStore.truncated" class="scanned">只显示最近 20,000 条，请用筛选缩小范围</span>
        <template v-if="commitStore.error && hasRows">
          <span class="muted">读取历史失败：{{ commitStore.error.message }}</span>
          <n-button size="small" @click="commitStore.open(repoId)">重试</n-button>
        </template>
        <n-spin v-else-if="commitStore.loading" size="small" />
        <span v-else-if="hasRows && !commitStore.truncated" class="muted">已全部加载</span>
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

/* ---- 历史主体：上方滚动区 + 下方详情面板 ---- */
.history-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

/* ---- 唯一的滚动区：分支图与列表共享 ---- */
.scroll-area {
  flex: 1;
  min-height: 0;
  min-width: 0;
  overflow-y: auto;
  overflow-x: hidden;
  display: flex;
  gap: 0;
  /*
   * 默认的 stretch 会把左右两列拉成和滚动区一样高，内容比它高时就溢出：
   * 列头 sticky 的容纳块只剩视口那 240px，容器一滚它就被带走了。
   * 让子项按内容撑高，sticky 才有可粘的高度范围。
   */
  align-items: flex-start;
}

/* ---- 左列：分支图（sticky 让它在水平方向不动） ---- */
.graph-column {
  flex: none;
  position: sticky;
  left: 0;
  z-index: 1;
  background: var(--surface-app);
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

/* ---- 分隔条（横向，拖的是底部面板高度） ---- */
.divider {
  flex: none;
  height: 3px;
  cursor: row-resize;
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
  inset: -6px 0;
}

/* ---- 详情面板（底部） ---- */
.detail-pane {
  flex: none;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.detail-scroll {
  flex: 1;
  min-height: 0;
  overflow: hidden;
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

/**
 * 合并提交整行压暗（学 IDEA）。
 *
 * 一次 rebase / 拉取会带进成批的「Merge remote-tracking branch …」，
 * 它们和业务提交一样重的话，一屏里真正的改动就被淹没了。压到半透明之后，
 * 扫读时视线会自然跳过它们；hover 或选中时恢复满色，不影响看细节。
 *
 * 压的是行内每个格子而不是行本身：直接 `opacity` 在 `.commit-row` 上会连
 * hover 底与选中底一起变淡，选中的那行看起来像半坏掉。
 */
.commit-row.merge-row > * {
  opacity: 0.55;
  transition: opacity 120ms ease;
}

.commit-row.merge-row:hover > *,
.commit-row.merge-row.selected > * {
  opacity: 1;
}

/**
 * 展开箭头：常驻但压暗，hover / 展开时提亮。
 *
 * 不做"hover 才出现"——那样每行都会因为鼠标经过而横向抖一下，
 * 而它只占 16px，常驻反而更安静。
 */
.row-caret {
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 22px;
  margin-left: -4px;
  padding: 0;
  border: 0;
  border-radius: 4px;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  opacity: 0.4;
  transition: opacity 120ms ease, background 120ms ease, color 120ms ease;
}

.commit-row:hover .row-caret {
  opacity: 0.9;
}

.row-caret:hover {
  background: var(--surface-sunken);
  opacity: 1;
}

.row-caret.open {
  opacity: 1;
  color: var(--accent);
}

/* ---- 行内展开面板 ---- */
.inline-panel {
  box-sizing: border-box;
  /* 高度由 inlineHeight 算好并内联：这里多一个像素的 padding 都会让下面的行错位 */
  padding: 8px 12px;
  overflow: hidden;
  background: var(--surface-sunken);
  border-bottom: 1px solid var(--border-soft);
}

.inline-head {
  display: flex;
  align-items: center;
  gap: 10px;
  height: 28px;
  font-size: 12px;
}

.inline-count {
  font-weight: 600;
  color: var(--text-1);
}

.inline-stat {
  display: flex;
  gap: 8px;
  font-family: var(--font-mono);
  font-size: 11px;
}

.plus {
  color: var(--ok-text);
  font-weight: 600;
}

.minus {
  color: var(--error-text);
  font-weight: 600;
}

.inline-note {
  font-size: 11px;
  color: var(--warn-text);
}

.grow {
  flex: 1;
}

.inline-hint {
  display: flex;
  align-items: center;
  height: 22px;
  font-size: 11.5px;
  color: var(--text-3);
}

.inline-hint.err {
  color: var(--error-text);
}

.inline-file {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  height: 22px;
  padding: 0 6px;
  border: 0;
  border-radius: 4px;
  background: transparent;
  color: var(--text-1);
  font-size: 12px;
  text-align: left;
  cursor: pointer;
}

.inline-file:hover {
  background: var(--surface-hover);
}

.file-status {
  flex: none;
  width: 12px;
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  color: var(--text-3);
}

.file-status.add { color: var(--ok-text); }
.file-status.delete { color: var(--error-text); }
.file-status.rename,
.file-status.copy { color: var(--code-type); }
.file-status.modify { color: var(--warn-text); }

.file-path {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.file-stat {
  flex: none;
  display: flex;
  gap: 6px;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-3);
}

.inline-more {
  display: flex;
  align-items: center;
  height: 20px;
  padding-left: 2px;
  font-size: 11px;
  color: var(--text-3);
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

/* 引用列表头与内容一起靠右，时间同理——右对齐的列，表头也该靠右 */
.col-header .hdr-refs,
.col-header .hdr-time {
  justify-content: flex-end;
}

.col-subject {
  display: flex;
  align-items: center;
  gap: 4px;
  overflow: hidden;
  min-width: 0;
  padding-right: 8px;
}

/**
 * 引用列：右对齐，紧贴作者列。
 *
 * 徽标原来跟在描述后面，一屏里每行的描述起点都不一样（有的前面挂 1 个徽标、
 * 有的挂 3 个），扫读时眼睛每次都要重新找起点。挪成独立列之后描述统一左对齐，
 * 分支名反而因为右对齐形成了一条竖线，两头都好扫。
 */
.col-refs {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 4px;
  min-width: 0;
  overflow: hidden;
  padding-right: 10px;
}

/**
 * 类型与作用域两枚徽标固定宽度。
 *
 * 不固定的话描述文字起点会随徽标内容漂移（`feat` 44px、`refactor` 62px、
 * `non-scope` 又不一样），一整列看下来是一条锯齿边——把引用列挪出来本就是为了
 * 让描述能整列左对齐，徽标不收口等于白挪。宽度按最长的那几个定：
 * type 取 `refactor`，scope 取 `distribution`，放不下时省略号 + title 兜底。
 */
.type-tag {
  flex: none;
  width: 56px;
  justify-content: center;
}

.scope-tag {
  flex: none;
  width: 78px;
  justify-content: center;
}

.scope-tag :deep(.n-tag__content) {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

/**
 * 没有 scope 的提交占一个同宽的透明位。
 *
 * 不占位的话，这一行的描述会比上下行往左跳 78px——`prefs` 里九成的行都带
 * scope，一条不带的就成了一道缺口。空位不画任何东西，只保对齐。
 * 合并提交用它这一格放 `merge` 标，同样对齐。
 */
.scope-tag.ghost {
  display: block;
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

.sign-mark {
  flex: none;
  display: inline-flex;
  align-items: center;
  border: 0;
  padding: 0 2px;
  background: transparent;
  color: var(--warn-text);
  cursor: pointer;
}

.sign-mark.G {
  color: var(--ok-text);
}

.sign-mark.B,
.sign-mark.X,
.sign-mark.Y {
  color: var(--error-text);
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

/**
 * 引用列里的徽标允许收缩。
 *
 * `justify-content: flex-end` + `overflow: hidden` 的组合在内容超宽时裁的是**左边**——
 * 三个徽标塞进 170px 时，第一个 `main` 会被切成 `lain`（实测过）。允许收缩之后
 * 每个徽标各自出省略号，边和名字都还在，比整块被切掉一半诚实。
 */
.col-refs .badge {
  flex: 0 1 auto;
  min-width: 32px;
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
  text-align: right;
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

.banner-retry {
  margin-top: 8px;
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