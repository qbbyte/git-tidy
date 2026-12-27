<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import {
  NAlert,
  NAutoComplete,
  NButton,
  NCheckbox,
  NDropdown,
  NIcon,
  NInput,
  NSelect,
  NSpace,
  NSpin,
  NTag,
  useDialog,
  type DropdownOption,
} from "naive-ui";
import ChevronDownIcon from "@vicons/tabler/es/ChevronDown";
import CircleCheckIcon from "@vicons/tabler/es/CircleCheck";
import DotsIcon from "@vicons/tabler/es/Dots";
import GripVerticalIcon from "@vicons/tabler/es/GripVertical";
import CloseIcon from "@vicons/tabler/es/X";
import { wrapError, type GitTidyError } from "@/api/client";
import { messageCheck, type Draft, type Spec, type Violation } from "@/api/spec";
import {
  commitSplit,
  splitContext,
  type SplitContext,
  type SplitReport,
} from "@/api/split";
import type { WorkingFile } from "@/api/status";
import { AiCancelled, requestCommitGroups, type GeneratedGroup } from "@/api/ai";
import { GROUP_MAX_DIFF_CHARS, shrinkDiff, type ShrunkDiff } from "@/lib/ai";
import { usePrefsStore } from "@/stores/prefs";

/**
 * AI 拆分提交工作台（提交页的页内模式，不再是弹窗）。
 *
 * 这里只负责"让用户看清并改对"：分组、描述、文件归属都必须在提交前摊开。
 * 合规判定仍由 Rust 侧 `message_check` 给出，真正的落库由 `commit_split` 一次性完成；
 * 任何一组失败，后端会整批回退，工作区里的改动原地不动。
 *
 * 生命周期：父级用 `v-if` 挂进来就是进入拆分模式，卸载即返回普通提交；
 * 分组草稿在 localStorage 里，离开后回来只要文件指纹没变就照样还原。
 */
const props = defineProps<{
  repoId: number;
  spec: Spec | null;
  scopes: string[];
  locked: boolean;
}>();
const emit = defineEmits<{
  (event: "back"): void;
  (event: "committed"): void;
}>();

interface EditableGroup {
  key: number;
  type: string | null;
  scope: string;
  description: string;
  body: string;
  footer: string;
  paths: string[];
}

/**
 * 分组草稿缓存：存的是"用户调好的分组"，不是 AI 的原始结果。
 *
 * 键按仓库隔离（`git-tidy:` 前缀沿用其它 composable 的约定）。指纹取当前文件清单的
 * 路径 + 状态并排序——只要文件有增删改、状态有变化就重新分组；否则直接复用上次的
 * 分组，既不重调 AI，也不冲掉用户手动改过的描述与归属。
 *
 * 存 localStorage 而非 preferences.json：这是一次拆分的中间态，跟着浏览器走即可，
 * 不该混进跨设备同步的个人偏好里。读写都吞异常——隐私模式 / 配额满不该拖垮工作台。
 */
interface SplitDraft {
  fingerprint: string;
  groups: EditableGroup[];
}

const DRAFT_KEY_PREFIX = "git-tidy:split-draft:";

function draftKey(repoId: number): string {
  return `${DRAFT_KEY_PREFIX}${repoId}`;
}

/** 文件清单指纹：路径 + 两套状态 + 改名来源，排序后拼接，顺序变化不算改动 */
function fingerprintOf(files: WorkingFile[]): string {
  return files
    .map((file) =>
      [file.path, file.indexStatus, file.worktreeStatus, file.fromPath ?? "", file.untracked ? "u" : ""].join(":"),
    )
    .sort()
    .join("|");
}

function readDraft(repoId: number, fingerprint: string): EditableGroup[] | null {
  try {
    const raw = localStorage.getItem(draftKey(repoId));
    if (!raw) return null;
    const draft = JSON.parse(raw) as SplitDraft;
    if (draft.fingerprint !== fingerprint || !Array.isArray(draft.groups)) return null;
    // 结构坏了就当没缓存——不能让一份坏草稿把提交按钮的校验绕过去
    if (!draft.groups.every((g) => g && typeof g.description === "string" && Array.isArray(g.paths))) {
      return null;
    }
    return draft.groups;
  } catch {
    return null;
  }
}

function saveDraft(repoId: number, fingerprint: string, groups: EditableGroup[]): void {
  try {
    localStorage.setItem(draftKey(repoId), JSON.stringify({ fingerprint, groups } satisfies SplitDraft));
  } catch {
    // 存不下只是下次要重新分组，不值得提示
  }
}

function clearDraft(repoId: number): void {
  try {
    localStorage.removeItem(draftKey(repoId));
  } catch {
    // 清不掉也一样：指纹变了就不会再被复用
  }
}

const dialog = useDialog();
const prefsStore = usePrefsStore();

/** 输入停顿后再发 IPC：每组一次校验，逐字符发会变成一串无关紧要的请求 */
const CHECK_DELAY_MS = 250;

/** 组内文件一次最多铺几行，再多就先折叠，免得一张卡片占一串屏 */
const FILES_PREVIEW_LIMIT = 4;

/** 右侧 diff 单文件最多画多少行：再长也只影响这个文件，不至于把整页卡住 */
const MAX_DIFF_LINES = 3000;

const loading = ref(false);
const aiLoading = ref(false);
const submitting = ref(false);
const checking = ref(false);
const context = ref<SplitContext | null>(null);
const groups = ref<EditableGroup[]>([]);
const checks = ref<Record<number, { conformant: boolean; violations: Violation[] }>>({});
const error = ref<GitTidyError | null>(null);
const aiError = ref<string | null>(null);
/** 流式生成的累计正文：等待分组时显示，让人看见模型正在输出而不是干等 */
const aiStream = ref("");
const shrink = ref<ShrunkDiff | null>(null);
const success = ref<SplitReport | null>(null);
const unknownFromAi = ref<string[]>([]);
const duplicateFromAi = ref<string[]>([]);
/** 未分组列表的批量勾选状态；目标组在选完文件后再定，避免逐个下拉点几十次 */
const selectedUnassigned = ref<string[]>([]);
const batchTargetKey = ref<number | null>(null);
/** 折叠起来的组：只影响展示，不参与校验与提交顺序 */
const collapsedGroups = ref<number[]>([]);
/** 文件超过预览上限后，用户点开过的组 */
const expandedFiles = ref<number[]>([]);
/** 展开了「正文与脚注」的组：默认收起，否则每张卡片都要多占好几行 */
const metaOpen = ref<number[]>([]);
/** 定位闪烁：底栏点拦截原因后，对应卡片短暂描边 */
const flashKey = ref<number | null>(null);
/** 左栏页签：分组卡片 / 未分组文件各有各的滚动范围，未分组不用翻到全部组后面找 */
const activeTab = ref<"groups" | "unassigned">("groups");
/** 右侧 diff 正在看的那个文件（左栏点文件行选中） */
const selectedPath = ref<string | null>(null);
/** 右侧 diff 的滚动容器：换文件后滚回顶部 */
const diffBody = ref<HTMLElement | null>(null);
/** 取消勾选、本次不提交的组 key；默认全部参与提交，没列在这里的都算选中 */
const excludedGroups = ref<number[]>([]);
/** 部分提交成功后的回执：工作台继续停在剩余分组上，顶部显示已落盘的提交 */
const partialSuccess = ref<SplitReport | null>(null);
/** 成功卡需要说明“还有剩余改动在工作区”的文件数：只在部分提交后刷新失败时非空 */
const leftoverCount = ref<number | null>(null);
/** 部分提交回执是否已被用户收起：只隐藏这条提示，不影响已提交内容或剩余分组 */
const partialDismissed = ref(false);
/** 左栏滚动容器：点击定位要按它滚到中间 */
const listScroll = ref<HTMLElement | null>(null);
/** 拖拽排序：来源组 key、当前插入位置（0..groups.length，等于组数表示插到末尾） */
const dragGroupKey = ref<number | null>(null);
const dropIndex = ref<number | null>(null);
/** 指针最近一次的纵坐标：拖到边缘自动滚动时，用它重新计算落点 */
let dragPointerY = 0;
let dragScrollFrame: number | null = null;
/** 提交中 / AI 重分组中不许拖：前者组序已定型，后者马上整体换掉 */
const canReorderGroups = computed(
  () => !submitting.value && !aiLoading.value && groups.value.length > 1,
);

let nextKey = 1;
/** 每组上一次校验时的草稿签名：只有签名变了才重新 message_check */
const checkedSigs = new Map<number, string>();
let checkTimer: ReturnType<typeof setTimeout> | undefined;
let flashTimer: ReturnType<typeof setTimeout> | undefined;
let checkSeq = 0;
/** error 是否由分组校验失败写入：校验恢复时只清这一类，别把提交失败的原因一起抹掉 */
let checkErrorShown = false;
/**
 * 每次重新加载自增。AI 分组最长要等 90 秒（且是"多久没有新数据"而不是总时长），
 * 期间用户可能关掉再打开、或切到别的仓库：在途请求回来时必须能认出自己已经过期，
 * 否则旧仓库的分组会盖在新界面上。
 */
let session = 0;
/** 每次发起 / 取消 AI 分组自增：取消只作废在途这一次请求，不影响已加载的 context 与现有卡片 */
let aiTask = 0;
/** 在途分组请求的中断器：取消时真的断掉连接，而不只是丢弃结果继续烧 token */
let aiAbort: AbortController | null = null;

const typeOptions = computed(() =>
  (props.spec?.types ?? []).map((value) => ({ label: value, value })),
);
const scopeOptions = computed(() => props.scopes);

const filesByPath = computed(() => {
  const map = new Map<string, WorkingFile>();
  for (const file of context.value?.files ?? []) map.set(file.path, file);
  return map;
});

/** 路径拆两段渲染：目录先省略、文件名完整，和提交页清单同一套说法 */
function dirOf(path: string): string {
  const cut = path.lastIndexOf("/");
  return cut === -1 ? "" : path.slice(0, cut + 1);
}

function baseOf(path: string): string {
  const cut = path.lastIndexOf("/");
  return cut === -1 ? path : path.slice(cut + 1);
}

/**
 * 紧凑状态短语：一列只够 4 个汉字，所以只取最要紧的一个词，完整说法挂在 title 里。
 * 顺序 = 重要程度：一个文件同时新增又修改时，先说「新增」比「新增/修改」更利于扫读。
 */
const STATE_ORDER = ["冲突", "重命名", "新增", "删除", "复制", "类型变更", "修改"];

function fileStateShort(file: WorkingFile | undefined): string {
  if (!file) return "已不在";
  if (file.conflict) return "冲突";
  if (file.fromPath) return "重命名";
  if (file.untracked) return "新增";
  const labels = new Set<string>();
  for (const status of [file.indexStatus, file.worktreeStatus]) {
    for (const char of status.trim()) labels.add(STATUS_LABEL[char] ?? char);
  }
  if (labels.size === 0) return "改动";
  return STATE_ORDER.find((label) => labels.has(label)) ?? [...labels][0];
}

/** 状态色与提交页的标签配色对齐：新增绿、删除橙、冲突红、重命名蓝，普通修改保持灰不抢眼 */
function fileStateTone(file: WorkingFile | undefined): string {
  const label = fileStateShort(file);
  if (label === "冲突") return "tone-error";
  if (label === "新增") return "tone-ok";
  if (label === "删除") return "tone-warn";
  if (label === "重命名" || label === "复制") return "tone-accent";
  return "";
}

function stripDiffPrefix(value: string, prefix: string): string {
  return value.startsWith(prefix) ? value.slice(prefix.length) : value;
}

/**
 * git 对含非 ASCII / 引号 / 控制字符的路径会整体加双引号并按字节转义（`\344\270\255` 这种）。
 * 这里按字节还原再用 UTF-8 解码，否则中文文件名在 diff 里永远对不上文件清单。
 */
function decodeGitPath(raw: string): string {
  const text = raw.trim();
  if (text.length < 2 || !text.startsWith('"') || !text.endsWith('"')) return text;
  const inner = text.slice(1, -1);
  const bytes: number[] = [];
  const encoder = new TextEncoder();
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (ch !== "\\") {
      bytes.push(...encoder.encode(ch));
      continue;
    }
    const next = inner[++i];
    if (next === undefined) break;
    if (next >= "0" && next <= "7") {
      bytes.push(parseInt(inner.slice(i, i + 3), 8));
      i += 2;
      continue;
    }
    if (next === "t") bytes.push(9);
    else if (next === "n") bytes.push(10);
    else if (next === "r") bytes.push(13);
    else if (next === "b") bytes.push(8);
    else if (next === "f") bytes.push(12);
    else if (next === "v") bytes.push(11);
    else bytes.push(...encoder.encode(next));
  }
  return new TextDecoder().decode(new Uint8Array(bytes));
}

/** 引号包裹的 `diff --git "a/…" "b/…"`：按引号取第二个 token */
function secondQuotedToken(rest: string): string | null {
  const tokens: string[] = [];
  let i = 0;
  while (i < rest.length && tokens.length < 2) {
    while (rest[i] === " ") i++;
    if (rest[i] !== '"') return null;
    let j = i + 1;
    while (j < rest.length) {
      if (rest[j] === "\\") {
        j += 2;
        continue;
      }
      if (rest[j] === '"') break;
      j++;
    }
    tokens.push(rest.slice(i, j + 1));
    i = j + 1;
  }
  return tokens.length === 2 ? tokens[1] : null;
}

/**
 * 一段 `diff --git` 段落对应的新路径（与工作区文件清单的 path 对齐）。
 *
 * 优先认 `rename to` / `+++ b/…` / `--- a/…`，都不行（二进制、纯权限变更等）再拆
 * 头行 `diff --git a/X b/X`。路径里带空格时头行靠 ` b/` 分界，不用正则硬猜。
 */
function diffPathFromChunk(chunk: string): string | null {
  const lines = chunk.split("\n");
  let fallback: string | null = null;
  for (const line of lines) {
    if (line.startsWith("@@")) break;
    if (line.startsWith("rename to ") || line.startsWith("copy to ")) {
      return stripDiffPrefix(decodeGitPath(line.slice(line.indexOf(" to ") + 4)), "b/");
    }
    if (line.startsWith("+++ ")) {
      const path = decodeGitPath(line.slice(4));
      if (path !== "/dev/null") return stripDiffPrefix(path, "b/");
    } else if (line.startsWith("--- ") && fallback === null) {
      const path = decodeGitPath(line.slice(4));
      if (path !== "/dev/null") fallback = stripDiffPrefix(path, "a/");
    }
  }
  if (fallback !== null) return fallback;
  const header = lines[0] ?? "";
  if (!header.startsWith("diff --git ")) return null;
  const rest = header.slice("diff --git ".length);
  const quoted = secondQuotedToken(rest);
  if (quoted !== null) return stripDiffPrefix(decodeGitPath(quoted), "b/");
  const cut = rest.indexOf(" b/");
  if (cut >= 0) return rest.slice(cut + 3);
  return null;
}

/** `context.diff` 按文件切片：右侧预览只画选中的那一个文件，不需要额外 IPC */
const diffByPath = computed(() => {
  const map = new Map<string, string>();
  const raw = context.value?.diff ?? "";
  if (!raw) return map;
  for (const chunk of raw.split(/^(?=diff --git )/m)) {
    if (!chunk.startsWith("diff --git ")) continue;
    const path = diffPathFromChunk(chunk);
    if (path !== null && !map.has(path)) map.set(path, chunk);
  }
  return map;
});

const selectedFile = computed(() =>
  selectedPath.value === null ? null : (filesByPath.value.get(selectedPath.value) ?? null),
);

/** 选中的文件当前属于第几组；null = 未分组 */
const selectedGroupIndex = computed(() => {
  const path = selectedPath.value;
  if (path === null) return null;
  const index = groups.value.findIndex((group) => group.paths.includes(path));
  return index === -1 ? null : index + 1;
});


/** 选中文件当前属于哪一组（按 key）；未分组返回 null */
function ownerKeyOf(path: string): number | null {
  return groups.value.find((group) => group.paths.includes(path))?.key ?? null;
}

/**
 * 右栏 diff 头部的归属菜单：看完 diff 发现归属不对，就地改到其他组或移出到未分组，
 * 不用回左栏翻文件行；当前所在项标「当前」，移出项在已未分组时禁用。
 */
const diffAssignOptions = computed<DropdownOption[]>(() => {
  const path = selectedPath.value;
  const current = path === null ? null : ownerKeyOf(path);
  const options: DropdownOption[] = groups.value.map((group, index) => {
    const base = `第 ${index + 1} 组${
      group.description.trim() ? `：${clipText(group.description.trim(), 12)}` : ""
    }`;
    return {
      label: group.key === current ? `${base}（当前）` : base,
      key: `group:${group.key}`,
      disabled: submitting.value,
    };
  });
  options.push(
    { type: "divider", key: "assign-divider" },
    {
      label: current === null ? "未分组（当前）" : "移出到未分组",
      key: "unassigned",
      disabled: submitting.value || current === null,
    },
  );
  return options;
});

/** 右栏改归属：改完顺手在左栏描边目标组并滚到最近位置，让人知道文件去了哪 */
function onDiffAssign(key: string | number) {
  const path = selectedPath.value;
  if (path === null || submitting.value) return;
  const raw = String(key);
  if (raw === "unassigned") {
    const owner = groups.value.find((group) => group.paths.includes(path));
    if (owner) removeFile(owner, path);
    return;
  }
  if (!raw.startsWith("group:")) return;
  const groupKey = Number(raw.slice("group:".length));
  if (!Number.isFinite(groupKey) || ownerKeyOf(path) === groupKey) return;
  assignFile(path, groupKey);
  markFlashGroup(groupKey);
  void nextTick(() => {
    if (activeTab.value !== "groups") return;
    listScroll.value
      ?.querySelector<HTMLElement>(`[data-group-key="${groupKey}"]`)
      ?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  });
}

interface DiffRow {
  kind: ReturnType<typeof diffLineKind>;
  text: string;
  oldNo: number | null;
  newNo: number | null;
}

/** 解析 `@@ -a,b +c,d @@` 拿到新旧起始行号；格式不对就返回 null（不画行号，不猜） */
function parseHunkStart(line: string): { oldNo: number; newNo: number } | null {
  const match = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
  if (!match) return null;
  return { oldNo: Number(match[1]), newNo: Number(match[2]) };
}

/**
 * 把 diff 原始行整理成带行号的渲染行：hunk 内按 `+` / `-` / 上下文分别推进新旧行号，
 * 文件头等元信息不占行号；顺带统计增删行数，给右侧标题栏的 +N −N 用。
 */
function buildDiffRows(lines: string[]): { rows: DiffRow[]; added: number; removed: number } {
  const rows: DiffRow[] = [];
  let oldNo: number | null = null;
  let newNo: number | null = null;
  let inHunk = false;
  let added = 0;
  let removed = 0;
  for (const line of lines) {
    let kind = diffLineKind(line);
    // hunk 内部的 `--- ` / `+++ ` 是改动正文（如删掉的 SQL 注释 `-- foo`），不是文件头
    if (inHunk && line.startsWith("--- ")) kind = "del";
    else if (inHunk && line.startsWith("+++ ")) kind = "add";
    if (kind === "hunk") {
      const start = parseHunkStart(line);
      oldNo = start ? start.oldNo : null;
      newNo = start ? start.newNo : null;
      inHunk = start !== null;
      rows.push({ kind, text: line, oldNo: null, newNo: null });
      continue;
    }
    if (kind === "meta" || !inHunk) {
      rows.push({ kind, text: line, oldNo: null, newNo: null });
      continue;
    }
    if (kind === "add") {
      added++;
      rows.push({ kind, text: line, oldNo: null, newNo });
      if (newNo !== null) newNo++;
      continue;
    }
    if (kind === "del") {
      removed++;
      rows.push({ kind, text: line, oldNo, newNo: null });
      if (oldNo !== null) oldNo++;
      continue;
    }
    rows.push({ kind, text: line, oldNo, newNo });
    if (oldNo !== null) oldNo++;
    if (newNo !== null) newNo++;
  }
  return { rows, added, removed };
}

const selectedDiff = computed(() => {
  const path = selectedPath.value;
  if (path === null) return null;
  const raw = diffByPath.value.get(path);
  if (raw === undefined) return null;
  const body = raw.endsWith("\n") ? raw.slice(0, -1) : raw;
  const all = body.split("\n");
  const clipped = all.length > MAX_DIFF_LINES;
  const parsed = buildDiffRows(clipped ? all.slice(0, MAX_DIFF_LINES) : all);
  return {
    rows: parsed.rows,
    added: parsed.added,
    removed: parsed.removed,
    total: all.length,
    clipped,
  };
});

const selectedDiffNotice = computed(() => {
  const path = selectedPath.value;
  if (path === null) return "";
  if ((context.value?.omitted ?? []).includes(path)) {
    return "这个未跟踪文件读不到正文（二进制、超大或符号链接），只能按文件名与状态判断归属。";
  }
  return "这个文件没有可展示的文本 diff：可能是二进制内容，或只改了权限 / 重命名。";
});

function diffLineKind(
  line: string,
): "meta" | "hunk" | "add" | "del" | "ctx" {
  if (line.startsWith("@@")) return "hunk";
  if (
    line.startsWith("diff --git ") ||
    line.startsWith("index ") ||
    line.startsWith("--- ") ||
    line.startsWith("+++ ") ||
    line.startsWith("new file mode ") ||
    line.startsWith("deleted file mode ") ||
    line.startsWith("old mode ") ||
    line.startsWith("new mode ") ||
    line.startsWith("similarity index ") ||
    line.startsWith("rename from ") ||
    line.startsWith("rename to ") ||
    line.startsWith("copy from ") ||
    line.startsWith("copy to ") ||
    line.startsWith("Binary files ") ||
    line.startsWith("\\")
  ) {
    return "meta";
  }
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "del";
  return "ctx";
}

function selectFile(path: string) {
  selectedPath.value = path;
}

/**
 * 右侧 diff 的默认选中：没有选中（或选中的文件已不在清单里）时，
 * 优先第 1 组第一个文件，其次未分组第一条；已有选中且还在就保留，不打扰正在看的东西。
 */
function ensureSelected() {
  if (selectedPath.value !== null && filesByPath.value.has(selectedPath.value)) return;
  const firstGroup = groups.value.find((group) => group.paths.length > 0);
  selectedPath.value = firstGroup?.paths[0] ?? unassigned.value[0]?.path ?? null;
}

const assigned = computed(() => {
  const set = new Set<string>();
  for (const group of groups.value) for (const path of group.paths) set.add(path);
  return set;
});

const unassigned = computed(() =>
  (context.value?.files ?? []).filter((file) => !assigned.value.has(file.path)),
);

const omitted = computed(() => context.value?.omitted ?? []);

/** 勾选参与本次提交的组：默认全部选中，取消勾选的组与未分组文件一起留在工作区 */
function isIncluded(key: number): boolean {
  return !excludedGroups.value.includes(key);
}

function toggleIncluded(key: number, checked: boolean) {
  if (checked) {
    excludedGroups.value = excludedGroups.value.filter((item) => item !== key);
  } else if (!excludedGroups.value.includes(key)) {
    excludedGroups.value = [...excludedGroups.value, key];
  }
}

const includedGroups = computed(() => groups.value.filter((group) => isIncluded(group.key)));
const includedCount = computed(() => includedGroups.value.length);

/** 组多时不用逐张卡点复选框：一键把全部组纳入本次提交 */
function selectAllGroups() {
  if (submitting.value) return;
  excludedGroups.value = [];
}

/** 一键取消全部组的参与勾选；底栏会提示至少勾选一组 */
function selectNoGroups() {
  if (submitting.value) return;
  excludedGroups.value = groups.value.map((group) => group.key);
}

/** 底栏说明：只选了一部分组时，明确告诉用户剩下的不会跟着进提交 */
const footerNote = computed(() => {
  if (includedCount.value === groups.value.length) {
    return `共 ${groups.value.length} 组 · 提交前会在本地按临时索引逐组落盘，失败整批回退`;
  }
  const skipped = new Set<string>();
  for (const group of groups.value) {
    if (isIncluded(group.key)) continue;
    for (const path of group.paths) skipped.add(path);
  }
  for (const file of unassigned.value) skipped.add(file.path);
  return skipped.size > 0
    ? `本次提交所选 ${includedCount.value} 组 · 其余 ${skipped.size} 个文件留在工作区`
    : `本次提交所选 ${includedCount.value} 组 · 其余分组留在工作区`;
});

const submitLabel = computed(() =>
  includedCount.value === groups.value.length && groups.value.length > 0
    ? `提交全部 ${includedCount.value} 组`
    : `提交所选 ${includedCount.value} 组`,
);

/** 同一文件既有已暂存又有未暂存改动：拆分按工作区整文件提交，暂存那一半会被一起带上 */
const partiallyStaged = computed(
  () =>
    (context.value?.files ?? []).filter(
      (file) => file.staged && !file.untracked && file.worktreeStatus !== " ",
    ).length,
);

const groupOptions = computed(() =>
  groups.value.map((group, index) => ({
    label: `第 ${index + 1} 组：${group.description.trim() || "未命名"}`,
    value: group.key,
  })),
);

/** 全选框的三态：部分选中由模板的 indeterminate 表达 */
const allUnassignedSelected = computed(
  () => unassigned.value.length > 0 && selectedUnassigned.value.length === unassigned.value.length,
);

const aiConfig = computed(() => prefsStore.prefs?.ai);
const aiEnabled = computed(() => {
  const ai = aiConfig.value;
  return !!ai && !!ai.endpoint.trim() && !!ai.model.trim();
});

interface AiNote {
  key: string;
  title: string;
  detail: string[];
}

/**
 * 不阻塞提交、但该让用户知道的分组背景（预算截断、只留在暂存区的文件、AI 给错的路径……）。
 * 收进一个可折叠块：全展开会堆在顶部把分组卡挤到第二屏，真正要处理只剩未分组与 AI 不可用。
 */
const aiNotes = computed<AiNote[]>(() => {
  const notes: AiNote[] = [];
  const result = shrink.value;
  if (result?.truncated) {
    const parts: string[] = [];
    if (result.clippedFiles > 0) parts.push(`${result.clippedFiles} 个文件的正文只保留了开头`);
    if (result.foldedFiles > 0) parts.push(`${result.foldedFiles} 个锁文件 / 生成物只保留了增删统计`);
    if (result.skippedFiles > 0) parts.push(`${result.skippedFiles} 个文件的 diff 整个没纳入`);
    notes.push({
      key: "shrink",
      title: "改动超过预算，已按文件分配额度",
      detail: [
        `${parts.join("，") || "正文已按额度截短"}。文件清单是完整的，分组不会因此漏文件。`,
      ],
    });
  }
  if (partiallyStaged.value > 0) {
    notes.push({
      key: "partially-staged",
      title: `${partiallyStaged.value} 个文件同时有已暂存与未暂存改动`,
      detail: ["拆分提交按工作区内容整文件提交，这些文件的暂存那一半会一起进入对应组的提交。"],
    });
  }
  if (omitted.value.length) {
    notes.push({
      key: "omitted",
      title: `${omitted.value.length} 个未跟踪文件读不到正文，AI 只能按文件名分组`,
      detail: [omitted.value.join("、")],
    });
  }
  if (unknownFromAi.value.length) {
    notes.push({
      key: "unknown",
      title: `AI 给出了 ${unknownFromAi.value.length} 个不在当前改动里的路径，已忽略`,
      detail: [unknownFromAi.value.join("、")],
    });
  }
  if (duplicateFromAi.value.length) {
    notes.push({
      key: "duplicate",
      title: `AI 把 ${duplicateFromAi.value.length} 个文件分到了多组，只保留了第一组`,
      detail: [duplicateFromAi.value.join("、")],
    });
  }
  return notes;
});

function subjectOf(group: EditableGroup): string {
  const description = group.description.trim();
  if (!group.type) return description;
  const scope = group.scope.trim() ? `(${group.scope.trim()})` : "";
  return `${group.type}${scope}: ${description}`;
}

/** 组头摘要：收起时也能一眼认出是哪一组、带多少文件 */
const subjectMax = computed(() => props.spec?.subjectMaxLength ?? 72);

/** 标题字符数：按码点算，中文与 emoji 各占 1 个字符 */
function subjectLen(group: EditableGroup): number {
  return [...subjectOf(group)].length;
}

function groupSummary(group: EditableGroup): string {
  const count = `${group.paths.length} 个文件`;
  if (!group.description.trim()) return `未填写描述 · ${count}`;
  return `${subjectOf(group)} · ${count}`;
}

/** 菜单项里的摘要：太长会把下拉撑得很宽，按字符截断 */
function clipText(text: string, max: number): string {
  const chars = [...text];
  return chars.length > max ? `${chars.slice(0, max).join("")}…` : text;
}

function draftOf(group: EditableGroup): Draft {
  return {
    subject: subjectOf(group),
    body: group.body,
    footer: group.footer,
  };
}

const STATUS_LABEL: Record<string, string> = {
  M: "修改",
  A: "新增",
  D: "删除",
  R: "重命名",
  C: "复制",
  U: "冲突",
  T: "类型变更",
};

/** 把 porcelain 的 XY 状态码翻成人话；只在特殊状态显示，普通修改就写「修改」 */
function fileState(file: WorkingFile | undefined): string {
  if (!file) return "已不在列表里";
  if (file.fromPath) return `重命名自 ${file.fromPath}`;
  if (file.untracked) return "新文件（未跟踪）";
  const labels = new Set<string>();
  for (const status of [file.indexStatus, file.worktreeStatus]) {
    for (const char of status.trim()) labels.add(STATUS_LABEL[char] ?? char);
  }
  if (labels.size === 0) return "有改动";
  return [...labels].join(" / ");
}

function blockersOf(group: EditableGroup): Violation[] {
  return checks.value[group.key]?.violations.filter((item) => item.blocking) ?? [];
}

interface BlockInfo {
  text: string;
  /** 应定位到的组（空组 / 等待校验 / 不符合规范） */
  groupKey?: number;
}

/**
 * 不能提交的唯一原因。按钮禁用时旁边直接写出来，不让用户对着一颗灰按钮猜；
 * 带组号的原因做成可点击的定位入口，点一下展开并滚到那一组，省得在长列表里翻。
 *
 * 只看本次勾选的组：没选中的组就算空着或不合规，也不挡所选组提交；
 * 未分组文件会留在工作区，同样不挡提交。
 */
const blockInfo = computed<BlockInfo>(() => {
  if (props.locked) return { text: "仓库有操作卡在半路，先完成或中止" };
  if (loading.value) return { text: "正在读取改动…" };
  if (aiLoading.value) return { text: "AI 正在分组…" };
  if (checking.value) return { text: "校验分组信息中…" };
  if (submitting.value) return { text: "正在提交…" };
  if (!context.value) {
    if (error.value?.code === "nothing_to_split") return { text: "工作区里没有未提交的改动" };
    if (error.value) return { text: "读取改动失败，先返回提交页重试" };
    return { text: "" };
  }
  if (groups.value.length === 0) {
    return {
      text: aiEnabled.value
        ? "还没有分组，先添加一组或点右上角重新分组"
        : "还没有分组，先添加一组",
    };
  }
  if (includedCount.value === 0) return { text: "至少勾选一组要提交的分组" };
  const emptyIndex = groups.value.findIndex(
    (group) => isIncluded(group.key) && group.paths.length === 0,
  );
  if (emptyIndex >= 0) {
    return {
      text: `第 ${emptyIndex + 1} 组还没有文件`,
      groupKey: groups.value[emptyIndex].key,
    };
  }
  const pendingIndex = groups.value.findIndex(
    (group) => isIncluded(group.key) && !checks.value[group.key],
  );
  if (pendingIndex >= 0) {
    return {
      text: `第 ${pendingIndex + 1} 组等待校验`,
      groupKey: groups.value[pendingIndex].key,
    };
  }
  const badIndex = groups.value.findIndex(
    (group) => isIncluded(group.key) && !checks.value[group.key]?.conformant,
  );
  if (badIndex >= 0) {
    return {
      text: `第 ${badIndex + 1} 组不符合提交规范`,
      groupKey: groups.value[badIndex].key,
    };
  }
  return { text: "" };
});

const blockReason = computed(() => blockInfo.value.text);
const canSubmit = computed(() => blockReason.value === "");
const blockLocatable = computed(() => blockInfo.value.groupKey !== undefined);
/** 工作区里没有未提交改动（期间被外部提交掉了）：给中性空态，不把 nothing_to_split 当报错抛红条 */
const nothingToSplit = computed(
  () => !loading.value && !success.value && error.value?.code === "nothing_to_split",
);

function markFlashGroup(key: number) {
  flashKey.value = key;
  if (flashTimer !== undefined) clearTimeout(flashTimer);
  flashTimer = setTimeout(() => {
    if (flashKey.value === key) flashKey.value = null;
  }, 1600);
}

/** 底栏拦截原因点击：切到对应页签 / 展开目标组 / 滚到目标位置，并短暂描边提示 */
function focusBlock() {
  const info = blockInfo.value;
  if (info.groupKey === undefined) return;
  activeTab.value = "groups";
  if (isCollapsed(info.groupKey)) toggleCollapsed(info.groupKey);
  markFlashGroup(info.groupKey);
  void nextTick(() => {
    listScroll.value
      ?.querySelector<HTMLElement>(`[data-group-key="${info.groupKey}"]`)
      ?.scrollIntoView({ block: "center", behavior: "smooth" });
  });
}

/**
 * 切页签：分组与未分组是两套内容量不同的列表，沿用上一个页签的滚动位置会从半截开始看。
 * focusBlock 自己按 nextTick 滚到目标组，不走这里。
 */
function setTab(tab: "groups" | "unassigned") {
  if (activeTab.value === tab) return;
  activeTab.value = tab;
  void nextTick(() => {
    if (listScroll.value) listScroll.value.scrollTop = 0;
  });
}

function isMetaOpen(key: number): boolean {
  return metaOpen.value.includes(key);
}

function toggleMeta(key: number) {
  metaOpen.value = isMetaOpen(key)
    ? metaOpen.value.filter((item) => item !== key)
    : [...metaOpen.value, key];
}

function hasMeta(group: EditableGroup): boolean {
  return group.body.trim() !== "" || group.footer.trim() !== "";
}

/** 收起正文时只留一句摘要，让用户知道里面有东西、大概几行 */
function metaPreview(group: EditableGroup): string {
  const parts: string[] = [];
  const body = group.body.trim();
  if (body) parts.push(`正文 ${body.split("\n").length} 行`);
  if (group.footer.trim()) parts.push("脚注已填");
  return parts.join(" · ");
}

function groupMenu(index: number): DropdownOption[] {
  const options: DropdownOption[] = [
    { label: "上移", key: "up", disabled: index === 0 || submitting.value },
    {
      label: "下移",
      key: "down",
      disabled: index === groups.value.length - 1 || submitting.value,
    },
  ];
  const merges: DropdownOption[] = groups.value
    .map((group, position) => ({ group, position }))
    .filter(({ position }) => position !== index)
    .map(({ group, position }) => ({
      label: `并入第 ${position + 1} 组${
        group.description.trim() ? `：${clipText(group.description.trim(), 10)}` : ""
      }`,
      key: `merge:${group.key}`,
    }));
  if (merges.length > 0) {
    options.push({ type: "divider", key: "merge-start" }, ...merges);
  }
  options.push(
    { type: "divider", key: "divider" },
    { label: "删除这一组", key: "delete", disabled: submitting.value },
  );
  return options;
}

function onGroupMenu(key: string | number, index: number, group: EditableGroup) {
  const raw = String(key);
  if (raw === "up") moveGroup(index, -1);
  else if (raw === "down") moveGroup(index, 1);
  else if (raw === "delete") deleteGroup(group);
  else if (raw.startsWith("merge:")) {
    const targetKey = Number(raw.slice("merge:".length));
    if (Number.isFinite(targetKey)) mergeGroupInto(group, targetKey);
  }
}

function draftSig(group: EditableGroup): string {
  const draft = draftOf(group);
  return JSON.stringify([draft.subject, draft.body, draft.footer]);
}

function scheduleChecks() {
  if (checkTimer !== undefined) clearTimeout(checkTimer);
  checkTimer = setTimeout(runChecks, CHECK_DELAY_MS);
}

/**
 * 只校验草稿真的变了的组：移动文件、调顺序、勾选提交都不会改变 message_check 的结果，
 * 组多时不必每次把每一组都问一遍；结论按组 key 与草稿签名缓存在 checkedSigs 里。
 */
async function runChecks() {
  const seq = ++checkSeq;
  // 进入新一轮校验：上一轮校验失败留下的横幅先撤掉，这次再失败会在下面重新写
  if (checkErrorShown) {
    error.value = null;
    checkErrorShown = false;
  }
  const alive = new Set(groups.value.map((group) => group.key));
  const changed = groups.value
    .map((group) => ({ key: group.key, sig: draftSig(group), draft: draftOf(group) }))
    .filter((item) => checkedSigs.get(item.key) !== item.sig);
  // 删掉的组不留旧结论，别让 checks 里一直挂着已经不存在的 key
  for (const key of [...checkedSigs.keys()]) {
    if (!alive.has(key)) checkedSigs.delete(key);
  }
  if (Object.keys(checks.value).some((key) => !alive.has(Number(key)))) {
    const kept: typeof checks.value = {};
    for (const [key, value] of Object.entries(checks.value)) {
      if (alive.has(Number(key))) kept[Number(key)] = value;
    }
    checks.value = kept;
  }
  if (changed.length === 0) {
    checking.value = false;
    return;
  }
  checking.value = true;
  try {
    const results = await Promise.all(
      changed.map((item) => messageCheck(props.repoId, item.draft)),
    );
    if (seq !== checkSeq) return;
    const next = { ...checks.value };
    changed.forEach((item, index) => {
      next[item.key] = {
        conformant: results[index].conformant,
        violations: results[index].violations,
      };
      checkedSigs.set(item.key, item.sig);
    });
    checks.value = next;
  } catch (err) {
    if (seq === checkSeq) {
      error.value = wrapError(err);
      checkErrorShown = true;
    }
  } finally {
    if (seq === checkSeq) checking.value = false;
  }
}

function resetState() {
  session++;
  aiTask++;
  context.value = null;
  groups.value = [];
  checks.value = {};
  error.value = null;
  checkErrorShown = false;
  aiError.value = null;
  shrink.value = null;
  success.value = null;
  unknownFromAi.value = [];
  duplicateFromAi.value = [];
  selectedUnassigned.value = [];
  batchTargetKey.value = null;
  collapsedGroups.value = [];
  expandedFiles.value = [];
  metaOpen.value = [];
  flashKey.value = null;
  activeTab.value = "groups";
  selectedPath.value = null;
  excludedGroups.value = [];
  partialSuccess.value = null;
  partialDismissed.value = false;
  leftoverCount.value = null;
  checkedSigs.clear();
  // 上一轮的请求可能还在路上；它回来时会被 session 挡掉，就不会再复位这几个标志
  aiAbort?.abort();
  aiAbort = null;
  aiStream.value = "";
  loading.value = false;
  aiLoading.value = false;
  checking.value = false;
  checkSeq++;
  if (checkTimer !== undefined) clearTimeout(checkTimer);
  if (flashTimer !== undefined) clearTimeout(flashTimer);
}

async function load() {
  const repoId = props.repoId;
  resetState();
  const seq = session;
  loading.value = true;
  try {
    const loaded = await splitContext(repoId);
    if (seq !== session || repoId !== props.repoId) return;
    context.value = loaded;
    const fingerprint = fingerprintOf(loaded.files);
    const cached = readDraft(repoId, fingerprint);
    if (cached) {
      // 文件清单没变：直接还原上次调好的分组，不重调 AI、不冲掉手动修改
      for (const group of cached) nextKey = Math.max(nextKey, group.key + 1);
      groups.value = cached;
      activeTab.value = cached.length === 0 ? "unassigned" : "groups";
      ensureSelected();
      scheduleChecks();
      return;
    }
    // 先把读取态收掉再进 AI 分组：否则首次加载的整块遮罩会把"AI 正在分组"也盖成空白
    loading.value = false;
    // 收尾（落页签 / 自动选中）由 generate 自己按结果处理：取消等待后请求可能几十秒才回来，
    // 不能让那时才跑完的收尾把用户手动切走的页签又拨回未分组
    await generate(loaded, seq);
  } catch (err) {
    if (seq === session) {
      error.value = wrapError(err);
      checkErrorShown = false;
    }
  } finally {
    if (seq === session) loading.value = false;
  }
}

/** AI 没给出分组时的收尾：没有卡片就落在未分组页签，并自动选中第一个文件让右侧有内容 */
function finishWithoutGroups() {
  if (groups.value.length === 0 && unassigned.value.length > 0) activeTab.value = "unassigned";
  ensureSelected();
}

/** 向模型要分组。失败不阻塞界面：文件仍可手动分组。 */
async function generate(loaded: SplitContext, seq: number) {
  if (seq !== session) return;
  const config = aiConfig.value;
  if (!config || !aiEnabled.value) {
    // 没配 AI 不是错误：页签下方有常驻中性提示，这里不占警告位，也不生成永远点不好的「重试」
    finishWithoutGroups();
    scheduleChecks();
    return;
  }
  const task = ++aiTask;
  aiLoading.value = true;
  aiError.value = null;
  aiStream.value = "";
  const controller = new AbortController();
  aiAbort?.abort();
  aiAbort = controller;
  try {
    const files = loaded.files.map((file) => ({
      path: file.path,
      indexStatus: file.indexStatus,
      worktreeStatus: file.worktreeStatus,
      fromPath: file.fromPath,
      untracked: file.untracked,
    }));
    const generated = await requestCommitGroups(
      config,
      files,
      loaded.diff,
      props.spec?.types ?? [],
      loaded.omitted,
      props.scopes,
      {
        signal: controller.signal,
        onDelta: (text) => {
          if (task === aiTask) aiStream.value = text;
        },
      },
    );
    if (seq !== session || task !== aiTask) return;
    shrink.value = shrinkDiff(loaded.diff, GROUP_MAX_DIFF_CHARS);
    applyGenerated(generated.groups, loaded.files);
  } catch (err) {
    // 用户点了「停止等待」：cancelGenerate 已经收好尾，这里静默退出
    if (err instanceof AiCancelled || task !== aiTask) return;
    if (seq === session) {
      aiError.value = err instanceof Error ? err.message : String(err);
      finishWithoutGroups();
    }
  } finally {
    if (aiAbort === controller) aiAbort = null;
    if (seq === session && task === aiTask) {
      aiLoading.value = false;
      aiStream.value = "";
      scheduleChecks();
    }
  }
}

/**
 * 停止等待 AI 分组：只丢弃在途的这一次请求结果，不动已加载的 context、现有卡片与草稿。
 * 独立 token 而不是复用 session——作废 session 会把整个工作台一起带走。
 */
function cancelGenerate() {
  if (!aiLoading.value) return;
  aiTask++;
  // 真的中断请求，而不只是丢弃结果：否则连接还挂着继续吐 token
  aiAbort?.abort();
  aiAbort = null;
  aiStream.value = "";
  aiLoading.value = false;
  // 留在当前页签（可能是空的分组页，要继续手动加组）；只保证右侧选中一个文件可看
  ensureSelected();
  scheduleChecks();
}

function applyGenerated(generated: GeneratedGroup[], files: WorkingFile[]) {
  const alias = new Map<string, string>();
  for (const file of files) {
    alias.set(file.path, file.path);
    if (file.fromPath) alias.set(file.fromPath, file.path);
  }

  const used = new Set<string>();
  const unknown: string[] = [];
  const duplicate: string[] = [];
  const next: EditableGroup[] = [];
  for (const item of generated) {
    const paths: string[] = [];
    for (const raw of item.files) {
      const path = alias.get(raw);
      if (!path) {
        unknown.push(raw);
        continue;
      }
      if (used.has(path)) {
        duplicate.push(path);
        continue;
      }
      used.add(path);
      paths.push(path);
    }
    if (paths.length === 0) continue;
    next.push({
      key: nextKey++,
      type: item.type,
      scope: item.scope,
      description: item.description,
      body: item.body,
      footer: "",
      paths,
    });
  }

  groups.value = next;
  excludedGroups.value = [];
  unknownFromAi.value = [...new Set(unknown)];
  duplicateFromAi.value = [...new Set(duplicate)];
  activeTab.value = next.length === 0 ? "unassigned" : "groups";
  ensureSelected();
  if (context.value) saveDraft(props.repoId, fingerprintOf(context.value.files), next);
  scheduleChecks();
}

function addGroup() {
  groups.value.push({
    key: nextKey++,
    type: null,
    scope: "",
    description: "",
    body: "",
    footer: "",
    paths: [],
  });
  // 用户开始手动分组，AI 失败的黄色告警就不用继续占着顶部（重新分组会再写）
  aiError.value = null;
  scheduleChecks();
}

function removeGroupNow(group: EditableGroup) {
  groups.value = groups.value.filter((item) => item.key !== group.key);
  excludedGroups.value = excludedGroups.value.filter((key) => key !== group.key);
  collapsedGroups.value = collapsedGroups.value.filter((key) => key !== group.key);
  expandedFiles.value = expandedFiles.value.filter((key) => key !== group.key);
  metaOpen.value = metaOpen.value.filter((key) => key !== group.key);
  checkedSigs.delete(group.key);
  scheduleChecks();
}

/** 组里有内容时先确认：文件回了未分组还能再分，写好的描述与正文丢了找不回来 */
function deleteGroup(group: EditableGroup) {
  const index = groups.value.indexOf(group);
  const hasContent =
    group.paths.length > 0 ||
    group.description.trim() !== "" ||
    group.body.trim() !== "" ||
    group.footer.trim() !== "";
  if (!hasContent) {
    removeGroupNow(group);
    return;
  }
  dialog.warning({
    title: `删除第 ${index + 1} 组？`,
    content:
      group.paths.length > 0
        ? `组内 ${group.paths.length} 个文件会回到「未分组」，已填写的描述、正文与脚注会一并丢弃。`
        : "这一组已填写的描述、正文与脚注会一并丢弃。",
    positiveText: "删除这一组",
    negativeText: "保留",
    onPositiveClick: () => {
      if (groups.value.some((item) => item.key === group.key)) removeGroupNow(group);
    },
  });
}

/** 两组并成一组：文件合到目标组，目标组没写描述时沿用被并入组的描述 */
function mergeGroupInto(source: EditableGroup, targetKey: number) {
  const target = groups.value.find((item) => item.key === targetKey);
  if (!target || target.key === source.key) return;
  const sourceIndex = groups.value.indexOf(source);
  const targetIndex = groups.value.indexOf(target);
  const adoptsSource =
    target.description.trim() === "" && source.description.trim() !== "";
  dialog.warning({
    title: `把第 ${sourceIndex + 1} 组并入第 ${targetIndex + 1} 组？`,
    content: `两组的文件会合并到第 ${targetIndex + 1} 组，第 ${sourceIndex + 1} 组随后删除；描述与正文以第 ${targetIndex + 1} 组为准${
      adoptsSource ? "（目标组还没写描述，会沿用被并入组的）" : ""
    }。`,
    positiveText: "并入",
    negativeText: "取消",
    onPositiveClick: () => {
      const stillThere =
        groups.value.some((item) => item.key === source.key) &&
        groups.value.some((item) => item.key === target.key);
      if (stillThere) applyMerge(source, target);
    },
  });
}

function applyMerge(source: EditableGroup, target: EditableGroup) {
  const merged: EditableGroup = {
    ...target,
    paths: [...new Set([...target.paths, ...source.paths])],
  };
  if (!target.description.trim() && source.description.trim()) {
    merged.type = source.type;
    merged.scope = source.scope;
    merged.description = source.description;
    if (!target.body.trim() && source.body.trim()) merged.body = source.body;
    if (!target.footer.trim() && source.footer.trim()) merged.footer = source.footer;
  }
  groups.value = groups.value
    .filter((item) => item.key !== source.key)
    .map((item) => (item.key === target.key ? merged : item));
  excludedGroups.value = excludedGroups.value.filter((key) => key !== source.key);
  collapsedGroups.value = collapsedGroups.value.filter((key) => key !== source.key);
  expandedFiles.value = expandedFiles.value.filter((key) => key !== source.key);
  metaOpen.value = metaOpen.value.filter((key) => key !== source.key);
  checkedSigs.delete(source.key);
  scheduleChecks();
}

/** 把组里一个文件拆成紧跟其后的一组：AI 把两件事并进一组时，不用先建组再挪 */
function splitFileOut(group: EditableGroup, path: string) {
  const index = groups.value.indexOf(group);
  if (index === -1 || group.paths.length <= 1) return;
  const key = nextKey++;
  const created: EditableGroup = {
    key,
    type: null,
    scope: "",
    description: "",
    body: "",
    footer: "",
    paths: [path],
  };
  const next = groups.value.map((item) => ({
    ...item,
    paths: item.paths.filter((p) => p !== path),
  }));
  next.splice(index + 1, 0, created);
  groups.value = next;
  void nextTick(() => {
    activeTab.value = "groups";
    markFlashGroup(key);
    listScroll.value
      ?.querySelector<HTMLElement>(`[data-group-key="${key}"]`)
      ?.scrollIntoView({ block: "center", behavior: "smooth" });
  });
}

function fileMenu(group: EditableGroup): DropdownOption[] {
  const options: DropdownOption[] = [];
  groups.value.forEach((item, index) => {
    if (item.key === group.key) return;
    options.push({
      label: `移到第 ${index + 1} 组${
        item.description.trim() ? `：${clipText(item.description.trim(), 12)}` : ""
      }`,
      key: `move:${item.key}`,
    });
  });
  if (options.length > 0) options.push({ type: "divider", key: "move-divider" });
  if (group.paths.length > 1) {
    options.push({ label: "拆为新组", key: "split" });
  }
  options.push({ label: "移出本组（回到未分组）", key: "remove" });
  return options;
}

function onFileMenu(key: string | number, group: EditableGroup, path: string) {
  const raw = String(key);
  if (raw === "remove") {
    removeFile(group, path);
    return;
  }
  if (raw === "split") {
    splitFileOut(group, path);
    return;
  }
  if (raw.startsWith("move:")) {
    const targetKey = Number(raw.slice("move:".length));
    if (Number.isFinite(targetKey)) assignFile(path, targetKey);
  }
}

/** 未分组行上的「···」：与组内文件行同一套交互，把单个文件放进某一组 */
function unassignedMenu(): DropdownOption[] {
  return groups.value.map((group, index) => ({
    label: `加入第 ${index + 1} 组${
      group.description.trim() ? `：${clipText(group.description.trim(), 12)}` : ""
    }`,
    key: `add:${group.key}`,
  }));
}

function onUnassignedMenu(key: string | number, path: string) {
  const raw = String(key);
  if (!raw.startsWith("add:")) return;
  const groupKey = Number(raw.slice("add:".length));
  if (Number.isFinite(groupKey)) assignFile(path, groupKey);
}

function removeFile(group: EditableGroup, path: string) {
  group.paths = group.paths.filter((item) => item !== path);
  aiError.value = null;
}

function assignFile(path: string, groupKey: number) {
  for (const group of groups.value) {
    group.paths = group.paths.filter((item) => item !== path);
  }
  const target = groups.value.find((group) => group.key === groupKey);
  if (target) target.paths.push(path);
  aiError.value = null;
}

function toggleUnassigned(path: string, checked: boolean) {
  const set = new Set(selectedUnassigned.value);
  if (checked) set.add(path);
  else set.delete(path);
  selectedUnassigned.value = [...set];
}

function toggleAllUnassigned(checked: boolean) {
  selectedUnassigned.value = checked ? unassigned.value.map((file) => file.path) : [];
}

/** 批量归组：先剔除旧归属再一次性放进目标组；归完清空勾选与目标，防止误点第二次 */
function assignFiles(paths: string[], groupKey: number) {
  const target = groups.value.find((group) => group.key === groupKey);
  if (!target || paths.length === 0) return;
  const picked = new Set(paths);
  for (const group of groups.value) {
    group.paths = group.paths.filter((path) => !picked.has(path));
  }
  const merged = new Set(target.paths);
  for (const path of paths) merged.add(path);
  target.paths = [...merged];
  selectedUnassigned.value = selectedUnassigned.value.filter((path) => !picked.has(path));
  batchTargetKey.value = null;
  aiError.value = null;
}

/** 相邻交换：提交 payload 按 groups 顺序生成，所以卡片顺序就是提交先后 */
function moveGroup(index: number, delta: -1 | 1) {
  const next = groups.value.slice();
  const target = index + delta;
  if (target < 0 || target >= next.length) return;
  [next[index], next[target]] = [next[target], next[index]];
  groups.value = next;
}

/** 停止拖拽并清掉落点：取消（Esc / 拖出窗口）和拖完都要走这里 */
function resetGroupDrag() {
  dragGroupKey.value = null;
  dropIndex.value = null;
  dragPointerY = 0;
  if (dragScrollFrame !== null) {
    cancelAnimationFrame(dragScrollFrame);
    dragScrollFrame = null;
  }
}

/** 只允许从组头空白处或左侧把手起拖：勾选框、按钮、组内输入框和文件行都要能正常点选 */
function onGroupDragStart(event: DragEvent, group: EditableGroup) {
  const target = event.target instanceof Element ? event.target : null;
  const head = target?.closest(".group-card-head") ?? null;
  const interactive = target?.closest(
    "button, input, textarea, select, a, label, .n-checkbox, .n-dropdown, .n-base-selection",
  );
  if (!canReorderGroups.value || !head || interactive) {
    event.preventDefault();
    return;
  }
  dragGroupKey.value = group.key;
  dropIndex.value = null;
  dragPointerY = event.clientY;
  if (event.dataTransfer) {
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("text/plain", String(group.key));
    if (head instanceof HTMLElement) event.dataTransfer.setDragImage(head, 14, 14);
  }
}

/** 按指针纵坐标算插入位置：卡片中线以上算插到它前面，中线以下继续往后找 */
function updateDropIndex(clientY: number) {
  const root = listScroll.value;
  if (!root) return;
  const cards = [...root.querySelectorAll<HTMLElement>(".group-card")];
  let insertAt = cards.length;
  for (let i = 0; i < cards.length; i++) {
    const rect = cards[i].getBoundingClientRect();
    if (clientY < rect.top + rect.height / 2) {
      insertAt = i;
      break;
    }
  }
  dropIndex.value = insertAt;
}

/** 拖到滚动区上/下边缘时持续滚动；落点跟着滚动后的卡片位置实时重算 */
function scheduleDragAutoScroll() {
  if (dragScrollFrame !== null) return;
  const step = () => {
    dragScrollFrame = null;
    const root = listScroll.value;
    if (dragGroupKey.value === null || !root) return;
    const rect = root.getBoundingClientRect();
    const edge = 36;
    let delta = 0;
    if (dragPointerY < rect.top + edge) {
      delta = -Math.ceil(((rect.top + edge - dragPointerY) / edge) * 14);
    } else if (dragPointerY > rect.bottom - edge) {
      delta = Math.ceil(((dragPointerY - (rect.bottom - edge)) / edge) * 14);
    }
    if (delta === 0) return;
    const before = root.scrollTop;
    root.scrollTop = before + delta;
    if (root.scrollTop === before) return;
    updateDropIndex(dragPointerY);
    dragScrollFrame = requestAnimationFrame(step);
  };
  dragScrollFrame = requestAnimationFrame(step);
}

function onGroupDragOver(event: DragEvent) {
  if (dragGroupKey.value === null) return;
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
  dragPointerY = event.clientY;
  updateDropIndex(dragPointerY);
  scheduleDragAutoScroll();
}

/** 指针离开整张列表才清掉插入线；在卡片之间移动会不停触发 dragleave，不能直接清 */
function onGroupDragLeave(event: DragEvent) {
  if (dragGroupKey.value === null) return;
  const root = event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
  if (!root) return;
  const rect = root.getBoundingClientRect();
  const inside =
    event.clientX >= rect.left &&
    event.clientX <= rect.right &&
    event.clientY >= rect.top &&
    event.clientY <= rect.bottom;
  if (inside) return;
  dropIndex.value = null;
  if (dragScrollFrame !== null) {
    cancelAnimationFrame(dragScrollFrame);
    dragScrollFrame = null;
  }
}

function onGroupDrop(event: DragEvent) {
  if (dragGroupKey.value === null) return;
  event.preventDefault();
  const key = dragGroupKey.value;
  const at = dropIndex.value;
  resetGroupDrag();
  if (at === null) return;
  const from = groups.value.findIndex((group) => group.key === key);
  if (from === -1) return;
  // 插入位置是「移走之前」的下标：往下拖要减 1；命中自身或原位就不动
  const target = at > from ? at - 1 : at;
  if (target === from) return;
  const next = groups.value.slice();
  const [moved] = next.splice(from, 1);
  next.splice(target, 0, moved);
  groups.value = next;
  markFlashGroup(key);
}

function onGroupDragEnd() {
  resetGroupDrag();
}

/** 插入线落点：拖拽中，组头前 / 最后一张卡片后；原位或相邻空位不画线 */
function dropHintAt(index: number): "before" | "after" | null {
  if (dragGroupKey.value === null || dropIndex.value === null) return null;
  const source = groups.value.findIndex((group) => group.key === dragGroupKey.value);
  if (source === -1) return null;
  const at = dropIndex.value;
  if (at === source || at === source + 1) return null;
  if (at === index) return "before";
  if (at === groups.value.length && index === groups.value.length - 1) return "after";
  return null;
}

function isCollapsed(key: number): boolean {
  return collapsedGroups.value.includes(key);
}

function toggleCollapsed(key: number) {
  collapsedGroups.value = isCollapsed(key)
    ? collapsedGroups.value.filter((item) => item !== key)
    : [...collapsedGroups.value, key];
}

function isFilesExpanded(key: number): boolean {
  return expandedFiles.value.includes(key);
}

function toggleFiles(key: number) {
  expandedFiles.value = isFilesExpanded(key)
    ? expandedFiles.value.filter((item) => item !== key)
    : [...expandedFiles.value, key];
}

/** 组内文件超过预览上限时只展示前几个；点开过的组显示全部 */
function visiblePaths(group: EditableGroup): string[] {
  if (isFilesExpanded(group.key)) return group.paths;
  return group.paths.slice(0, FILES_PREVIEW_LIMIT);
}

async function submit() {
  if (!canSubmit.value || !context.value) return;
  const repoId = props.repoId;
  const expectedHead = context.value.head;
  const seq = session;
  const picked = includedGroups.value;
  const pickedKeys = new Set(picked.map((group) => group.key));
  const payload = picked.map((group) => ({
    subject: subjectOf(group),
    body: group.body,
    footer: group.footer,
    paths: group.paths,
  }));
  const committedPaths = new Set<string>();
  for (const group of picked) for (const path of group.paths) committedPaths.add(path);
  const hasRemaining = (context.value.files ?? []).some((file) => !committedPaths.has(file.path));
  submitting.value = true;
  error.value = null;
  checkErrorShown = false;
  try {
    const report = await commitSplit(repoId, payload, expectedHead);
    // 提交已经落盘，界面必须刷新
    emit("committed");
    if (seq !== session || repoId !== props.repoId) return;
    partialSuccess.value = null;
    partialDismissed.value = false;
    leftoverCount.value = null;
    if (!hasRemaining) {
      // 本次已把全部改动提交完：清掉草稿，避免下次同样文件清单复用掉旧分组
      clearDraft(repoId);
      success.value = report;
      return;
    }
    // 部分提交：重新读剩余改动，把没勾选的组原样留在工作台，不重调 AI
    let fresh: SplitContext;
    try {
      fresh = await splitContext(repoId);
    } catch {
      // 提交已落盘，刷新失败就只能退回成功卡：但要把剩余文件数写明，别让人以为全交完了
      if (seq === session) {
        clearDraft(repoId);
        leftoverCount.value = (context.value?.files ?? []).filter(
          (file) => !committedPaths.has(file.path),
        ).length;
        success.value = report;
      }
      return;
    }
    if (seq !== session || repoId !== props.repoId) return;
    const alive = new Set(fresh.files.map((file) => file.path));
    const remaining = groups.value
      .filter((group) => !pickedKeys.has(group.key))
      .map((group) => ({ ...group, paths: group.paths.filter((path) => alive.has(path)) }));
    const removedKeys = groups.value
      .filter((group) => pickedKeys.has(group.key))
      .map((group) => group.key);
    context.value = fresh;
    // 剩余改动变少了，diff 截断说明也要按新上下文重算，别沿用上一轮的“N 个文件被截短”
    shrink.value = shrinkDiff(fresh.diff, GROUP_MAX_DIFF_CHARS);
    groups.value = remaining;
    excludedGroups.value = [];
    partialSuccess.value = report;
    aiError.value = null;
    collapsedGroups.value = collapsedGroups.value.filter((key) => !removedKeys.includes(key));
    expandedFiles.value = expandedFiles.value.filter((key) => !removedKeys.includes(key));
    metaOpen.value = metaOpen.value.filter((key) => !removedKeys.includes(key));
    selectedUnassigned.value = selectedUnassigned.value.filter((path) => alive.has(path));
    if (selectedPath.value !== null && !alive.has(selectedPath.value)) selectedPath.value = null;
    activeTab.value = remaining.length > 0 ? "groups" : "unassigned";
    ensureSelected();
    // 与手动删光分组同一语义：剩余未分组文件也记成空草稿，回来仍停在未分组页签而不是又调一次 AI
    saveDraft(repoId, fingerprintOf(fresh.files), remaining);
    scheduleChecks();
  } catch (err) {
    // 后端在 batch 作用域里已整体回退；这里只需把原因和组号如实摆出来
    if (seq === session) {
      error.value = wrapError(err);
      checkErrorShown = false;
    }
  } finally {
    submitting.value = false;
  }
}

/**
 * 主动重新分组。若已有分组（可能是缓存还原的，或用户手动调过的），先确认——
 * 重新生成会整体覆盖，不确认就不动，避免把人调好的描述和归属无声冲掉。
 */
function regenerate() {
  if (aiLoading.value || loading.value) return;
  if (!context.value) {
    void load();
    return;
  }
  const overwrite = () => generate(context.value as SplitContext, session);
  if (groups.value.length === 0) {
    overwrite();
    return;
  }
  dialog.warning({
    title: "重新用 AI 分组？",
    content: "当前分组（含你手动改过的描述与文件归属）会被 AI 的新结果整体替换。",
    positiveText: "重新分组",
    negativeText: "保留当前",
    onPositiveClick: overwrite,
  });
}

/** 立即把当前分组写进草稿（绕过 200ms 防抖）：离开工作台前调用，最后一下编辑不能丢 */
function flushDraft() {
  if (draftTimer !== undefined) {
    clearTimeout(draftTimer);
    draftTimer = undefined;
  }
  if (!context.value || success.value || loading.value || aiLoading.value || submitting.value) return;
  saveDraft(props.repoId, fingerprintOf(context.value.files), groups.value);
}

function close() {
  flushDraft();
  emit("back");
}

onMounted(() => {
  void load();
});
onBeforeUnmount(() => {
  // 离开拆分模式（组件卸载）：作废在途请求并清掉防抖定时器，别在后台把旧分组写回草稿
  flushDraft();
  session++;
  checkSeq++;
  if (checkTimer !== undefined) clearTimeout(checkTimer);
  if (draftTimer !== undefined) clearTimeout(draftTimer);
  if (flashTimer !== undefined) clearTimeout(flashTimer);
});
watch(
  () => props.repoId,
  () => {
    void load();
  },
);
/** 手动编辑也进草稿：短防抖，且加载/生成/提交期间不写，免得中间态盖掉好结果 */
let draftTimer: ReturnType<typeof setTimeout> | undefined;
watch(groups, () => {
  scheduleChecks();
  if (!context.value || success.value || loading.value || aiLoading.value || submitting.value) return;
  if (draftTimer !== undefined) clearTimeout(draftTimer);
  draftTimer = setTimeout(() => {
    // 删光分组也要写：否则旧草稿还留在 localStorage，重新进入会命中它把删掉的组还原回来
    if (context.value && !success.value) {
      saveDraft(props.repoId, fingerprintOf(context.value.files), groups.value);
    }
  }, 200);
}, { deep: true });
/** 文件被单组分配或移出列表后，勾选项要跟着剔除，别让计数里混着已不在列表的路径 */
watch(unassigned, (files) => {
  const paths = new Set(files.map((file) => file.path));
  const stillSelected = selectedUnassigned.value.filter((path) => paths.has(path));
  if (stillSelected.length !== selectedUnassigned.value.length) {
    selectedUnassigned.value = stillSelected;
  }
});
/** 右侧正在看的文件不在当前改动里了（重新加载 / 换仓库）：把选中清掉，别留别的仓的 diff */
watch(filesByPath, (map) => {
  if (selectedPath.value !== null && !map.has(selectedPath.value)) {
    selectedPath.value = null;
  }
});
/** 换一个文件看 diff 时滚回顶部，别从上一个文件的滚动位置开始看 */
watch(selectedPath, () => {
  void nextTick(() => {
    if (diffBody.value) {
      diffBody.value.scrollTop = 0;
      diffBody.value.scrollLeft = 0;
    }
  });
});
/** 未分组清空后不再留一个空页签，自动回分组页 */
watch(
  () => unassigned.value.length,
  (count) => {
    if (count === 0 && activeTab.value === "unassigned") setTab("groups");
  },
);
</script>

<template>
  <section class="split-workspace">
    <header class="split-topbar">
      <div class="split-heading">
        <span class="split-title">AI 拆分提交</span>
        <span v-if="!success && !nothingToSplit" class="muted">
          点左侧文件看 diff；卡片顺序即提交顺序，可勾选本次要提交的组
        </span>
      </div>
      <n-space align="center" size="small">
        <n-button
          v-if="!success && context && aiEnabled"
          size="small"
          quaternary
          :loading="aiLoading"
          :disabled="loading || submitting"
          title="重新生成会覆盖当前分组，已有手动修改时会先确认"
          @click="regenerate"
        >
          重新用 AI 分组
        </n-button>
        <n-button
          v-if="!success"
          size="small"
          :disabled="submitting"
          title="回到普通提交页，当前分组会存为草稿"
          @click="close"
        >
          ← 返回
        </n-button>
      </n-space>
    </header>

    <div class="split-main">
      <div class="split-content" :class="{ 'is-done': !!success }">
        <!-- 部分提交回执：本次提交已落盘，工作台继续停在剩余分组上 -->
        <div v-if="!success && partialSuccess && !partialDismissed" class="partial-done">
          <div class="partial-head">
            <n-icon :component="CircleCheckIcon" size="16" class="done-check" />
            <span class="done-title">
              已提交 {{ partialSuccess.commits.length }} 条，剩余改动留在工作区
            </span>
            <span class="muted">继续勾选下面的组提交下一批</span>
            <button
              type="button"
              class="partial-close"
              title="收起这条回执（不影响已提交的内容）"
              aria-label="收起提交回执"
              @click="partialDismissed = true"
            >
              <n-icon :component="CloseIcon" size="13" />
            </button>
          </div>
          <div
            v-for="commit in partialSuccess.commits"
            :key="commit.id"
            class="commit-row"
          >
            <code>{{ commit.id.slice(0, 8) }}</code>
            <span :title="commit.subject">{{ commit.subject }}</span>
          </div>
        </div>

        <section v-if="success" class="done-card">
          <div class="done">
            <div class="done-head">
              <n-icon :component="CircleCheckIcon" size="18" class="done-check" />
              <span class="done-title">
                {{
                  leftoverCount !== null
                    ? `已提交 ${success.commits.length} 条，剩余 ${leftoverCount} 个文件留在工作区`
                    : `已按分组提交 ${success.commits.length} 条`
                }}
              </span>
            </div>

            <div v-for="commit in success.commits" :key="commit.id" class="commit-row">
              <code>{{ commit.id.slice(0, 8) }}</code>
              <span :title="commit.subject">{{ commit.subject }}</span>
            </div>

            <div class="done-note">
              <template v-if="success.headBefore">
                整批提交已记入操作日志；还原点 <code>{{ success.backupRef }}</code> 指向提交前的位置。
              </template>
              <template v-else>
                这是仓库的第一批提交。提交前没有 HEAD，历史无法软回退，操作日志里记有本次拆分。
              </template>
            </div>
            <div v-if="leftoverCount !== null" class="done-note">
              剩余改动没有丢，仍原样留在工作区；只是重新读取时失败，没能直接接着分组。返回提交页可以看到它们，再次进入拆分提交即可继续处理。
            </div>
            <div class="done-actions">
              <n-button type="primary" size="small" @click="close">返回提交页</n-button>
            </div>
          </div>
        </section>

        <section
          v-if="loading"
          class="split-columns"
          aria-busy="true"
          aria-label="正在读取改动"
        >
          <div class="split-left">
            <div class="skeleton-tabs" aria-hidden="true">
              <span class="skeleton-bar w44" />
              <span class="skeleton-bar w64" />
            </div>
            <div class="skeleton-list" aria-hidden="true">
              <div v-for="n in 3" :key="n" class="skeleton-card">
                <span class="skeleton-bar w45" />
                <span class="skeleton-bar w85" />
                <span class="skeleton-bar w70" />
                <span class="skeleton-bar w55" />
              </div>
            </div>
          </div>
          <aside class="split-diff" aria-hidden="true">
            <header class="diff-head">
              <span class="skeleton-bar w30" />
            </header>
            <div class="skeleton-diff-body">
              <span class="skeleton-bar w80" />
              <span class="skeleton-bar w60" />
              <span class="skeleton-bar w88" />
              <span class="skeleton-bar w50" />
              <span class="skeleton-bar w72" />
            </div>
          </aside>
        </section>

        <div v-else-if="!success && !nothingToSplit" class="split-columns">
          <!-- 左栏：页签 + 分组卡片 / 未分组清单 -->
          <div class="split-left">
            <div class="split-tabs" role="tablist">
              <button
                type="button"
                role="tab"
                class="split-tab"
                :class="{ active: activeTab === 'groups' }"
                :aria-selected="activeTab === 'groups'"
                @click="setTab('groups')"
              >
                分组 <span class="tab-count">{{ groups.length }}</span>
              </button>
              <button
                v-if="unassigned.length > 0 || activeTab === 'unassigned'"
                type="button"
                role="tab"
                class="split-tab"
                :class="{ active: activeTab === 'unassigned', warn: unassigned.length > 0 }"
                :aria-selected="activeTab === 'unassigned'"
                @click="setTab('unassigned')"
              >
                未分组 <span class="tab-count">{{ unassigned.length }}</span>
              </button>
              <div v-if="activeTab === 'groups' && groups.length > 1" class="tabs-actions">
                <button
                  type="button"
                  class="tabs-action"
                  :disabled="submitting || excludedGroups.length === 0"
                  title="勾选全部组参与本次提交"
                  @click="selectAllGroups"
                >
                  全选
                </button>
                <button
                  type="button"
                  class="tabs-action"
                  :disabled="submitting || includedCount === 0"
                  title="取消勾选全部组"
                  @click="selectNoGroups"
                >
                  全不选
                </button>
              </div>
            </div>

            <n-alert v-if="error" type="error" :title="error.message" class="split-error">
              <div>错误码：{{ error.code }}</div>
              <div v-if="error.code === 'split_failed'" class="muted">
                本次拆分已整体回退，工作区里的改动都还在；按照上面的组号与原因修改后再试。
              </div>
              <pre v-if="error.detail" class="raw-output">{{ error.detail }}</pre>
            </n-alert>

            <!-- 放在页签外：AI 失败时界面会落到「未分组」页签，错误与重试入口不能跟着被藏起来 -->
            <n-alert
              v-if="aiError"
              type="warning"
              :bordered="false"
              title="AI 分组不可用"
              class="split-error"
            >
              <div>{{ aiError }}</div>
              <n-space v-if="aiEnabled" justify="end" style="margin-top: 8px">
                <n-button size="small" :loading="aiLoading" @click="regenerate">重试</n-button>
              </n-space>
            </n-alert>

            <!-- 没配 AI 是常态而非错误：中性一行说明，不占警告位也不给无效的重试按钮 -->
            <div v-if="!aiEnabled && context && !loading" class="ai-off">
              AI 模型未配置，可以手动添加分组；在设置里填好 Base URL / Key / 模型后可自动分组。
            </div>

            <div ref="listScroll" class="split-scroll">
              <div class="split-column">
                <n-alert v-if="locked" type="warning" :bordered="false">
                  仓库卡在合并 / 变基等操作中间，先完成或中止它，才能拆分提交。
                </n-alert>

                <template v-if="activeTab === 'groups'">
                  <details v-if="aiNotes.length" class="ai-notes">
                    <summary>分组提示（{{ aiNotes.length }}）</summary>
                    <div v-for="note in aiNotes" :key="note.key" class="ai-note">
                      <div class="ai-note-title">{{ note.title }}</div>
                      <div
                        v-for="(line, lineIndex) in note.detail"
                        :key="lineIndex"
                        class="ai-note-line"
                      >
                        {{ line }}
                      </div>
                    </div>
                  </details>

                  <!-- AI 等待不遮整页：空分组时给一块明确的等待说明，有分组时只在顶部提示并保留卡片可读 -->
                  <div v-if="aiLoading && groups.length === 0" class="ai-wait">
                    <n-spin size="small" />
                    <div class="ai-wait-text">
                      <div class="ai-wait-title">AI 正在按功能分组…</div>
                      <div class="muted">
                        文件多时需要十几秒；可以先切到「未分组」看文件 diff
                      </div>
                    </div>
                    <n-button size="small" quaternary class="ai-cancel" @click="cancelGenerate">
                      停止等待
                    </n-button>
                  </div>
                  <pre
                    v-if="aiLoading && groups.length === 0 && aiStream"
                    class="ai-stream"
                  >{{ aiStream }}</pre>
                  <div v-else-if="aiLoading && groups.length > 0" class="ai-pending">
                    <n-spin size="small" />
                    <span>AI 正在重新分组，完成后会替换下面这些卡片；当前内容先留着可看</span>
                    <n-button size="small" quaternary class="ai-cancel" @click="cancelGenerate">
                      停止等待
                    </n-button>
                  </div>

                  <n-alert
                    v-if="unassigned.length"
                    type="info"
                    :bordered="false"
                    :title="`还有 ${unassigned.length} 个文件没有分组`"
                  >
                    未分组的文件不会进入本次提交，会原样留在工作区；勾选要提交的组即可。
                  </n-alert>

                  <div
                    class="group-list"
                    :class="{ 'is-sorting': dragGroupKey !== null }"
                    @dragover="onGroupDragOver"
                    @dragleave="onGroupDragLeave"
                    @drop="onGroupDrop"
                  >
                    <section
                      v-for="(group, index) in groups"
                      :key="group.key"
                      class="group-card"
                      :data-group-key="group.key"
                      :draggable="canReorderGroups ? 'true' : 'false'"
                      :class="{
                        'group-flash': flashKey === group.key,
                        'group-skipped': !isIncluded(group.key),
                        'group-dragging': dragGroupKey === group.key,
                        'drop-before': dropHintAt(index) === 'before',
                        'drop-after': dropHintAt(index) === 'after',
                      }"
                      @dragstart="onGroupDragStart($event, group)"
                      @dragend="onGroupDragEnd"
                    >
                      <header class="group-card-head">
                        <div class="group-head">
                          <span
                            v-if="groups.length > 1"
                            class="group-grip"
                            :class="{ disabled: !canReorderGroups }"
                            :title="
                              canReorderGroups
                                ? '按住拖动，调整这一组在本次提交里的先后顺序'
                                : '提交中或等待 AI 分组时不能调整顺序'
                            "
                            aria-hidden="true"
                          >
                            <n-icon :component="GripVerticalIcon" size="14" />
                          </span>
                          <n-checkbox
                            :checked="isIncluded(group.key)"
                            :disabled="submitting"
                            :title="
                              isIncluded(group.key)
                                ? '取消勾选后这一组本次不提交'
                                : '勾选后本次提交这一组'
                            "
                            aria-label="本次提交这一组"
                            @update:checked="(checked: boolean) => toggleIncluded(group.key, checked)"
                          />
                          <span class="group-title">第 {{ index + 1 }} 组</span>
                          <span v-if="!isIncluded(group.key)" class="group-skip-hint">
                            本次不提交
                          </span>
                          <n-tag
                            v-if="checks[group.key] && !checks[group.key].conformant"
                            size="small"
                            type="error"
                            :bordered="false"
                            class="group-badge"
                          >
                            不合规
                          </n-tag>
                        </div>
                        <div class="group-head-ops">
                          <n-button
                            text
                            size="small"
                            :disabled="submitting"
                            @click="toggleCollapsed(group.key)"
                          >
                            {{ isCollapsed(group.key) ? "展开" : "收起" }}
                          </n-button>
                          <n-dropdown
                            trigger="click"
                            :options="groupMenu(index)"
                            @select="(key: string | number) => onGroupMenu(key, index, group)"
                          >
                            <n-button
                              text
                              circle
                              size="small"
                              :disabled="submitting"
                              title="上移 / 下移 / 删除这一组"
                              aria-label="本组更多操作"
                            >
                              <template #icon><n-icon :component="DotsIcon" size="16" /></template>
                            </n-button>
                          </n-dropdown>
                        </div>
                      </header>

                      <div class="group-card-body">
                      <div class="group-summary-row" :title="groupSummary(group)">
                        <span class="group-summary" :class="{ missing: !group.description.trim() }">
                          {{ groupSummary(group) }}
                        </span>
                        <span
                          class="subject-counter"
                          :class="{ over: subjectLen(group) > subjectMax }"
                          :title="`标题 ${subjectLen(group)} / ${subjectMax} 字符`"
                        >
                          {{ subjectLen(group) }} / {{ subjectMax }}
                        </span>
                      </div>

                      <n-space v-show="!isCollapsed(group.key)" vertical size="small">
                        <div class="meta-form">
                          <n-select
                            v-model:value="group.type"
                            :options="typeOptions"
                            placeholder="type"
                            filterable
                            :tag="typeOptions.length === 0"
                          />
                          <n-auto-complete
                            v-model:value="group.scope"
                            :options="scopeOptions"
                            placeholder="scope（可选）"
                            clearable
                          />
                          <n-input
                            v-model:value="group.description"
                            placeholder="描述这一组的改动"
                          />
                        </div>

                        <div v-if="group.paths.length" class="group-files">
                          <div
                            v-for="path in visiblePaths(group)"
                            :key="path"
                            class="file-line"
                            :class="{ picked: selectedPath === path }"
                            role="button"
                            tabindex="0"
                            :title="`${path}（${fileState(filesByPath.get(path))}）`"
                            @click="selectFile(path)"
                            @keydown.enter.self.prevent="selectFile(path)"
                            @keydown.space.self.prevent="selectFile(path)"
                          >
                            <span
                              class="file-state-col"
                              :class="fileStateTone(filesByPath.get(path))"
                            >
                              {{ fileStateShort(filesByPath.get(path)) }}
                            </span>
                            <code class="file-path">
                              <span v-if="dirOf(path)" class="dir">{{ dirOf(path) }}</span
                              ><span class="name">{{ baseOf(path) }}</span>
                            </code>
                            <n-dropdown
                              trigger="click"
                              placement="bottom-end"
                              :options="fileMenu(group)"
                              :disabled="submitting"
                              @select="(action: string | number) => onFileMenu(action, group, path)"
                            >
                              <button
                                type="button"
                                class="file-more"
                                title="移到其他组，或拆成新组"
                                aria-label="文件操作"
                                @click.stop
                              >
                                <n-icon :component="DotsIcon" size="14" />
                              </button>
                            </n-dropdown>
                            <button
                              type="button"
                              class="file-remove"
                              title="移出这一组（回到未分组）"
                              aria-label="移出这一组"
                              @click.stop="removeFile(group, path)"
                            >
                              ×
                            </button>
                          </div>
                          <button
                            v-if="group.paths.length > FILES_PREVIEW_LIMIT"
                            type="button"
                            class="link-btn"
                            @click="toggleFiles(group.key)"
                          >
                            {{
                              isFilesExpanded(group.key)
                                ? "收起文件"
                                : `展开其余 ${group.paths.length - FILES_PREVIEW_LIMIT} 个`
                            }}
                          </button>
                        </div>
                        <div v-else class="muted">这一组还没有文件，从「未分组」里加进来</div>

                        <div v-if="blockersOf(group).length" class="violations">
                          <div v-for="item in blockersOf(group)" :key="item.reason" class="violation">
                            <n-tag type="error" size="small" :bordered="false">
                              {{ item.title }}
                            </n-tag>
                            <span class="muted">{{ item.hint }}</span>
                          </div>
                        </div>

                        <!-- 正文与脚注默认收起：一组只留标题、文件与校验结果，需要时再展开 -->
                        <div class="meta-toggle-row">
                          <n-button
                            text
                            size="small"
                            :disabled="submitting"
                            @click="toggleMeta(group.key)"
                          >
                            {{
                              isMetaOpen(group.key)
                                ? "收起正文与脚注"
                                : hasMeta(group)
                                  ? "正文与脚注（已填）"
                                  : "+ 填写正文与脚注"
                            }}
                          </n-button>
                          <span
                            v-if="!isMetaOpen(group.key) && hasMeta(group)"
                            class="meta-preview"
                          >
                            {{ metaPreview(group) }}
                          </span>
                        </div>
                        <n-space v-show="isMetaOpen(group.key)" vertical size="small">
                          <n-input
                            v-model:value="group.body"
                            type="textarea"
                            placeholder="正文（可选）：一行一个要点，如 1. 修复导出列错位"
                            :autosize="{ minRows: 2, maxRows: 5 }"
                          />
                          <n-input
                            v-model:value="group.footer"
                            size="small"
                            placeholder="脚注（可选）：Refs: #123"
                          />
                        </n-space>
                      </n-space>
                      </div>
                    </section>
                  </div>

                  <n-button dashed block @click="addGroup">+ 添加一组</n-button>
                </template>

                <!-- 未分组页签 -->
                <template v-else>
                  <div v-if="unassigned.length === 0" class="empty-note">
                    所有文件都已分组，回到「分组」页签检查后提交。
                  </div>
                  <template v-else>
                    <div class="batch-row">
                      <n-checkbox
                        :checked="allUnassignedSelected"
                        :indeterminate="selectedUnassigned.length > 0 && !allUnassignedSelected"
                        :disabled="submitting"
                        @update:checked="toggleAllUnassigned"
                      >
                        全选
                      </n-checkbox>
                      <span class="muted">已选 {{ selectedUnassigned.length }} 个</span>
                      <n-select
                        size="small"
                        placeholder="加入哪一组"
                        :value="batchTargetKey"
                        :options="groupOptions"
                        :disabled="groups.length === 0 || submitting"
                        style="width: 140px; margin-left: auto"
                        @update:value="(key: string | number | null) => batchTargetKey = typeof key === 'number' ? key : null"
                      />
                      <n-button
                        size="small"
                        quaternary
                        type="primary"
                        :disabled="selectedUnassigned.length === 0 || batchTargetKey === null || submitting"
                        @click="batchTargetKey !== null && assignFiles(selectedUnassigned, batchTargetKey)"
                      >
                        加入选中
                      </n-button>
                    </div>
                    <div class="unassigned-list">
                      <div
                        v-for="file in unassigned"
                        :key="file.path"
                        class="unassigned-row"
                      >
                        <n-checkbox
                          :checked="selectedUnassigned.includes(file.path)"
                          :disabled="submitting"
                          @update:checked="(checked: boolean) => toggleUnassigned(file.path, checked)"
                        />
                        <span class="file-state-col" :class="fileStateTone(file)">
                          {{ fileStateShort(file) }}
                        </span>
                        <code
                          class="file-path unassigned-path"
                          :class="{ picked: selectedPath === file.path }"
                          role="button"
                          tabindex="0"
                          :title="`${file.path}（${fileState(file)}）`"
                          @click="selectFile(file.path)"
                          @keydown.enter.self.prevent="selectFile(file.path)"
                          @keydown.space.self.prevent="selectFile(file.path)"
                        >
                          <span v-if="dirOf(file.path)" class="dir">{{ dirOf(file.path) }}</span
                          ><span class="name">{{ baseOf(file.path) }}</span>
                        </code>
                        <n-dropdown
                          trigger="click"
                          placement="bottom-end"
                          :options="unassignedMenu()"
                          :disabled="groups.length === 0 || submitting"
                          @select="(action: string | number) => onUnassignedMenu(action, file.path)"
                        >
                          <button
                            type="button"
                            class="file-more unassigned-more"
                            :disabled="groups.length === 0 || submitting"
                            title="加入某一组"
                            aria-label="加入某一组"
                            @click.stop
                          >
                            <n-icon :component="DotsIcon" size="14" />
                          </button>
                        </n-dropdown>
                      </div>
                    </div>
                    <div v-if="groups.length === 0" class="muted">
                      还没有分组，先添加一组，再把文件放进去。
                    </div>
                  </template>
                  <n-button dashed block @click="addGroup">+ 添加一组</n-button>
                </template>
              </div>
            </div>
          </div>

          <!-- 右栏：选中文件的 diff（直接切 context.diff，不加额外 IPC） -->
          <aside class="split-diff">
            <header class="diff-head">
              <template v-if="selectedPath">
                <span class="file-state-col" :class="fileStateTone(selectedFile ?? undefined)">
                  {{ selectedFile ? fileStateShort(selectedFile) : "已不在" }}
                </span>
                <code class="file-path diff-path" :title="selectedPath">
                  <span v-if="dirOf(selectedPath)" class="dir">{{ dirOf(selectedPath) }}</span
                  ><span class="name">{{ baseOf(selectedPath) }}</span>
                </code>
                <span v-if="selectedDiff && (selectedDiff.added > 0 || selectedDiff.removed > 0)" class="diff-stat">
                  <span v-if="selectedDiff.added > 0" class="stat-add">+{{ selectedDiff.added }}</span>
                  <span v-if="selectedDiff.removed > 0" class="stat-del">−{{ selectedDiff.removed }}</span>
                </span>
                <n-dropdown
                  trigger="click"
                  placement="bottom-end"
                  :options="diffAssignOptions"
                  :disabled="submitting || groups.length === 0"
                  @select="onDiffAssign"
                >
                  <button
                    type="button"
                    class="diff-assign"
                    :class="{ unassigned: selectedGroupIndex === null }"
                    :disabled="submitting || groups.length === 0"
                    :title="
                      groups.length === 0
                        ? '还没有分组'
                        : '点击改归属：移到其他组，或移出到未分组'
                    "
                    aria-label="修改这个文件所属的分组"
                  >
                    {{ selectedGroupIndex !== null ? `第 ${selectedGroupIndex} 组` : "未分组" }}
                    <n-icon :component="ChevronDownIcon" size="11" class="diff-assign-caret" />
                  </button>
                </n-dropdown>
              </template>
              <span v-else class="diff-head-idle">差异预览</span>
            </header>
            <div ref="diffBody" class="diff-body">
              <div v-if="!selectedPath" class="diff-placeholder">
                <div class="empty-title">还没有选中文件</div>
                <div class="empty-hint">点左侧文件名，在这里看它的 diff，再决定归哪一组</div>
              </div>
              <template v-else-if="selectedDiff">
                <div v-if="selectedDiff.clipped" class="diff-clipped">
                  这个文件 diff 较长，只画前 {{ selectedDiff.rows.length }} / {{ selectedDiff.total }} 行
                </div>
                <div class="diff-lines">
                  <div
                    v-for="(row, i) in selectedDiff.rows"
                    :key="i"
                    class="diff-line"
                    :class="`diff-${row.kind}`"
                  >
                    <span class="diff-ln">{{ row.oldNo ?? "" }}</span>
                    <span class="diff-ln">{{ row.newNo ?? "" }}</span>
                    <span class="diff-text">{{ row.text || " " }}</span>
                  </div>
                </div>
              </template>
              <div v-else class="diff-notice">{{ selectedDiffNotice }}</div>
            </div>
          </aside>
        </div>

        <section v-if="nothingToSplit" class="split-empty">
          <div class="empty-title">工作区里没有未提交的改动</div>
          <div class="empty-hint">没有可拆分的内容；返回提交页继续其他操作。</div>
          <n-button size="small" @click="close">返回提交</n-button>
        </section>
      </div>
    </div>

    <footer v-if="!success && !nothingToSplit" class="split-footer">
      <button
        v-if="blockLocatable"
        type="button"
        class="block-link"
        title="点击定位到对应位置"
        @click="focusBlock"
      >
        {{ blockReason }}
      </button>
      <span v-else-if="blockReason" class="block-reason">{{ blockReason }}</span>
      <span v-else class="muted">{{ footerNote }}</span>
      <n-space align="center" size="small">
        <n-button size="small" :disabled="submitting" @click="close">返回提交</n-button>
        <n-button
          type="primary"
          size="small"
          :loading="submitting"
          :disabled="!canSubmit"
          @click="submit"
        >
          {{ submitLabel }}
        </n-button>
      </n-space>
    </footer>
  </section>
</template>

<style scoped>
.split-workspace {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  gap: 12px;
  /* 以工作台自身宽度（不是视口）决定何时改成上下堆叠：侧栏展开与否都算得准 */
  container: split / inline-size;
}

/* 顶栏与底栏：与提交页 list-card 同一套壳（surface 底 + 1px 边框 + 6px 圆角） */
.split-topbar,
.split-footer {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 8px 12px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

.split-heading {
  display: flex;
  align-items: baseline;
  gap: 12px;
  min-width: 0;
}

/* 窗口窄时副标题先省略，别把右边两颗按钮挤出顶栏 */
.split-heading .muted {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.split-title {
  flex: none;
  font-size: 14px;
  font-weight: 600;
  color: var(--text-1);
  white-space: nowrap;
}

.split-main {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.split-content {
  display: flex;
  flex: 1;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}

.split-content.is-done {
  overflow-y: auto;
}

/* 成功态沿用与分组卡同一套壳（surface 底 + 1px 边框 + 6px 圆角） */
.done-card {
  flex: none;
  width: 100%;
  max-width: 640px;
  margin: 24px auto 0;
  padding: 14px 16px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

/* 两栏：左清单按固定预算让位，右 diff 吃满剩余宽度（diff 最需要横向空间） */
.split-columns {
  flex: 1;
  min-height: 0;
  display: flex;
  gap: 12px;
}

/* 左清单按比例给宽：窄了保底 440px，宽屏上限 600px，余下都归 diff */
.split-left {
  flex: 0 0 clamp(440px, 34vw, 600px);
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.split-tabs {
  flex: none;
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 0 2px;
  border-bottom: 1px solid var(--border);
}

.split-tab {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px 8px;
  border: none;
  background: none;
  font-family: inherit;
  font-size: 13px;
  color: var(--text-3);
  cursor: pointer;
}

.split-tab:hover {
  color: var(--text-1);
}

.split-tab.active {
  color: var(--text-1);
  font-weight: 600;
}

.split-tab.active::after {
  content: "";
  position: absolute;
  left: 8px;
  right: 8px;
  bottom: -1px;
  height: 2px;
  border-radius: 1px;
  background: var(--accent);
}

.tab-count {
  padding: 0 5px;
  border-radius: 8px;
  background: var(--surface-sunken);
  font-size: 11px;
  font-weight: 400;
  color: var(--text-3);
}

.split-tab.warn .tab-count {
  background: var(--warn-bg);
  color: var(--warn-text);
}

/* 页签右侧的批量勾选：小号文字按钮，靠右对齐，不挤占页签 */
.tabs-actions {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  margin-left: auto;
  padding-right: 2px;
}

.tabs-action {
  height: 20px;
  padding: 0 6px;
  border: 1px solid transparent;
  border-radius: 4px;
  background: transparent;
  font-family: inherit;
  font-size: 11px;
  color: var(--text-3);
  cursor: pointer;
}

.tabs-action:hover:not(:disabled) {
  border-color: var(--border);
  background: var(--surface-hover);
  color: var(--text-1);
}

.tabs-action:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -1px;
}

.tabs-action:disabled {
  cursor: default;
  opacity: 0.4;
}

.split-error {
  flex: none;
}

.split-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 2px 4px 2px 0;
}

.split-column {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.block-reason {
  font-size: 12px;
  color: var(--warn-text);
}

/* 可定位的拦截原因：做成偏文字的链接，不抢主按钮的注意力 */
.block-link {
  padding: 0;
  background: none;
  border: none;
  font-size: 12px;
  color: var(--warn-text);
  text-align: left;
  font-family: inherit;
  cursor: pointer;
  text-decoration: underline;
  text-decoration-style: dotted;
  text-underline-offset: 3px;
}

.block-link:hover {
  text-decoration-style: solid;
}

/* 定位后短暂描边，知道刚才跳到了哪张卡 */
.group-flash {
  box-shadow: 0 0 0 2px var(--accent);
  transition: box-shadow 160ms ease;
}

/* 取消勾选的组本次不提交：只压暗正文，头部保持实色（勾选框与操作仍可点清晰），勾回去即恢复 */
.group-skipped .group-card-body {
  opacity: 0.6;
}

.group-skipped .group-card-head {
  background: var(--surface-sunken);
}

/* AI 等待块：不遮内容，只占一条说明 */
.ai-wait {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 14px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

.ai-wait-text {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.ai-wait-title {
  font-size: 13px;
  color: var(--text-1);
}

.ai-cancel {
  flex: none;
  align-self: flex-start;
  margin-left: auto;
}

/* 等待分组时的流式预览：模型输出的是分组 JSON，只用来证明还在吐字 */
.ai-stream {
  margin: 0;
  padding: 8px 10px;
  border: 1px dashed var(--border);
  border-radius: 6px;
  max-height: 160px;
  overflow: auto;
  white-space: pre-wrap;
  word-break: break-word;
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-3);
}

.ai-off {
  flex: none;
  padding: 0 2px;
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-3);
}

.split-empty {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 24px;
  text-align: center;
}

.ai-pending {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  font-size: 12px;
  color: var(--text-2);
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

/* 分组卡纵向列表：整块接收拖拽事件，卡片间隙里也能算出落点，不用精确压在卡片上 */
.group-list {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.group-list.is-sorting {
  user-select: none;
}

/* 分组卡：与提交页 .list-card / .list-head 同一套壳（surface 底 + 1px 边框 + 6px 圆角，28px 头） */
.group-card {
  flex: none;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}

/* 拖拽排序：来源卡片降透明；插入线贴在目标卡片上/下沿，不挤动列表 */
.group-card.group-dragging {
  opacity: 0.5;
}

.group-card.drop-before {
  box-shadow: 0 -2px 0 0 var(--accent);
}

.group-card.drop-after {
  box-shadow: 0 2px 0 0 var(--accent);
}

.group-card-head {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 28px;
  padding: 0 6px 0 9px;
  border-bottom: 1px solid var(--border);
}

.group-card-body {
  padding: 10px 10px 12px;
}

.group-head {
  display: flex;
  flex: 1;
  align-items: center;
  gap: 8px;
  min-width: 0;
  overflow: hidden;
}

.group-head :deep(.n-checkbox) {
  flex: none;
}

/* 组头左侧拖拽把手：只作视觉提示，组头空白与标题上也能起拖 */
.group-grip {
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 12px;
  height: 20px;
  margin-right: -5px;
  color: var(--text-3);
  opacity: 0.55;
  cursor: grab;
}

.group-card-head:hover .group-grip {
  opacity: 0.9;
}

.group-grip:active {
  cursor: grabbing;
}

.group-grip.disabled {
  cursor: default;
  opacity: 0.25;
}

.group-title {
  flex: none;
  font-size: 12px;
  font-weight: 600;
  color: var(--text-3);
}

.group-card[draggable="true"] .group-title {
  cursor: grab;
}

.group-badge {
  flex: none;
}

.group-skip-hint {
  flex: none;
  font-size: 11px;
  color: var(--text-3);
}

.group-head-ops {
  flex: none;
  display: flex;
  align-items: center;
  gap: 2px;
}

/* 摘要行：改写后的标题预览 + 字符数。折叠时也常驻，计数有固定占位，不随输入跳高度 */
.group-summary-row {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
  margin-bottom: 8px;
}

.group-summary {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  font-size: 12px;
  color: var(--text-2);
  white-space: nowrap;
  text-overflow: ellipsis;
}

.group-summary.missing {
  color: var(--text-3);
}

.subject-counter {
  flex: none;
  font-size: 11px;
  color: var(--text-3);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.subject-counter.over {
  font-weight: 600;
  color: var(--error-text);
}

/* 描述行三列定宽：type / scope 不随内容抖，描述吃掉剩余宽度，窄左栏也不折行 */
.meta-form {
  display: grid;
  grid-template-columns: 92px 124px minmax(0, 1fr);
  gap: 6px;
  align-items: center;
}

.meta-form > * {
  width: 100%;
  min-width: 0;
}

/* 分组提示：默认一行摘要，展开后逐项列出，不再把卡片挤下去 */
.ai-notes {
  font-size: 12px;
  color: var(--text-2);
}

.ai-notes > summary {
  cursor: pointer;
  user-select: none;
  opacity: 0.75;
}

.ai-note {
  margin-top: 6px;
}

.ai-note-title {
  color: var(--text-1);
}

.ai-note-line {
  margin-top: 2px;
  line-height: 1.6;
  opacity: 0.75;
  word-break: break-all;
}

.muted {
  font-size: 12px;
  opacity: 0.7;
}

.meta-toggle-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: -2px;
}

.meta-preview {
  font-size: 11px;
  color: var(--text-3);
}

/* 组内文件与未分组文件共用的一套紧凑行：状态短语 + 两段路径 */
.group-files {
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.file-line {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 26px;
  min-width: 0;
  padding: 0 4px;
  border-radius: 4px;
  cursor: pointer;
}

.file-line:hover {
  background: var(--surface-hover);
}

.file-line.picked {
  background: var(--surface-selected);
}

.file-line:focus-visible,
.unassigned-path:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}

/* 状态列定宽让各行路径左对齐；短语已缩成单个词（最长「类型变更」4 字），不会截断 */
.file-state-col {
  flex: none;
  width: 48px;
  font-size: 11px;
  color: var(--text-3);
  white-space: nowrap;
}

.file-state-col.tone-ok {
  color: var(--ok-text);
}

.file-state-col.tone-warn {
  color: var(--warn-text);
}

.file-state-col.tone-error {
  color: var(--error-text);
}

.file-state-col.tone-accent {
  color: var(--accent);
}

.file-path {
  display: flex;
  flex: 1;
  align-items: baseline;
  min-width: 0;
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--text-1);
}

/* 目录先被压到省略，文件名保持完整（和提交页清单同一策略） */
.file-path .dir {
  flex: 0 100 auto;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  color: var(--text-3);
}

.file-path .name {
  flex: 0 1 auto;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.file-more,
.file-remove {
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  padding: 0;
  border: none;
  border-radius: 3px;
  background: none;
  font-size: 14px;
  line-height: 1;
  color: var(--text-3);
  cursor: pointer;
  opacity: 0;
}

/* 行内操作只在悬停 / 当前行出现：平时每行只剩状态与路径，不挂一串符号 */
.file-line:hover .file-more,
.file-line:hover .file-remove,
.file-line.picked .file-more,
.file-line.picked .file-remove,
.file-more:focus-visible,
.file-remove:focus-visible {
  opacity: 0.65;
}

.file-more:hover,
.file-remove:hover {
  color: var(--text-1);
  background: var(--surface-selected);
  opacity: 1;
}

.link-btn {
  align-self: flex-start;
  margin-top: 2px;
  padding: 2px 4px;
  border: none;
  border-radius: 4px;
  background: none;
  font-family: inherit;
  font-size: 12px;
  color: var(--accent);
  cursor: pointer;
}

.link-btn:hover {
  background: var(--surface-hover);
}

.violations {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.violation {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
}

.empty-note {
  padding: 12px 4px;
  font-size: 12px;
  color: var(--text-3);
}

.batch-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px 8px;
  padding: 0 2px 2px;
}

.unassigned-list {
  display: flex;
  flex-direction: column;
}

.unassigned-row {
  display: flex;
  align-items: center;
  gap: 6px;
  min-height: 28px;
  padding: 0 2px;
}

.unassigned-path {
  flex: 1;
  min-width: 0;
  padding: 3px 4px;
  border-radius: 4px;
  cursor: pointer;
}

.unassigned-path:hover {
  background: var(--surface-hover);
}

.unassigned-path.picked {
  background: var(--surface-selected);
}

/* 未分组行只有一个「加入某组」动作，图标常显（淡一点）；悬停 / 当前行加深 */
.unassigned-more {
  opacity: 0.55;
}

.unassigned-row:hover .unassigned-more,
.unassigned-more:focus-visible {
  opacity: 0.9;
}

.unassigned-more:disabled {
  color: var(--text-3);
  cursor: default;
  opacity: 0.25;
}

/* ---- 右侧 diff 栏 ---- */
.split-diff {
  flex: 1 1 0;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}

.diff-head {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  height: 30px;
  padding: 0 10px;
  border-bottom: 1px solid var(--border);
  font-size: 12px;
}

.diff-head-idle {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-3);
}

.diff-path {
  flex: 1;
  min-width: 0;
}

.diff-stat {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 11px;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.stat-add {
  color: var(--ok-text);
}

.stat-del {
  color: var(--error-text);
}

.diff-assign {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 3px;
  height: 20px;
  padding: 0 6px;
  border: 1px solid transparent;
  border-radius: 4px;
  background: transparent;
  font-size: 11px;
  color: var(--text-3);
  cursor: pointer;
}

.diff-assign:hover:not(:disabled) {
  border-color: var(--border);
  background: var(--surface-hover);
  color: var(--text-1);
}

.diff-assign:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -1px;
}

.diff-assign:disabled {
  cursor: default;
  opacity: 0.55;
}

.diff-assign.unassigned {
  color: var(--warn-text);
}

.diff-assign-caret {
  opacity: 0.7;
}

.diff-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
}

.diff-placeholder {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 3px;
  height: 100%;
  min-height: 180px;
  text-align: center;
}

.empty-title {
  font-size: 13px;
  color: var(--text-2);
}

.empty-hint {
  font-size: 12px;
  color: var(--text-3);
}

.diff-notice {
  padding: 14px 16px;
  font-size: 12px;
  line-height: 1.7;
  color: var(--text-2);
}

.diff-clipped {
  padding: 6px 12px;
  border-bottom: 1px solid var(--border);
  font-size: 11px;
  color: var(--text-3);
}

/* 单行不折行：diff 宁愿横向滚，也不能把缩进和列位折断 */
.diff-lines {
  display: inline-block;
  vertical-align: top;
  min-width: 100%;
  padding: 4px 0;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 18px;
}

.diff-line {
  display: flex;
  align-items: stretch;
  white-space: pre;
}

/* 双列行号（旧 / 新）：只读，不参与复制选择 */
.diff-ln {
  flex: none;
  width: 32px;
  padding-right: 8px;
  font-size: 11px;
  color: var(--text-3);
  text-align: right;
  opacity: 0.65;
  user-select: none;
}

.diff-text {
  flex: none;
  padding: 0 14px 0 6px;
  white-space: pre;
}

.diff-line.diff-add {
  background: var(--ok-bg);
}

.diff-line.diff-del {
  background: var(--error-bg);
}

.diff-line.diff-hunk {
  background: var(--surface-sunken);
  color: var(--text-3);
}

.diff-line.diff-meta {
  color: var(--text-3);
}

.diff-line.diff-ctx {
  color: var(--text-2);
}

/* 部分提交回执：浅底一条，不抢下面分组卡片的视觉重心 */
.partial-done {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 4px;
  margin-bottom: 12px;
  padding: 8px 12px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

.partial-head {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.partial-head .done-title {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.partial-head .muted {
  flex: none;
  margin-left: auto;
}

.partial-close {
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  padding: 0;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
}

.partial-close:hover {
  background: var(--surface-hover);
  color: var(--text-1);
}

.partial-close:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -1px;
}

/* 成功态：一行结论 + 每条提交一行 + 灰字还原点 */
.done {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.done-head {
  display: flex;
  align-items: center;
  gap: 8px;
}

.done-check {
  color: var(--ok-text);
}

.done-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-1);
}

.commit-row {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 13px;
  min-width: 0;
}

.commit-row code {
  flex: none;
}

/* 标题不折行：长描述省略号收尾，完整内容在 title 里 */
.commit-row span {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.done-note {
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-3);
}

.done-actions {
  display: flex;
  justify-content: flex-end;
  margin-top: 4px;
}

.raw-output {
  margin: 4px 0 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}

/* ---- 首屏加载骨架：区域结构先摆好，比整块空白转圈稳 ---- */
.skeleton-tabs {
  flex: none;
  display: flex;
  align-items: center;
  gap: 10px;
  height: 31px;
  padding: 0 8px;
  border-bottom: 1px solid var(--border);
}

.skeleton-list {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-top: 2px;
}

.skeleton-card {
  display: flex;
  flex-direction: column;
  gap: 9px;
  padding: 12px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

.skeleton-diff-body {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 14px 12px;
}

.skeleton-bar {
  height: 10px;
  border-radius: 4px;
  background: linear-gradient(
    90deg,
    var(--surface-sunken) 25%,
    var(--surface-hover) 50%,
    var(--surface-sunken) 75%
  );
  background-size: 200% 100%;
  animation: skeleton-shimmer 1.3s linear infinite;
}

.w30 { width: 30%; }
.w44 { width: 44px; }
.w45 { width: 45%; }
.w50 { width: 50%; }
.w55 { width: 55%; }
.w60 { width: 60%; }
.w64 { width: 64px; }
.w70 { width: 70%; }
.w72 { width: 72%; }
.w80 { width: 80%; }
.w85 { width: 85%; }
.w88 { width: 88%; }

@keyframes skeleton-shimmer {
  from { background-position: 200% 0; }
  to { background-position: -200% 0; }
}

@media (prefers-reduced-motion: reduce) {
  .skeleton-bar { animation: none; }
}

/* 工作台太窄（分屏半边 / 侧栏展开）时左右并排会把两栏挤扁：改为清单在上、diff 在下整列滚 */
@container split (max-width: 840px) {
  .split-columns {
    flex-direction: column;
    overflow-y: auto;
    padding-right: 4px;
  }

  .split-left {
    flex: none;
  }

  .split-left .split-scroll {
    overflow: visible;
  }

  .split-diff {
    flex: none;
    height: 380px;
  }
}
</style>
