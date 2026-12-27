<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { onBeforeRouteLeave, useRouter } from "vue-router";
import {
  NAlert,
  NButton,
  NDropdown,
  NInputNumber,
  NPopover,
  NSpin,
  NTag,
  NTooltip,
  useDialog,
  useMessage,
} from "naive-ui";
import type { DropdownOption } from "naive-ui";
import { wrapError, type GitTidyError } from "@/api/client";
import {
  conflictBlocks,
  conflictWorktreeContent,
  conflictWorktreeHash,
  type Conflict,
  type MergeBlock,
  type ResolvedConflict,
} from "@/api/write";
import { INTERRUPT_LABEL } from "@/api/refs";
import { useExternalEditor } from "@/composables/useExternalEditor";
import { detectLang, highlightCached, type Token, type TokenKind } from "@/lib/highlight";
import { useReposStore } from "@/stores/repos";
import { useWriteStore } from "@/stores/write";

/**
 * 冲突解决页（对齐 IDEA 的两层界面）：
 *
 * - 清单态：文件 / 我方状态 / 对方状态 / 操作，逐行「采用我方 / 采用对方」，三方文本冲突
 *   另有「合并…」进入合并工具。
 * - 合并工具态：左「我方 / 基准」只读、中「结果」（逐块取舍或直接编辑）、右「对方」只读。
 *   每个块的高亮位置由 Rust 侧 `conflict_blocks` 算好（行号 + 两侧正文），
 *   前端只负责画和拼结果，不自己算三方 diff。
 */
const repos = useReposStore();
const writes = useWriteStore();
const router = useRouter();
const dialog = useDialog();
const message = useMessage();
const { editorConfigured, open: openInEditor } = useExternalEditor();

const conflicts = computed(() => writes.conflicts);
const repoId = computed(() => repos.currentId);
const interruptLabel = computed(() => INTERRUPT_LABEL[repos.interrupt]);

const mode = ref<"list" | "merge">("list");
const selectedPath = ref<string | null>(null);
/** 清单态的文件名过滤（冲突文件很多时用） */
const listFilter = ref("");
const filteredConflicts = computed(() => {
  const q = listFilter.value.trim().toLowerCase();
  if (!q) return conflicts.value;
  return conflicts.value.filter(
    (c) =>
      c.path.toLowerCase().includes(q) ||
      (c.otherPath ?? "").toLowerCase().includes(q) ||
      (c.renameFrom ?? "").toLowerCase().includes(q),
  );
});

const KIND_SHORT: Record<Conflict["kind"], string> = {
  content: "内容冲突",
  modifyDelete: "改删",
  deleteModify: "删改",
  bothAdded: "两边新增",
  renameRename: "双改名",
  binary: "二进制",
  submodule: "子模块",
};

function shortKind(c: Conflict): string {
  return KIND_SHORT[c.kind];
}

/** 这一侧在冲突里是什么状态（已删除 / 新增 / 修改） */
function sideState(c: Conflict, side: "ours" | "theirs"): string {
  if (!c.sides[side]) return "已删除";
  if (c.status === "AA") return "新增";
  if (c.kind === "submodule") return "指针";
  if (c.sides.binary) return "二进制";
  return "修改";
}

/** 这一侧的按钮文案：这一侧不存在时按钮语义是「接受删除」而不是「采用」 */
function sideActionLabel(c: Conflict, side: "ours" | "theirs"): string {
  if (!c.sides[side]) return "接受删除";
  return side === "ours" ? "采用我方" : "采用对方";
}

async function pickSide(c: Conflict, side: "ours" | "theirs") {
  if (writes.busy) return;
  const id = repoId.value;
  const order = conflicts.value.map((item) => item.path);
  const index = order.indexOf(c.path);
  const done = c.sides[side]
    ? await writes.resolveConflict(c.path, { how: side })
    : await writes.acceptConflictDeletion(c.path);
  if (!done) return;
  if (id !== null) {
    clearSavedDraft(id, c.path);
    // 整份选边也有内容落盘：读回来存一条历史（接受删除时文件不存在，就不记了）
    const written = await conflictWorktreeContent(id, c.path).catch(() => null);
    if (written !== null) recordResolved(side, c.path, written, null);
  }
  const rest = done.conflicts;
  if (rest.length === 0) {
    selectedPath.value = null;
    return;
  }
  const nextIndex = Math.min(index, rest.length - 1);
  selectedPath.value = rest[nextIndex]?.path ?? rest[0].path;
}

function onRowDblClick(c: Conflict) {
  if (c.threeWay) void openMerge(c);
}

// ---------------------------------------------------------------- 合并工具态

type BlockChoice = "ours" | "theirs" | "both";
type Side = "ours" | "theirs";
/** 冲突块内按行取舍：side 侧的 [from, to) 行（块内 0-based 行号） */
interface LinePick {
  side: Side;
  from: number;
  to: number;
}

const mergePath = ref<string | null>(null);
const mergeBlocks = ref<MergeBlock[]>([]);
const choices = reactive(new Map<number, BlockChoice>());
/** 冲突块的行级部分取舍：存在时优先于 choices，两者互斥 */
const partials = reactive(new Map<number, LinePick[]>());
/** 手动展开行级勾选框的冲突块 id；还没决定的冲突块默认就是展开的 */
const lineMode = reactive(new Set<number>());

/** 侧栏行选区：块 id、哪一侧、锚点与活动端（块内 0-based 行号） */
interface LineRange {
  blockId: number;
  side: Side;
  anchor: number;
  head: number;
}
/** 已松开鼠标、等待确认的选区；x / y 是浮动操作条的位置（视口坐标） */
const sideSelection = ref<(LineRange & { x: number; y: number }) | null>(null);
/** 正在拖选中的选区（还没松开） */
const dragSelect = ref<LineRange | null>(null);
const mergeLoading = ref(false);
const mergeError = ref<GitTidyError | null>(null);
const applying = ref(false);
const activeBlock = ref<number | null>(null);
/** 当前面板里的取舍已经写回工作区草稿（再离开就不必提示"未保存"） */
const draftSaved = ref(false);
let mergeSeq = 0;

/* ---- 外部改动检测：打开面板时记下工作区文件内容哈希，写回前再比一次 ---- */

let worktreeBaseline: string | null = null;
let worktreeBaselineSet = false;
/** 窗口重新获得焦点时发现工作区文件变了（还没处理） */
const externalChanged = ref(false);

/* ---- 草稿取舍的本地持久化：保存草稿后离开 / 重进能接着上次的取舍 ---- */

interface SavedDraft {
  signature: string;
  ignoreWhitespace: boolean;
  choices: [number, BlockChoice][];
  /** 行级部分取舍（按块 id）；旧草稿没有这个字段 */
  partials?: [number, LinePick[]][];
  /** 保存时正展开行级勾选框的冲突块 id */
  lineMode?: number[];
  manualMode: boolean;
  manualText: string;
  manualBase: string;
}
const DRAFT_STORE_KEY = "git-tidy:conflict-drafts";

function readDraftStore(): Record<string, SavedDraft> {
  try {
    const raw = localStorage.getItem(DRAFT_STORE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    return parsed && typeof parsed === "object" ? (parsed as Record<string, SavedDraft>) : {};
  } catch {
    return {};
  }
}

function writeDraftStore(store: Record<string, SavedDraft>) {
  try {
    localStorage.setItem(DRAFT_STORE_KEY, JSON.stringify(store));
  } catch {
    /* 存不进 localStorage 只影响草稿恢复，不影响主流程 */
  }
}

function draftStoreKey(id: number, path: string): string {
  return `${id}::${path}`;
}

/** FNV-1a 32 位：只用来判断块内容有没有变过，不用于安全场景 */
function hashText(text: string): string {
  let hash = 0x811c9dc5;
  for (let i = 0; i < text.length; i += 1) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193);
  }
  return (hash >>> 0).toString(36);
}

function blocksSignature(blocks: MergeBlock[]): string {
  return blocks
    .map(
      (b) =>
        `${b.kind}:${b.oursStart}-${b.oursEnd}:${b.theirsStart}-${b.theirsEnd}:${hashText(b.ours)}:${hashText(b.theirs)}`,
    )
    .join("|");
}

function loadSavedDraft(id: number, path: string): SavedDraft | null {
  const store = readDraftStore();
  return store[draftStoreKey(id, path)] ?? null;
}

function storeSavedDraft(id: number, path: string, draft: SavedDraft) {
  const store = readDraftStore();
  store[draftStoreKey(id, path)] = draft;
  writeDraftStore(store);
}

function clearSavedDraft(id: number, path: string) {
  const store = readDraftStore();
  const key = draftStoreKey(id, path);
  if (key in store) {
    delete store[key];
    writeDraftStore(store);
  }
}

/** 清单刷新后把已经不在冲突列表里的路径从草稿存储里删掉 */
function pruneSavedDrafts(id: number, keep: string[]) {
  const store = readDraftStore();
  const prefix = `${id}::`;
  const allowed = new Set(keep);
  let changed = false;
  for (const key of Object.keys(store)) {
    if (!key.startsWith(prefix)) continue;
    if (!allowed.has(key.slice(prefix.length))) {
      delete store[key];
      changed = true;
    }
  }
  if (changed) writeDraftStore(store);
}

/* ---- 视图开关偏好：记住词高亮 / 忽略空白 / 折叠 / 联动滚动 / 折叠参数 ---- */

interface ConflictPrefs {
  wordHighlight: boolean;
  ignoreWhitespace: boolean;
  collapseUnchanged: boolean;
  syncScroll: boolean;
  foldMin: number;
  foldContext: number;
}

const PREFS_KEY = "git-tidy:conflict-prefs";
const DEFAULT_FOLD_MIN = 12;
const DEFAULT_FOLD_CONTEXT = 3;

function clampInt(value: unknown, fallback: number, min: number, max: number): number {
  if (value === null || value === undefined || value === "") return fallback;
  const n = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(max, Math.max(min, Math.round(n)));
}

function readPrefs(): ConflictPrefs {
  const fallback: ConflictPrefs = {
    wordHighlight: true,
    ignoreWhitespace: false,
    collapseUnchanged: true,
    syncScroll: false,
    foldMin: DEFAULT_FOLD_MIN,
    foldContext: DEFAULT_FOLD_CONTEXT,
  };
  try {
    const raw = localStorage.getItem(PREFS_KEY);
    if (!raw) return fallback;
    const parsed = JSON.parse(raw) as Partial<Record<keyof ConflictPrefs, unknown>>;
    if (!parsed || typeof parsed !== "object") return fallback;
    const bool = (value: unknown, fallbackValue: boolean) =>
      typeof value === "boolean" ? value : fallbackValue;
    return {
      wordHighlight: bool(parsed.wordHighlight, fallback.wordHighlight),
      ignoreWhitespace: bool(parsed.ignoreWhitespace, fallback.ignoreWhitespace),
      collapseUnchanged: bool(parsed.collapseUnchanged, fallback.collapseUnchanged),
      syncScroll: bool(parsed.syncScroll, fallback.syncScroll),
      foldMin: clampInt(parsed.foldMin, fallback.foldMin, 4, 500),
      foldContext: clampInt(parsed.foldContext, fallback.foldContext, 0, 10),
    };
  } catch {
    return fallback;
  }
}

const prefs = readPrefs();

function savePrefs() {
  try {
    const data: ConflictPrefs = {
      wordHighlight: wordHighlight.value,
      ignoreWhitespace: ignoreWhitespace.value,
      collapseUnchanged: collapseUnchanged.value,
      syncScroll: syncScroll.value,
      foldMin: foldMin.value,
      foldContext: foldContext.value,
    };
    localStorage.setItem(PREFS_KEY, JSON.stringify(data));
  } catch {
    /* 存不进 localStorage 只影响下次的默认开关，不影响合并 */
  }
}

/* ---- 本机解决历史：每次标成已解决前留一份结果和草稿，列表页可查、可复制、可写回 ---- */

interface ResolvedRecord {
  time: number;
  path: string;
  /** 怎么解决的：merge / manual / mark / ours / theirs */
  how: string;
  /** 当时写回 / 暂存的正文（内容过大时为空） */
  result: string;
  /** 解决前工作区里的草稿（带冲突标记）；拿不到或过大时为 null */
  draft: string | null;
  /** 正文过大没存进 localStorage */
  oversize?: boolean;
}

const HISTORY_KEY = "git-tidy:conflict-history";
const HISTORY_LIMIT = 20;
const HISTORY_TEXT_LIMIT = 200_000;

function readHistoryStore(): Record<string, ResolvedRecord[]> {
  try {
    const raw = localStorage.getItem(HISTORY_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, ResolvedRecord[]> = {};
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (!Array.isArray(value)) continue;
      const list: ResolvedRecord[] = [];
      for (const item of value) {
        if (!item || typeof item !== "object") continue;
        const rec = item as Partial<ResolvedRecord>;
        if (typeof rec.path !== "string" || typeof rec.time !== "number") continue;
        list.push({
          time: rec.time,
          path: rec.path,
          how: typeof rec.how === "string" ? rec.how : "merge",
          result: typeof rec.result === "string" ? rec.result : "",
          draft: typeof rec.draft === "string" ? rec.draft : null,
          oversize: rec.oversize === true ? true : undefined,
        });
      }
      if (list.length) out[key] = list.slice(0, HISTORY_LIMIT);
    }
    return out;
  } catch {
    return {};
  }
}

const historyStore = ref<Record<string, ResolvedRecord[]>>(readHistoryStore());

const repoHistory = computed<ResolvedRecord[]>(() => {
  const id = repoId.value;
  return id === null ? [] : (historyStore.value[String(id)] ?? []);
});

function persistHistory() {
  let data = historyStore.value;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    try {
      localStorage.setItem(HISTORY_KEY, JSON.stringify(data));
      return;
    } catch {
      // 配额不够：每个仓库只留最新的一半，再试一次
      const trimmed: Record<string, ResolvedRecord[]> = {};
      let changed = false;
      for (const [key, list] of Object.entries(data)) {
        const keep = list.slice(0, Math.floor(list.length / 2));
        if (keep.length !== list.length) changed = true;
        if (keep.length) trimmed[key] = keep;
      }
      if (!changed) return;
      data = trimmed;
      historyStore.value = data;
    }
  }
}

function recordResolved(how: string, path: string, result: string, draft: string | null) {
  const id = repoId.value;
  if (id === null) return;
  const oversize = result.length > HISTORY_TEXT_LIMIT;
  const entry: ResolvedRecord = {
    time: Date.now(),
    path,
    how,
    result: oversize ? "" : result,
    draft: draft !== null && draft.length <= HISTORY_TEXT_LIMIT ? draft : null,
    oversize: oversize ? true : undefined,
  };
  const key = String(id);
  const list = historyStore.value[key] ?? [];
  historyStore.value = {
    ...historyStore.value,
    [key]: [entry, ...list].slice(0, HISTORY_LIMIT),
  };
  persistHistory();
}

function formatHistoryTime(ts: number): string {
  const date = new Date(ts);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function historyHowLabel(how: string): string {
  if (how === "manual") return "直接编辑结果";
  if (how === "mark") return "标记已解决（外部编辑器）";
  if (how === "ours") return "采用我方";
  if (how === "theirs") return "采用对方";
  return "逐块合并";
}

async function copyHistory(record: ResolvedRecord, which: "result" | "draft") {
  const text = which === "draft" ? (record.draft ?? "") : record.result;
  try {
    await navigator.clipboard.writeText(text);
    message.success(which === "draft" ? "已复制解决前草稿" : "已复制解决结果");
  } catch {
    message.error("复制失败，剪贴板不可用");
  }
}

function writeBackHistory(record: ResolvedRecord) {
  if (writes.busy) return;
  dialog.warning({
    title: "把这份结果写回工作区？",
    content: `会用历史记录里的结果覆盖工作区文件「${record.path}」，不会自动 git add。`,
    positiveText: "写回",
    negativeText: "取消",
    onPositiveClick: async () => {
      const ok = await writes.saveConflictDraft(record.path, record.result);
      if (ok) message.success("已写回工作区（未暂存）");
      else message.error(writes.error?.message ?? "写回失败");
    },
  });
}

function clearHistory() {
  const id = repoId.value;
  if (id === null || !repoHistory.value.length) return;
  dialog.warning({
    title: "清空当前仓库的解决历史？",
    content: "只清本机保存的记录，不影响工作区和提交。",
    positiveText: "清空",
    negativeText: "取消",
    onPositiveClick: () => {
      const next = { ...historyStore.value };
      delete next[String(id)];
      historyStore.value = next;
      persistHistory();
    },
  });
}

function removeHistoryRecord(record: ResolvedRecord) {
  const id = repoId.value;
  if (id === null) return;
  const key = String(id);
  const list = historyStore.value[key] ?? [];
  const index = list.indexOf(record);
  if (index < 0) return;
  historyStore.value = {
    ...historyStore.value,
    [key]: [...list.slice(0, index), ...list.slice(index + 1)],
  };
  persistHistory();
}

function undoResolvedHistory(record: ResolvedRecord) {
  if (writes.busy) return;
  dialog.warning({
    title: "恢复为未解决？",
    content: `会把「${record.path}」从已解决退回未解决：恢复索引里的三方版本，并在工作区重新写入冲突标记。仅当前合并 / 变基还在进行时可用。`,
    positiveText: "恢复",
    negativeText: "取消",
    onPositiveClick: async () => {
      const done = await writes.undoResolvedConflict(record.path);
      if (!done) {
        message.error(writes.error?.message ?? "恢复失败");
        return;
      }
      removeHistoryRecord(record);
      message.success("已恢复为未解决");
      if (mode.value === "merge" && mergePath.value === record.path) {
        await loadBlocks(record.path);
      }
    },
  });
}

const oursScroll = ref<HTMLElement | null>(null);
const theirsScroll = ref<HTMLElement | null>(null);
const resultScroll = ref<HTMLElement | null>(null);

/** 左侧对照栏显示哪一版：我方（HEAD）或共同基准 */
const leftView = ref<"ours" | "base">("ours");

/** 忽略空白差异后再划分块（`git diff -w`） */
const ignoreWhitespace = ref(prefs.ignoreWhitespace);
/** 两侧块内的词级差异高亮 */
const wordHighlight = ref(prefs.wordHighlight);
/** 三栏滚动联动（默认关，避免抢用户的滚动） */
const syncScroll = ref(prefs.syncScroll);

/** 结果栏直接编辑文本的模式（类似 IDEA 的可编辑 Result，但不引入新依赖） */
const manualMode = ref(false);
const manualText = ref("");
/** 进入手动编辑时的文本快照：用来判断有没有改过、切换时要不要拦截 */
const manualBase = ref("");
const manualArea = ref<HTMLTextAreaElement | null>(null);
/** 输入法组合期间露出 textarea 自己的文字，不然候选词下划线看不见 */
const composing = ref(false);
const manualScroll = reactive({ top: 0, left: 0 });

const mergeConflict = computed(
  () => conflicts.value.find((c) => c.path === mergePath.value) ?? null,
);
const lang = computed(() => (mergePath.value ? detectLang(mergePath.value) : "text"));

/** 按行切，不带换行符，给模板逐行渲染高亮用 */
function splitLines(text: string): string[] {
  if (text === "") return [];
  const out = text.split("\n");
  if (out[out.length - 1] === "") out.pop();
  return out;
}

/* ---- 词级差异高亮 ---- */

interface Span {
  start: number;
  end: number;
}
type MarkRanges = Map<number, Span[]>;
interface BlockMarks {
  ours: MarkRanges;
  theirs: MarkRanges;
}
interface Segment {
  text: string;
  kind?: TokenKind;
  mark?: boolean;
}

/** 块 id -> 两侧每一行要加深的字符区间。重新划分块时清空 */
const wordMarksCache = new Map<number, BlockMarks | null>();

/**
 * 把文本切成可比较的词：英文按单词、数字按一段、汉字一字一个，标点单独成 token，
 * 换行与空白也各占一个 token，拼回去必须等于原文。
 */
function tokenizeForHighlight(text: string): string[] {
  return text.match(/\r?\n|\r|[^\S\r\n]+|[\u3400-\u9fff]|[\p{L}\p{N}_]+|[^\s]/gu) ?? [];
}

/** 两个 token 序列的 LCS：标出各自哪些 token 属于增 / 删 / 替换 */
function diffTokens(a: string[], b: string[]): [boolean[], boolean[]] {
  const changedA = new Array<boolean>(a.length).fill(false);
  const changedB = new Array<boolean>(b.length).fill(false);
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head += 1;
  let tail = 0;
  while (
    head + tail < a.length &&
    head + tail < b.length &&
    a[a.length - 1 - tail] === b[b.length - 1 - tail]
  ) {
    tail += 1;
  }
  const n = a.length - head - tail;
  const m = b.length - head - tail;
  if (n === 0 || m === 0) {
    for (let i = head; i < a.length - tail; i += 1) changedA[i] = true;
    for (let j = head; j < b.length - tail; j += 1) changedB[j] = true;
    return [changedA, changedB];
  }
  // 太大的块不做 O(n*m) 的 LCS：中间整段按改动处理，避免一次卡住渲染
  if (n > 700 || m > 700 || n * m > 300000) {
    for (let i = head; i < a.length - tail; i += 1) changedA[i] = true;
    for (let j = head; j < b.length - tail; j += 1) changedB[j] = true;
    return [changedA, changedB];
  }
  const width = m + 1;
  const dp = new Uint32Array((n + 1) * width);
  for (let i = n - 1; i >= 0; i -= 1) {
    for (let j = m - 1; j >= 0; j -= 1) {
      dp[i * width + j] =
        a[head + i] === b[head + j]
          ? dp[(i + 1) * width + j + 1] + 1
          : Math.max(dp[(i + 1) * width + j], dp[i * width + j + 1]);
    }
  }
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[head + i] === b[head + j]) {
      i += 1;
      j += 1;
    } else if (dp[(i + 1) * width + j] >= dp[i * width + j + 1]) {
      changedA[head + i] = true;
      i += 1;
    } else {
      changedB[head + j] = true;
      j += 1;
    }
  }
  while (i < n) {
    changedA[head + i] = true;
    i += 1;
  }
  while (j < m) {
    changedB[head + j] = true;
    j += 1;
  }
  return [changedA, changedB];
}

/** 把改动 token 换算成「第几行的 [start, end) 字符区间」，空白改动不算 */
function marksFromTokens(tokens: string[], changed: boolean[]): MarkRanges {
  const out: MarkRanges = new Map();
  let line = 0;
  let col = 0;
  for (let i = 0; i < tokens.length; i += 1) {
    const token = tokens[i];
    if (token === "\n" || token === "\r\n" || token === "\r") {
      line += 1;
      col = 0;
      continue;
    }
    if (changed[i] && !/^[^\S\r\n]+$/.test(token)) {
      const list = out.get(line) ?? [];
      const last = list[list.length - 1];
      if (last && last.end === col) last.end = col + token.length;
      else list.push({ start: col, end: col + token.length });
      out.set(line, list);
    }
    col += token.length;
  }
  return out;
}

function wordMarksFor(block: MergeBlock): BlockMarks | null {
  if (wordMarksCache.has(block.id)) return wordMarksCache.get(block.id) ?? null;
  let result: BlockMarks | null = null;
  if (block.kind !== "unchanged" && block.ours !== block.theirs && block.ours && block.theirs) {
    const a = tokenizeForHighlight(block.ours);
    const b = tokenizeForHighlight(block.theirs);
    if (a.length && b.length) {
      const [ca, cb] = diffTokens(a, b);
      result = { ours: marksFromTokens(a, ca), theirs: marksFromTokens(b, cb) };
    }
  }
  wordMarksCache.set(block.id, result);
  return result;
}

function splitTokens(tokens: Token[], ranges: Span[] | undefined): Segment[] {
  if (!ranges || ranges.length === 0) return tokens.map((t) => ({ text: t.text, kind: t.kind }));
  const out: Segment[] = [];
  let pos = 0;
  for (const token of tokens) {
    const start = pos;
    const end = pos + token.text.length;
    pos = end;
    let cursor = start;
    for (const range of ranges) {
      const from = Math.max(range.start, start);
      const to = Math.min(range.end, end);
      if (from >= to) continue;
      if (from > cursor) {
        out.push({ text: token.text.slice(cursor - start, from - start), kind: token.kind });
      }
      out.push({ text: token.text.slice(from - start, to - start), kind: token.kind, mark: true });
      cursor = to;
    }
    if (cursor < end) {
      out.push({ text: token.text.slice(cursor - start), kind: token.kind });
    }
  }
  return out;
}

function plainSegments(line: string): Segment[] {
  return highlightCached(line, lang.value).map((t) => ({ text: t.text, kind: t.kind }));
}

/** 某一侧（我方 / 对方）在块内第 lineIndex 行的渲染片段：语法高亮 + 词级差异基底 */
function sideSegments(
  block: MergeBlock,
  side: "ours" | "theirs",
  line: string,
  lineIndex: number,
): Segment[] {
  const tokens = highlightCached(line, lang.value);
  if (!wordHighlight.value) return tokens.map((t) => ({ text: t.text, kind: t.kind }));
  const ranges = wordMarksFor(block)?.[side].get(lineIndex);
  return splitTokens(tokens, ranges);
}

function leftSegments(block: MergeBlock, line: string, lineIndex: number): Segment[] {
  if (leftView.value === "base") return plainSegments(line);
  return sideSegments(block, "ours", line, lineIndex);
}

/** 结果栏已解决块：取到的正文等于哪一侧就用哪一侧的词标记，两边都保留则按普通文本画 */
function resultSegments(block: MergeBlock, line: string, lineIndex: number): Segment[] {
  const text = resolvedText(block) ?? "";
  if (text === block.ours) return sideSegments(block, "ours", line, lineIndex);
  if (text === block.theirs) return sideSegments(block, "theirs", line, lineIndex);
  return plainSegments(line);
}

function segClass(seg: Segment): string[] {
  const classes: string[] = [];
  if (seg.kind && seg.kind !== "plain") classes.push(`tk-${seg.kind}`);
  if (seg.mark) classes.push("wd");
  return classes;
}

/* ---- 直接编辑结果时的行号与高亮镜像 ---- */

/** textarea 里按行切开（保留末尾空行：文本以换行结尾时光标会在下一行） */
const manualLines = computed(() => manualText.value.split("\n"));
/** 行数太多时关掉高亮镜像，只保留行号与原生 textarea，避免每次输入重排几千个 span */
const manualTooLarge = computed(() => manualLines.value.length > 4000);
const manualLineNumbers = computed(() =>
  Array.from({ length: manualLines.value.length }, (_, i) => i + 1).join("\n"),
);
const manualGutterWidth = computed(() => {
  const digits = Math.max(3, String(manualLines.value.length).length);
  return `calc(${digits}ch + 16px)`;
});

const oursLines = computed(() => splitLines(mergeConflict.value?.sides.ours?.text ?? ""));
const theirsLines = computed(() => splitLines(mergeConflict.value?.sides.theirs?.text ?? ""));
const baseLines = computed(() => splitLines(mergeConflict.value?.sides.base?.text ?? ""));

/** 某一侧在这个块里占的行 */
function sideBlockLines(block: MergeBlock, side: "ours" | "theirs"): string[] {
  const lines = side === "ours" ? oursLines.value : theirsLines.value;
  const from = side === "ours" ? block.oursStart : block.theirsStart;
  const to = side === "ours" ? block.oursEnd : block.theirsEnd;
  return lines.slice(from, to);
}

/** 左侧栏当前显示的版本（我方 / 基准）在这个块里占的行与起始行号 */
function leftBlockLines(block: MergeBlock): string[] {
  if (leftView.value === "base") {
    return baseLines.value.slice(block.baseStart, block.baseEnd);
  }
  return sideBlockLines(block, "ours");
}

function leftBlockStart(block: MergeBlock): number {
  return leftView.value === "base" ? block.baseStart : block.oursStart;
}

function leftBlockEnd(block: MergeBlock): number {
  return leftView.value === "base" ? block.baseEnd : block.oursEnd;
}

const leftLineCount = computed(() =>
  leftView.value === "base" ? baseLines.value.length : oursLines.value.length,
);

/* ---- 未改动大段折叠：三栏默认把连续的 unchanged 段中间折成一条「N 行未改动」 ---- */

const collapseUnchanged = ref(prefs.collapseUnchanged);
/** 连续未改动达到这个行数才折，太短折了反而更乱（可在「折叠设置」里改） */
const foldMin = ref(prefs.foldMin);
/** 冲突块上下各保留几行未改动内容当上下文 */
const foldContext = ref(prefs.foldContext);
/** 用户点开过的折叠条（key 是这段第一个 unchanged 块的原始 id） */
const expandedFolds = ref<Set<number>>(new Set());

watch([ignoreWhitespace, wordHighlight, collapseUnchanged, syncScroll, foldMin, foldContext], savePrefs);

/** 改了折叠参数（阈值 / 上下文）后清掉“手动展开过”的记忆，按新参数重新折 */
watch([foldMin, foldContext], () => {
  expandedFolds.value = new Set();
  if ((activeBlock.value ?? 0) < 0) activeBlock.value = null;
});

// 左侧切到「基准」后行号不再对应我方，选区失效
watch(leftView, () => clearSideSelection());

function setFoldMin(value: number | null) {
  foldMin.value = clampInt(value, foldMin.value, 4, 500);
}

function setFoldContext(value: number | null) {
  foldContext.value = clampInt(value, foldContext.value, 0, 10);
}

interface DisplayBlock extends MergeBlock {
  /** 折叠条：被藏起来的行数 */
  fold?: number;
  /** 折叠条：这段未改动内容首块的原始 id，展开时用 */
  foldId?: number;
}

/** 从未改动块里切出 [from, to) 行的一段；三侧行数一致，行号同步平移 */
function sliceUnchanged(block: MergeBlock, from: number, to: number): MergeBlock {
  const text = splitLines(block.ours).slice(from, to).join("\n");
  return {
    ...block,
    ours: text,
    theirs: text,
    oursStart: block.oursStart + from,
    oursEnd: block.oursStart + to,
    theirsStart: block.theirsStart + from,
    theirsEnd: block.theirsStart + to,
    baseStart: block.baseStart + from,
    baseEnd: block.baseStart + to,
  };
}

/**
 * 三栏实际渲染的块序列：连续的 unchanged 段合计超过 FOLD_MIN 行时，
 * 头尾各留 FOLD_CONTEXT 行，中间合成一个带 `fold` 的折叠条（点开还原整段）。
 * 切出来的片段会重新分配负数 id，避免同一块被切成头尾两段后 key 重复。
 */
const displayBlocks = computed<DisplayBlock[]>(() => {
  const blocks = mergeBlocks.value;
  if (!collapseUnchanged.value) return blocks;
  const out: DisplayBlock[] = [];
  let nextSynthetic = -1;
  const takeRun = (run: MergeBlock[], from: number, count: number): MergeBlock[] => {
    const pieces: MergeBlock[] = [];
    let pos = 0;
    const end = from + count;
    for (const b of run) {
      const len = b.oursEnd - b.oursStart;
      const s = Math.max(from, pos);
      const e = Math.min(end, pos + len);
      if (e > s) {
        const piece = sliceUnchanged(b, s - pos, e - pos);
        pieces.push({ ...piece, id: nextSynthetic-- });
      }
      pos += len;
      if (pos >= end) break;
    }
    return pieces;
  };
  let i = 0;
  while (i < blocks.length) {
    const first = blocks[i];
    if (first.kind !== "unchanged") {
      out.push(first);
      i += 1;
      continue;
    }
    let j = i;
    let total = 0;
    while (j < blocks.length && blocks[j].kind === "unchanged") {
      total += Math.max(0, blocks[j].oursEnd - blocks[j].oursStart);
      j += 1;
    }
    const run = blocks.slice(i, j);
    const foldId = first.id;
    const ctx = foldContext.value;
    if (total < foldMin.value || total <= ctx * 2 + 1 || expandedFolds.value.has(foldId)) {
      out.push(...run);
      i = j;
      continue;
    }
    out.push(...takeRun(run, 0, ctx));
    const folded = total - ctx * 2;
    const offset = ctx;
    out.push({
      ...first,
      id: nextSynthetic--,
      ours: "",
      theirs: "",
      oursStart: first.oursStart + offset,
      oursEnd: first.oursStart + offset + folded,
      theirsStart: first.theirsStart + offset,
      theirsEnd: first.theirsStart + offset + folded,
      baseStart: first.baseStart + offset,
      baseEnd: first.baseStart + offset + folded,
      fold: folded,
      foldId,
    });
    out.push(...takeRun(run, total - ctx, ctx));
    i = j;
  }
  return out;
});

/* ---- 三栏块等高：同一个块在左 / 中 / 右三栏占同样的高度，纵向对齐 ---- */

/** 行高与结果栏操作条高度（与 CSS 里的固定值保持一致） */
const ROW_H = 20;
const BAR_H = 27;

/** 这个块在三栏里最多的行数（结果栏未解决的冲突块还要算上三行冲突标记） */
function blockRowCount(block: DisplayBlock): number {
  const left = leftBlockLines(block).length;
  const right = sideBlockLines(block, "theirs").length;
  let result: number;
  if (block.kind === "conflict" && pickerOpen(block)) {
    result = splitLines(block.ours).length + splitLines(block.theirs).length + 3;
  } else {
    result = splitLines(resolvedText(block) ?? "").length;
  }
  return Math.max(1, left, right, result);
}

/** 三栏共用同一个 min-height：最高的那栏 + 结果栏操作条（有的话） */
function blockStyle(block: DisplayBlock): Record<string, string> | undefined {
  if (block.fold) return undefined;
  const bar = block.kind === "unchanged" ? 0 : BAR_H;
  return { minHeight: `${bar + blockRowCount(block) * ROW_H}px` };
}

function expandFold(block: DisplayBlock) {
  if (block.foldId === undefined) return;
  const next = new Set(expandedFolds.value);
  next.add(block.foldId);
  expandedFolds.value = next;
  // 渲染列表重算后负数合成 id 会变，别让旧的选中态落到别的块上
  if ((activeBlock.value ?? 0) < 0) activeBlock.value = null;
}

function onBlockClick(block: DisplayBlock) {
  if (block.fold) {
    expandFold(block);
    return;
  }
  // 侧栏拖选结束时浏览器会把 click 派发到块的公共祖先上；别把刚选好的选区滚掉
  if (sideSelection.value) return;
  focusBlock(block.id, true);
}

function toggleCollapseUnchanged() {
  collapseUnchanged.value = !collapseUnchanged.value;
  expandedFolds.value = new Set();
  if ((activeBlock.value ?? 0) < 0) activeBlock.value = null;
}

/** 没被人改过选择的非冲突块用哪一侧 */
function defaultChoice(block: MergeBlock): BlockChoice {
  return block.kind === "theirs" ? "theirs" : "ours";
}

function joinBoth(ours: string, theirs: string): string {
  if (!ours) return theirs;
  if (!theirs) return ours;
  return ours.endsWith("\n") ? ours + theirs : `${ours}\n${theirs}`;
}

/** 这个块是否已经有决定：整块取舍或行级取舍都算（未决定的冲突块在结果栏显示冲突标记） */
function isDecided(block: MergeBlock): boolean {
  return choices.has(block.id) || partials.has(block.id);
}

/** 结果栏是否展开行级勾选框：手动打开过的，或者还没决定的冲突块 */
function pickerOpen(block: MergeBlock): boolean {
  return block.kind === "conflict" && (lineMode.has(block.id) || !isDecided(block));
}

function hasPicks(block: MergeBlock): boolean {
  return (partials.get(block.id)?.length ?? 0) > 0;
}

function pickedCount(block: MergeBlock): number {
  return (partials.get(block.id) ?? []).reduce((sum, pick) => sum + (pick.to - pick.from), 0);
}

function linePicked(block: MergeBlock, side: Side, index: number): boolean {
  const picks = partials.get(block.id);
  if (!picks) return false;
  return picks.some((p) => p.side === side && index >= p.from && index < p.to);
}

/** 草稿 / 重新读取时校验行号范围是否还落在块内 */
function picksFit(block: MergeBlock, picks: unknown): picks is LinePick[] {
  if (!Array.isArray(picks)) return false;
  const oursCount = splitLines(block.ours).length;
  const theirsCount = splitLines(block.theirs).length;
  return picks.every((p) => {
    if (!p || typeof p !== "object") return false;
    const pick = p as Partial<LinePick>;
    if (pick.side !== "ours" && pick.side !== "theirs") return false;
    const max = pick.side === "ours" ? oursCount : theirsCount;
    return (
      typeof pick.from === "number" &&
      typeof pick.to === "number" &&
      Number.isInteger(pick.from) &&
      Number.isInteger(pick.to) &&
      pick.from >= 0 &&
      pick.to > pick.from &&
      pick.to <= max
    );
  });
}

/** 整块取舍换算成行级取舍的初始状态（点「按行调整」时用） */
function picksFromChoice(block: MergeBlock, choice: BlockChoice): LinePick[] {
  const oursCount = splitLines(block.ours).length;
  const theirsCount = splitLines(block.theirs).length;
  const ours: LinePick[] = oursCount ? [{ side: "ours", from: 0, to: oursCount }] : [];
  const theirs: LinePick[] = theirsCount ? [{ side: "theirs", from: 0, to: theirsCount }] : [];
  if (choice === "ours") return ours;
  if (choice === "theirs") return theirs;
  return [...ours, ...theirs];
}

/** 合并同一侧相邻 / 重叠的行区间，固定按「先我方、后对方」排 */
function normalizePicks(picks: LinePick[]): LinePick[] {
  const out: LinePick[] = [];
  for (const side of ["ours", "theirs"] as const) {
    const ranges = picks
      .filter((p) => p.side === side && p.to > p.from)
      .map((p) => ({ ...p }))
      .sort((a, b) => a.from - b.from);
    let current: LinePick | null = null;
    for (const range of ranges) {
      if (current && range.from <= current.to) {
        current.to = Math.max(current.to, range.to);
      } else {
        if (current) out.push(current);
        current = range;
      }
    }
    if (current) out.push(current);
  }
  return out;
}

/** 按行取舍拼出某一侧被选中的行；行尾换行跟着原块走（非末行一定有换行） */
function selectedSideText(text: string, picks: LinePick[], side: Side): string {
  const lines = splitLines(text);
  if (!lines.length) return "";
  const trailing = text.endsWith("\n");
  const chosen = new Set<number>();
  for (const pick of picks) {
    if (pick.side !== side) continue;
    for (let i = Math.max(0, pick.from); i < Math.min(lines.length, pick.to); i += 1) {
      chosen.add(i);
    }
  }
  if (!chosen.size) return "";
  return [...chosen]
    .sort((a, b) => a - b)
    .map((i) => lines[i] + (i < lines.length - 1 || trailing ? "\n" : ""))
    .join("");
}

/** 这个块最终写什么。未解决的冲突块返回 null（模板画成带标记的草稿） */
function resolvedText(block: MergeBlock): string | null {
  if (block.kind === "conflict") {
    const picks = partials.get(block.id);
    if (picks) {
      const ours = selectedSideText(block.ours, picks, "ours");
      const theirs = selectedSideText(block.theirs, picks, "theirs");
      return joinBoth(ours, theirs);
    }
    const picked = choices.get(block.id);
    if (!picked) return null;
    if (picked === "ours") return block.ours;
    if (picked === "theirs") return block.theirs;
    return joinBoth(block.ours, block.theirs);
  }
  const side = choices.get(block.id) ?? defaultChoice(block);
  return side === "theirs" ? block.theirs : block.ours;
}

function ensureNewline(text: string): string {
  return text === "" || text.endsWith("\n") ? text : `${text}\n`;
}

/** 未解决冲突在结果里的写法：和 git 草稿同款标记，保存草稿后外部工具也能看懂 */
function conflictMarker(block: MergeBlock): string {
  return [
    "<<<<<<< 我方\n",
    ensureNewline(block.ours),
    "=======\n",
    ensureNewline(block.theirs),
    ">>>>>>> 对方\n",
  ].join("");
}

const resultText = computed(() =>
  mergeBlocks.value
    .map((block) => resolvedText(block) ?? conflictMarker(block))
    .join(""),
);

/** 真正写回的内容：手动编辑模式取编辑器里的文本，否则取逐块拼好的结果 */
const outputText = computed(() => (manualMode.value ? manualText.value : resultText.value));

/** 手动编辑的文本里是否还留着冲突标记行（<<<<<<< / >>>>>>> 开头） */
const hasManualMarker = computed(() => /^(?:<{7}|>{7})/m.test(manualText.value));

const changeCount = computed(
  () => mergeBlocks.value.filter((block) => block.kind !== "unchanged").length,
);
const conflictCount = computed(
  () => mergeBlocks.value.filter((block) => block.kind === "conflict").length,
);
/** 冲突块序列：用于头部计数与 n / p 在冲突块之间跳转 */
const conflictBlockList = computed(() =>
  mergeBlocks.value.filter((block) => block.kind === "conflict"),
);
const activeConflictPos = computed(() => {
  const idx = conflictBlockList.value.findIndex((block) => block.id === activeBlock.value);
  return idx < 0 ? 0 : idx + 1;
});
let lastConflictId: number | null = null;

function stepConflict(delta: number) {
  const list = conflictBlockList.value;
  if (!list.length) return;
  let idx = list.findIndex((block) => block.id === activeBlock.value);
  if (idx < 0 && lastConflictId !== null) {
    idx = list.findIndex((block) => block.id === lastConflictId);
  }
  const next =
    idx < 0 ? (delta > 0 ? 0 : list.length - 1) : (idx + delta + list.length) % list.length;
  const block = list[next];
  lastConflictId = block.id;
  focusBlock(block.id, true);
}
const unresolved = computed(() =>
  mergeBlocks.value.filter((block) => block.kind === "conflict" && !isDecided(block)),
);

const applyBlocked = computed(() =>
  manualMode.value ? hasManualMarker.value : unresolved.value.length > 0,
);
const applyDisabled = computed(
  () =>
    writes.busy ||
    applying.value ||
    mergeLoading.value ||
    !mergeBlocks.value.length ||
    applyBlocked.value,
);
const applyTip = computed(() =>
  manualMode.value
    ? "文本里还有冲突标记（<<<<<<< / >>>>>>>），去掉后才能应用"
    : `还有 ${unresolved.value.length} 处冲突未解决`,
);
/** 工具提示只在真的因为内容被拦时出现；因为忙碌/加载禁用时不弹误导性的提示 */
const showApplyTip = computed(
  () => !mergeLoading.value && mergeBlocks.value.length > 0 && applyBlocked.value,
);

/** 有没有未写回的改动（返回列表 / 离开页面 / 切换文件前要拦一下） */
const dirty = computed(() => {
  if (manualMode.value) return manualText.value !== manualBase.value;
  return mergeBlocks.value.some((block) => {
    if (block.kind === "conflict") return isDecided(block);
    const picked = choices.get(block.id);
    if (picked === undefined) return false;
    return picked !== defaultChoice(block);
  });
});

function scrollPaneToBlock(el: HTMLElement | null, id: number) {
  if (!el) return;
  const target = el.querySelector<HTMLElement>(`[data-block="${id}"]`);
  if (!target) return;
  const top = target.offsetTop;
  const bottom = top + target.offsetHeight;
  let want: number | null = null;
  if (top < el.scrollTop) want = Math.max(0, top - 8);
  else if (bottom > el.scrollTop + el.clientHeight) want = bottom - el.clientHeight + 8;
  if (want === null || want === el.scrollTop) return;
  el.scrollTop = want;
  paneSyncExpected.set(el, el.scrollTop);
}

function focusBlock(id: number, scroll = true) {
  activeBlock.value = id;
  if (!scroll) return;
  void nextTick(() => {
    scrollPaneToBlock(oursScroll.value, id);
    scrollPaneToBlock(theirsScroll.value, id);
    scrollPaneToBlock(resultScroll.value, id);
  });
}

/* ---- 三栏滚动联动：滚动任一栏时，把另外两栏对齐到同一块的顶部 ---- */

type PaneSide = "ours" | "theirs" | "result";

function paneEl(side: PaneSide): HTMLElement | null {
  if (side === "ours") return oursScroll.value;
  if (side === "theirs") return theirsScroll.value;
  return manualMode.value ? null : resultScroll.value;
}

/** 视口顶部附近（已越过的最后一块）的块 id：联动时以它为锚点。块按顺序排列，二分查找 */
function topBlockId(el: HTMLElement): number | null {
  const nodes = el.querySelectorAll<HTMLElement>("[data-block]");
  if (!nodes.length) return null;
  const rect = el.getBoundingClientRect();
  let lo = 0;
  let hi = nodes.length - 1;
  let best = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const top = nodes[mid].getBoundingClientRect().top - rect.top;
    if (top <= 6) {
      best = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  const node = nodes[best < 0 ? 0 : best];
  return Number(node.dataset.block);
}

/** 自己设置 scrollTop 引起的 scroll 事件不要反过来再联动一次 */
const paneSyncExpected = new WeakMap<HTMLElement, number>();

function onPaneScroll(side: PaneSide) {
  // 滚动后选区的位置对不上了，直接取消（浮动操作条是按视口坐标定位的）
  if (sideSelection.value || dragSelect.value) clearSideSelection();
  if (!syncScroll.value || mergeLoading.value) return;
  const source = paneEl(side);
  if (!source) return;
  const expected = paneSyncExpected.get(source);
  if (expected !== undefined && Math.abs(source.scrollTop - expected) <= 2) return;
  const id = topBlockId(source);
  if (id === null) return;
  const anchor = source.querySelector<HTMLElement>(`[data-block="${id}"]`);
  if (!anchor) return;
  const srcRect = source.getBoundingClientRect();
  // 锚点块顶相对视口顶部的位置（滚过去了就是负数），目标栏保持同样的偏移
  const offset = anchor.getBoundingClientRect().top - srcRect.top;
  for (const target of [oursScroll.value, theirsScroll.value, paneEl("result")]) {
    if (!target || target === source) continue;
    const node = target.querySelector<HTMLElement>(`[data-block="${id}"]`);
    if (!node) continue;
    const targetRect = target.getBoundingClientRect();
    const nodeTop = node.getBoundingClientRect().top - targetRect.top + target.scrollTop;
    const want = Math.max(0, nodeTop - offset);
    if (Math.abs(target.scrollTop - want) > 1) {
      target.scrollTop = want;
      paneSyncExpected.set(target, target.scrollTop);
    }
  }
}

async function loadBlocks(path: string, opts: { restoreDraft?: boolean } = {}) {
  const id = repoId.value;
  if (id === null) return;
  const restoreDraft = opts.restoreDraft !== false;
  const mine = ++mergeSeq;
  mergeLoading.value = true;
  mergeError.value = null;
  choices.clear();
  partials.clear();
  lineMode.clear();
  clearSideSelection();
  draftSaved.value = false;
  resetManual();
  leftView.value = "ours";
  activeBlock.value = null;
  lastConflictId = null;
  expandedFolds.value = new Set();
  wordMarksCache.clear();
  try {
    const [got, hash] = await Promise.all([
      conflictBlocks(id, path, ignoreWhitespace.value),
      // 哈希读失败不该挡住合并工具：基线没拿到就退化成不检测外部改动
      conflictWorktreeHash(id, path).catch(() => undefined),
    ]);
    if (mine !== mergeSeq) return;
    worktreeBaseline = hash ?? null;
    worktreeBaselineSet = hash !== undefined;
    externalChanged.value = false;
    mergeBlocks.value = got;
    const saved = restoreDraft ? loadSavedDraft(id, path) : null;
    if (saved) {
      if (
        saved.ignoreWhitespace === ignoreWhitespace.value &&
        saved.signature === blocksSignature(got)
      ) {
        for (const [blockId, choice] of saved.choices) {
          if (got.some((b) => b.id === blockId)) choices.set(blockId, choice);
        }
        if (saved.partials) {
          for (const [blockId, picks] of saved.partials) {
            const block = got.find((b) => b.id === blockId);
            if (block && block.kind === "conflict" && picksFit(block, picks)) {
              partials.set(blockId, normalizePicks(picks));
              choices.delete(blockId);
            }
          }
        }
        if (saved.lineMode) {
          for (const blockId of saved.lineMode) {
            const block = got.find((b) => b.id === blockId);
            if (block && block.kind === "conflict") lineMode.add(blockId);
          }
        }
        if (saved.manualMode) {
          manualMode.value = true;
          manualText.value = saved.manualText;
          manualBase.value = saved.manualBase;
        }
        draftSaved.value = true;
      } else {
        clearSavedDraft(id, path);
      }
    }
    const first = got.find((block) => block.kind === "conflict") ?? got[0];
    if (first && !manualMode.value) focusBlock(first.id, true);
  } catch (err) {
    if (mine === mergeSeq) mergeError.value = wrapError(err);
  } finally {
    if (mine === mergeSeq) mergeLoading.value = false;
  }
}

async function openMerge(c: Conflict) {
  if (!c.threeWay || repoId.value === null) return;
  mode.value = "merge";
  mergePath.value = c.path;
  mergeBlocks.value = [];
  selectedPath.value = c.path;
  await loadBlocks(c.path);
}

/** 同一个块在重读前后的身份：两侧正文与行号都一致才算同一个块 */
function blockKey(block: MergeBlock): string {
  return `${block.kind}:${block.oursStart}-${block.oursEnd}:${block.theirsStart}-${block.theirsEnd}:${hashText(block.ours)}:${hashText(block.theirs)}`;
}

/** 从磁盘重新读取三个版本并重新划分块；仍能对上的块保留原来的取舍 */
async function reloadBlocksFromDisk() {
  if (!mergePath.value || mergeLoading.value || writes.busy) return;
  if (dirty.value && !draftSaved.value) {
    dialog.warning({
      title: "重新读取？",
      content:
        "会按索引里的三个版本重新划分块；当前面板里的取舍（含行级取舍）能对上的保留，对不上的会丢掉。",
      positiveText: "重新读取",
      negativeText: "取消",
      onPositiveClick: () => {
        void doReloadBlocks();
      },
    });
    return;
  }
  await doReloadBlocks();
}

async function doReloadBlocks() {
  const path = mergePath.value;
  if (!path || mergeLoading.value || writes.busy) return;
  const kept = new Map<string, BlockChoice>();
  const keptPartials = new Map<string, LinePick[]>();
  const keptLineMode = new Set<string>();
  for (const block of mergeBlocks.value) {
    const picked = choices.get(block.id);
    if (picked !== undefined) kept.set(blockKey(block), picked);
    const picks = partials.get(block.id);
    if (picks?.length) keptPartials.set(blockKey(block), picks.map((p) => ({ ...p })));
    if (lineMode.has(block.id)) keptLineMode.add(blockKey(block));
  }
  const wasManual = manualMode.value;
  const manualTextBefore = manualText.value;
  const manualBaseBefore = manualBase.value;
  await loadBlocks(path, { restoreDraft: false });
  if (mergePath.value !== path || mergeError.value) return;
  if (kept.size || keptPartials.size || keptLineMode.size) {
    for (const block of mergeBlocks.value) {
      const key = blockKey(block);
      const picks = keptPartials.get(key);
      if (picks && block.kind === "conflict" && picksFit(block, picks)) {
        partials.set(block.id, picks);
        choices.delete(block.id);
      } else {
        const picked = kept.get(key);
        if (picked !== undefined) choices.set(block.id, picked);
      }
      if (keptLineMode.has(key)) lineMode.add(block.id);
    }
  }
  if (wasManual) {
    manualMode.value = true;
    manualText.value = manualTextBefore;
    manualBase.value = manualBaseBefore;
  }
}

/** 把工作区当前内容载入结果编辑器（外部改过文件后，不丢外部改动的走法） */
async function loadExternalContent(): Promise<boolean> {
  const path = mergePath.value;
  const id = repoId.value;
  if (!path || id === null) return false;
  try {
    const [text, hash] = await Promise.all([
      conflictWorktreeContent(id, path),
      conflictWorktreeHash(id, path),
    ]);
    if (mergePath.value !== path) return false;
    if (text === null) {
      message.warning("外部文件不存在，或者不是可编辑的 UTF-8 文本，无法载入");
      return false;
    }
    manualBase.value = resultText.value;
    manualText.value = text;
    manualMode.value = true;
    draftSaved.value = false;
    worktreeBaseline = hash;
    worktreeBaselineSet = true;
    externalChanged.value = false;
    message.info("已把外部内容载入结果编辑器，确认后点「应用」写回");
    return true;
  } catch (err) {
    mergeError.value = wrapError(err);
    return false;
  }
}

/** 写回成功后把基线更新成刚写下去的内容（避免自己写的不算外部改动） */
async function syncWorktreeBaseline() {
  const path = mergePath.value;
  const id = repoId.value;
  if (!path || id === null) return;
  try {
    worktreeBaseline = await conflictWorktreeHash(id, path);
    worktreeBaselineSet = true;
    externalChanged.value = false;
  } catch {
    /* 读不到就等下一次写回前再查 */
  }
}

/**
 * 写回前确认工作区文件没被外部改过。返回 true 才继续写。
 * 变了就弹框：仍然覆盖 / 读取外部内容 / 取消。
 */
async function confirmWorktreeUnchanged(actionLabel: string): Promise<boolean> {
  const path = mergePath.value;
  const id = repoId.value;
  if (!path || id === null || !worktreeBaselineSet) return true;
  let current: string | null;
  try {
    current = await conflictWorktreeHash(id, path);
  } catch (err) {
    mergeError.value = wrapError(err);
    return false;
  }
  if (mergePath.value !== path) return false;
  if (current === worktreeBaseline) {
    externalChanged.value = false;
    return true;
  }
  externalChanged.value = true;
  const decision = await new Promise<"overwrite" | "external" | "cancel">((resolve) => {
    let answered = false;
    const answer = (value: "overwrite" | "external" | "cancel") => {
      if (answered) return;
      answered = true;
      resolve(value);
    };
    dialog.warning({
      title: "文件已在外部被修改",
      content: `面板打开之后，工作区里的这个文件被外部改过（或删除了）。直接${actionLabel}会用面板里的内容覆盖外部改动。`,
      positiveText: "仍然覆盖",
      negativeText: "读取外部内容",
      onPositiveClick: () => answer("overwrite"),
      onNegativeClick: () => answer("external"),
      onClose: () => answer("cancel"),
    });
  });
  if (decision === "overwrite") return true;
  if (decision === "external") await loadExternalContent();
  return false;
}

/** 窗口重新获得焦点时静默查一次：文件变过就亮出提示条（不打断正在做的事） */
async function checkWorktreeOnFocus() {
  if (mode.value !== "merge" || mergeLoading.value || applying.value) return;
  if (document.hidden || !worktreeBaselineSet) return;
  const path = mergePath.value;
  const id = repoId.value;
  if (!path || id === null) return;
  try {
    const current = await conflictWorktreeHash(id, path);
    if (mergePath.value !== path || mergeLoading.value) return;
    externalChanged.value = current !== worktreeBaseline;
  } catch {
    /* 读不到就等写回前再查 */
  }
}

function clearMergeState() {
  mergeSeq += 1;
  mergeBlocks.value = [];
  mergePath.value = null;
  mergeError.value = null;
  mergeLoading.value = false;
  choices.clear();
  partials.clear();
  lineMode.clear();
  clearSideSelection();
  draftSaved.value = false;
  resetManual();
  wordMarksCache.clear();
  activeBlock.value = null;
  lastConflictId = null;
  expandedFolds.value = new Set();
  worktreeBaseline = null;
  worktreeBaselineSet = false;
  externalChanged.value = false;
}

function leaveMerge() {
  clearMergeState();
  mode.value = "list";
}

function confirmDiscard(onGiveUp: () => void) {
  dialog.warning({
    title: "放弃这次合并？",
    content: "面板里的取舍还没有写回，离开后会丢失。",
    positiveText: "放弃并离开",
    negativeText: "继续合并",
    onPositiveClick: () => {
      onGiveUp();
    },
  });
}

function backToList() {
  if (!dirty.value || draftSaved.value) {
    leaveMerge();
    return;
  }
  confirmDiscard(leaveMerge);
}

// 从侧栏 / 顶栏离开时也要拦一下：逐块取舍做了一半被一次误点带走太亏
onBeforeRouteLeave(() => {
  if (mode.value !== "merge" || !dirty.value || draftSaved.value) return true;
  return new Promise<boolean>((resolve) => {
    let answered = false;
    const answer = (value: boolean) => {
      if (answered) return;
      answered = true;
      resolve(value);
    };
    dialog.warning({
      title: "放弃这次合并？",
      content: "面板里的取舍还没有写回，离开这个页面后会丢失。",
      positiveText: "放弃并离开",
      negativeText: "继续合并",
      onPositiveClick: () => answer(true),
      onNegativeClick: () => answer(false),
      onClose: () => answer(false),
    });
  });
});

function setConflict(block: MergeBlock, choice: BlockChoice) {
  draftSaved.value = false;
  choices.set(block.id, choice);
  partials.delete(block.id);
  lineMode.delete(block.id);
  clearSideSelection();
  focusBlock(block.id, true);
}

/** 从整块取舍切到按行勾选：以当前取舍为初始勾选，展开两侧行 */
function startLinePick(block: MergeBlock) {
  if (block.kind !== "conflict") return;
  if (!partials.has(block.id)) {
    const choice = choices.get(block.id);
    const seeded = choice ? picksFromChoice(block, choice) : [];
    choices.delete(block.id);
    if (seeded.length) partials.set(block.id, seeded);
  }
  lineMode.add(block.id);
  focusBlock(block.id, true);
}

/** 收起行级勾选框，结果栏改为显示拼好的结果（勾选保留） */
function finishLinePick(block: MergeBlock) {
  if (!hasPicks(block)) return;
  lineMode.delete(block.id);
}

/** 勾选 / 取消勾选某一行：整块选择会转成部分取舍，全部取消则回到未解决 */
function toggleLine(block: MergeBlock, side: Side, index: number) {
  if (block.kind !== "conflict") return;
  const lines = splitLines(side === "ours" ? block.ours : block.theirs);
  if (index < 0 || index >= lines.length) return;
  const choice = choices.get(block.id);
  const current = partials.get(block.id) ?? (choice ? picksFromChoice(block, choice) : []);
  const next: LinePick[] = [];
  let removed = false;
  for (const pick of current) {
    if (pick.side !== side || index < pick.from || index >= pick.to) {
      next.push({ ...pick });
      continue;
    }
    removed = true;
    if (index > pick.from) next.push({ side, from: pick.from, to: index });
    if (index + 1 < pick.to) next.push({ side, from: index + 1, to: pick.to });
  }
  if (!removed) next.push({ side, from: index, to: index + 1 });
  const normalized = normalizePicks(next);
  draftSaved.value = false;
  choices.delete(block.id);
  if (!normalized.length) {
    partials.delete(block.id);
    lineMode.add(block.id);
    return;
  }
  partials.set(block.id, normalized);
  lineMode.add(block.id);
}

/* ---- 侧栏行选区：在左右栏的冲突块里拖选 / Shift 点选若干行，加入结果 ---- */

function rangeBounds(range: { anchor: number; head: number }): [number, number] {
  return range.anchor <= range.head ? [range.anchor, range.head] : [range.head, range.anchor];
}

function clearSideSelection() {
  sideSelection.value = null;
  dragSelect.value = null;
}

function lineSelectable(block: DisplayBlock, side: Side): boolean {
  if (
    block.kind !== "conflict" ||
    block.fold ||
    manualMode.value ||
    mergeLoading.value ||
    applying.value
  ) {
    return false;
  }
  // 左侧切到「基准」时行号是基准版本的，不能映射成我方的行
  if (side === "ours" && leftView.value !== "ours") return false;
  return true;
}

function isSideSelected(block: MergeBlock, side: Side, index: number): boolean {
  const range = dragSelect.value ?? sideSelection.value;
  if (!range || range.blockId !== block.id || range.side !== side) return false;
  const [from, to] = rangeBounds(range);
  return index >= from && index <= to;
}

function onLineMouseDown(block: MergeBlock, side: Side, index: number, event: MouseEvent) {
  if (event.button !== 0 || !lineSelectable(block, side)) return;
  const lines = side === "ours" ? splitLines(block.ours) : splitLines(block.theirs);
  if (index < 0 || index >= lines.length) return;
  event.preventDefault();
  focusBlock(block.id, false);
  if (event.shiftKey) {
    dragSelect.value = null;
    const current = sideSelection.value;
    if (current && current.blockId === block.id && current.side === side) {
      sideSelection.value = { ...current, head: index, x: event.clientX, y: event.clientY };
    } else {
      sideSelection.value = {
        blockId: block.id,
        side,
        anchor: index,
        head: index,
        x: event.clientX,
        y: event.clientY,
      };
    }
    return;
  }
  sideSelection.value = null;
  dragSelect.value = { blockId: block.id, side, anchor: index, head: index };
}

function onLineMouseEnter(block: MergeBlock, side: Side, index: number) {
  const drag = dragSelect.value;
  if (!drag || drag.blockId !== block.id || drag.side !== side) return;
  const lines = side === "ours" ? splitLines(block.ours) : splitLines(block.theirs);
  if (index < 0 || index >= lines.length) return;
  if (drag.head !== index) drag.head = index;
}

function onLineClick(block: MergeBlock, side: Side, event: MouseEvent) {
  if (!lineSelectable(block, side)) return;
  // 可选行的点击不冒泡给块：块的点击会把三栏滚到块顶，可能把刚拖好的选区滚掉
  event.stopPropagation();
  focusBlock(block.id, false);
}

function onWindowMouseUp(event: MouseEvent) {
  const drag = dragSelect.value;
  if (!drag) return;
  dragSelect.value = null;
  // 没拖到别的行就是普通点击，不生成选区
  if (drag.anchor === drag.head) return;
  sideSelection.value = { ...drag, x: event.clientX, y: event.clientY };
}

function onWindowMouseDown(event: MouseEvent) {
  if (!sideSelection.value) return;
  const target = event.target;
  if (target instanceof Element && target.closest(".sel-chip, .ln.selectable")) return;
  clearSideSelection();
}

const selCount = computed(() => {
  const sel = sideSelection.value;
  if (!sel) return 0;
  const [from, to] = rangeBounds(sel);
  return to - from + 1;
});

const selChipStyle = computed<Record<string, string> | undefined>(() => {
  const sel = sideSelection.value;
  if (!sel) return undefined;
  const x = Math.min(Math.max(8, sel.x + 10), Math.max(8, window.innerWidth - 190));
  const y = Math.min(Math.max(8, sel.y + 14), Math.max(8, window.innerHeight - 44));
  return { left: `${x}px`, top: `${y}px` };
});

/** 把侧栏选区并入该块的行级取舍（已有整块选择时先展开成行级） */
function applySideSelection() {
  const sel = sideSelection.value;
  if (!sel || writes.busy || applying.value) return;
  const block = mergeBlocks.value.find((b) => b.id === sel.blockId);
  if (!block || block.kind !== "conflict") {
    clearSideSelection();
    return;
  }
  const count = splitLines(sel.side === "ours" ? block.ours : block.theirs).length;
  const [from, to] = rangeBounds(sel);
  const lo = Math.max(0, from);
  const hi = Math.min(count - 1, to);
  if (hi < lo) {
    clearSideSelection();
    return;
  }
  const choice = choices.get(block.id);
  const current = partials.get(block.id) ?? (choice ? picksFromChoice(block, choice) : []);
  const next = normalizePicks([
    ...current.map((p) => ({ ...p })),
    { side: sel.side, from: lo, to: hi + 1 },
  ]);
  clearSideSelection();
  if (!next.length) return;
  draftSaved.value = false;
  choices.delete(block.id);
  partials.set(block.id, next);
  focusBlock(block.id, false);
}

function setNonConflict(block: MergeBlock, side: "ours" | "theirs") {
  draftSaved.value = false;
  choices.set(block.id, side);
  clearSideSelection();
}

/** 应用两侧全部非冲突更改：清掉逐块的手动选择，回到各自默认侧 */
function applyAllNonConflict() {
  draftSaved.value = false;
  for (const block of mergeBlocks.value) {
    if (block.kind === "conflict" || block.kind === "unchanged") continue;
    choices.delete(block.id);
  }
}

/**
 * 只应用这一侧的非冲突更改：非冲突块一律取这一侧。
 * 另一侧独有的改动取这一侧时就是基准内容，等于没应用，符合「只应用某侧」的语义。
 */
function applySideNonConflict(side: "ours" | "theirs") {
  draftSaved.value = false;
  for (const block of mergeBlocks.value) {
    if (block.kind === "conflict" || block.kind === "unchanged") continue;
    choices.set(block.id, side);
  }
}

/** 批量操作：把所有冲突块一次选成同一侧，或清空逐块取舍 */
const batchOptions = computed<DropdownOption[]>(() => [
  { label: "全部冲突采用我方", key: "all-ours", disabled: conflictCount.value === 0 },
  { label: "全部冲突采用对方", key: "all-theirs", disabled: conflictCount.value === 0 },
  { type: "divider" as const, key: "divider" },
  { label: "清除全部逐块取舍", key: "clear", disabled: choices.size === 0 },
]);

function onBatchSelect(key: string | number) {
  const action = String(key);
  if (action === "all-ours" || action === "all-theirs") {
    const side: BlockChoice = action === "all-ours" ? "ours" : "theirs";
    draftSaved.value = false;
    for (const block of mergeBlocks.value) {
      if (block.kind !== "conflict") continue;
      choices.set(block.id, side);
      partials.delete(block.id);
      lineMode.delete(block.id);
    }
    return;
  }
  if (action === "clear") {
    draftSaved.value = false;
    choices.clear();
    partials.clear();
    lineMode.clear();
  }
}

/** 切换忽略空白：重新划分差异块会清空当前取舍，先确认再重算 */
function toggleIgnoreWhitespace() {
  if (mergeLoading.value || writes.busy || manualMode.value) return;
  const next = !ignoreWhitespace.value;
  const apply = () => {
    ignoreWhitespace.value = next;
    const path = mergePath.value;
    if (path) void loadBlocks(path, { restoreDraft: false });
  };
  if (!dirty.value) {
    apply();
    return;
  }
  dialog.warning({
    title: next ? "忽略空白差异？" : "恢复区分空白？",
    content:
      "会按新的比较方式重新划分差异块，当前面板里的逐块取舍与行级取舍会清空（已经保存到工作区的草稿不受影响）。",
    positiveText: "切换并重算",
    negativeText: "取消",
    onPositiveClick: () => {
      apply();
    },
  });
}

function resetManual() {
  manualMode.value = false;
  manualText.value = "";
  manualBase.value = "";
  composing.value = false;
  manualScroll.top = 0;
  manualScroll.left = 0;
}

/** 进入手动编辑结果：以当前逐块拼出的文本为起点，切换回来时仍可保留块选择 */
function enterManual() {
  clearSideSelection();
  manualBase.value = resultText.value;
  manualText.value = resultText.value;
  manualScroll.top = 0;
  manualScroll.left = 0;
  manualMode.value = true;
  void nextTick(() => {
    manualArea.value?.focus();
  });
}

function exitManual() {
  if (!manualMode.value) return;
  if (manualText.value === manualBase.value) {
    manualMode.value = false;
    return;
  }
  dialog.warning({
    title: "放弃手动编辑？",
    content: "编辑器里改动的文本会丢掉，回到逐块取舍（之前的块选择还在）。",
    positiveText: "放弃并切回",
    negativeText: "继续编辑",
    onPositiveClick: () => {
      manualMode.value = false;
    },
  });
}

function onManualInput() {
  draftSaved.value = false;
}

/** 手动编辑改乱了：一键换回当前逐块取舍拼出来的结果 */
function resetManualToResult() {
  if (!manualMode.value) return;
  if (manualText.value === resultText.value) return;
  dialog.warning({
    title: "重置为逐块取舍的结果？",
    content: "编辑器里手动改过的文本会换成当前逐块取舍拼出来的结果。",
    positiveText: "重置",
    negativeText: "取消",
    onPositiveClick: () => {
      manualText.value = resultText.value;
      manualBase.value = resultText.value;
      draftSaved.value = false;
    },
  });
}

/** textarea 滚动时同步行号栏与高亮镜像（both 都是绝对定位的镜像层） */
function onManualScroll(event: Event) {
  const el = event.target as HTMLTextAreaElement;
  manualScroll.top = el.scrollTop;
  manualScroll.left = el.scrollLeft;
}

/** 解决 / 标记完一个文件之后的统一流转：全解完回清单，否则跳到下一个冲突文件 */
async function advanceAfterResolved(
  path: string,
  done: ResolvedConflict,
  order: string[],
  finishedTip?: string,
) {
  const index = order.indexOf(path);
  const rest = done.conflicts;
  if (rest.length === 0) {
    leaveMerge();
    message.success(finishedTip ?? "全部冲突已解决，可以「接受并完成」");
    return;
  }
  // 先按解决前的顺序往后找，再回绕；优先还能继续用合并工具处理的文件
  const rotate = (items: string[]) =>
    index >= 0 ? [...items.slice(index + 1), ...items.slice(0, index)] : items;
  const candidates = rotate(order)
    .map((item) => rest.find((c) => c.path === item))
    .filter((c): c is Conflict => c !== undefined);
  // 新增的冲突条目（没在旧顺序里出现过）兜底按 rest 顺序补上
  for (const c of rest) {
    if (!candidates.some((item) => item.path === c.path)) candidates.push(c);
  }
  const next = candidates.find((c) => c.threeWay) ?? candidates[0] ?? rest[0];
  selectedPath.value = next.path;
  if (mode.value === "merge" && next.threeWay) {
    await openMerge(next);
  } else {
    if (mode.value === "merge") leaveMerge();
    message.info(`下一个冲突文件「${next.path}」只能整份选一边`);
  }
}

async function applyMerge() {
  const path = mergePath.value;
  const id = repoId.value;
  if (!path || applyBlocked.value || applying.value || writes.busy) return;
  if (!(await confirmWorktreeUnchanged("应用"))) return;
  // 等弹框期间状态可能变了（连点、切换文件、另一个写操作开始了）
  if (mergePath.value !== path || applying.value || writes.busy || applyBlocked.value) return;
  const order = conflicts.value.map((c) => c.path);
  applying.value = true;
  mergeError.value = null;
  const appliedText = outputText.value;
  const how = manualMode.value ? "manual" : "merge";
  // 解决前的工作区草稿（带冲突标记）也留一份，事后想对照或找回时用
  const before = id !== null ? await conflictWorktreeContent(id, path).catch(() => null) : null;
  try {
    const done = await writes.resolveConflict(path, { how: "text", text: appliedText });
    if (!done) {
      mergeError.value = writes.error;
      return;
    }
    recordResolved(how, path, appliedText, before);
    if (id !== null) clearSavedDraft(id, path);
    await advanceAfterResolved(path, done, order);
  } finally {
    applying.value = false;
  }
}

async function saveDraft() {
  const path = mergePath.value;
  const id = repoId.value;
  // Ctrl+S 不经过按钮的 disabled，这里要跟按钮同样的拦截条件——否则加载中 / 空块会把空文本写回工作区
  if (
    !path ||
    id === null ||
    writes.busy ||
    applying.value ||
    mergeLoading.value ||
    !mergeBlocks.value.length
  ) {
    return;
  }
  if (!(await confirmWorktreeUnchanged("保存草稿"))) return;
  if (mergePath.value !== path || id !== repoId.value) return;
  if (writes.busy || applying.value || mergeLoading.value || !mergeBlocks.value.length) return;
  const ok = await writes.saveConflictDraft(path, outputText.value);
  if (ok) {
    draftSaved.value = true;
    storeSavedDraft(id, path, {
      signature: blocksSignature(mergeBlocks.value),
      ignoreWhitespace: ignoreWhitespace.value,
      choices: [...choices.entries()],
      partials: [...partials.entries()].map(([blockId, picks]) => [
        blockId,
        picks.map((p) => ({ ...p })),
      ]),
      lineMode: [...lineMode],
      manualMode: manualMode.value,
      manualText: manualText.value,
      manualBase: manualBase.value,
    });
    // 等基线同步完再返回：否则紧接着点「应用」会拿旧基线比对，误报"外部修改"
    if (mergePath.value === path) await syncWorktreeBaseline();
    message.success("草稿已写入工作区（尚未标记为已解决）");
  } else mergeError.value = writes.error;
}

/** 用外部编辑器打开当前冲突文件的草稿 */
async function openExternal() {
  const path = mergePath.value;
  if (!path) return;
  await openInEditor(path);
}

/** 外部编辑器里手工解决完之后只做 git add，不再写回正文 */
async function markResolved() {
  const path = mergePath.value;
  const id = repoId.value;
  if (!path || writes.busy) return;
  dialog.warning({
    title: "标记为已解决？",
    content:
      "会对当前工作区文件执行 git add，不改写正文。请确认冲突标记已经处理完（外部编辑器里保存后再点）。",
    positiveText: "标记已解决",
    negativeText: "取消",
    onPositiveClick: async () => {
      applying.value = true;
      mergeError.value = null;
      const order = conflicts.value.map((c) => c.path);
      // 外部编辑器改完的正文就是这次的解决结果，git add 前先读出来留一份历史
      const written = id !== null ? await conflictWorktreeContent(id, path).catch(() => null) : null;
      try {
        const done = await writes.markResolvedConflict(path);
        if (!done) {
          mergeError.value = writes.error;
          return;
        }
        if (written !== null) recordResolved("mark", path, written, null);
        if (id !== null) clearSavedDraft(id, path);
        await advanceAfterResolved(path, done, order, "已标记为已解决");
      } finally {
        applying.value = false;
      }
    },
  });
}

/** 重读冲突清单（仅刷新仓库状态不会重拉 ls-files -u） */
async function reload() {
  await Promise.all([repos.refreshAll(), writes.loadConflicts()]);
  const id = repoId.value;
  if (id !== null) pruneSavedDrafts(id, conflicts.value.map((c) => c.path));
}

function resetResolve() {
  const path = mergePath.value;
  const id = repoId.value;
  if (!path || writes.busy) return;
  dialog.warning({
    title: "还原冲突解决？",
    content: "会丢掉当前面板里的取舍，并按 Git 记录的冲突状态重写工作区文件。",
    positiveText: "还原",
    negativeText: "取消",
    onPositiveClick: async () => {
      const done = await writes.resetConflict(path);
      if (!done) {
        mergeError.value = writes.error;
        return;
      }
      if (id !== null) clearSavedDraft(id, path);
      await loadBlocks(path, { restoreDraft: false });
    },
  });
}

const mergeableCount = computed(() => conflicts.value.filter((c) => c.threeWay).length);

/** 在当前仓库里按顺序切到下一个 / 上一个可以用合并工具处理的冲突文件 */
async function switchMergeFile(delta: number) {
  const files = conflicts.value.filter((c) => c.threeWay);
  if (files.length < 2) return;
  const idx = files.findIndex((c) => c.path === mergePath.value);
  const next = files[(idx + delta + files.length) % files.length];
  if (!next || next.path === mergePath.value) return;
  if (dirty.value && !draftSaved.value) {
    dialog.warning({
      title: "切换冲突文件？",
      content: "当前文件里的取舍还没有写回，切换后会丢失。",
      positiveText: "切换",
      negativeText: "取消",
      onPositiveClick: () => {
        void openMerge(next);
      },
    });
    return;
  }
  await openMerge(next);
}

function isTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
}

/** 数字键对当前选中的块生效：1 用我方 / 2 用对方 / 3 两边都保留（仅冲突块） */
function applyKeyToBlock(key: string): boolean {
  if (manualMode.value) return false;
  const block = mergeBlocks.value.find((b) => b.id === activeBlock.value);
  if (!block) return false;
  if (key === "1") {
    if (block.kind === "conflict") setConflict(block, "ours");
    else if (block.kind !== "unchanged") setNonConflict(block, "ours");
    return true;
  }
  if (key === "2") {
    if (block.kind === "conflict") setConflict(block, "theirs");
    else if (block.kind !== "unchanged") setNonConflict(block, "theirs");
    return true;
  }
  if (key === "3" && block.kind === "conflict") {
    setConflict(block, "both");
    return true;
  }
  return false;
}

function onMergeKey(event: KeyboardEvent) {
  if (mode.value !== "merge") return;
  // 带 Ctrl / Cmd 的快捷键：保存草稿、应用。焦点在输入框里也生效
  if (event.ctrlKey || event.metaKey) {
    const lower = event.key.toLowerCase();
    if (lower === "s") {
      event.preventDefault();
      void saveDraft();
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (!applyDisabled.value) void applyMerge();
    }
    return;
  }
  if (event.altKey) return;
  if (isTypingTarget(event.target)) return;
  // 加载中旧块已经不可见，快捷键会操作到过期状态；先不响应（除了上面的保存/应用）
  if (mergeLoading.value) return;
  if (event.key === "Escape") {
    // 对话框开着时让对话框自己处理 Esc，别同时触发返回列表
    if (document.querySelector(".n-dialog")) return;
    event.preventDefault();
    // 有侧栏选区时先取消选区，再按一次才返回列表
    if (sideSelection.value || dragSelect.value) {
      clearSideSelection();
      return;
    }
    if (!mergeLoading.value && !applying.value) backToList();
    return;
  }
  if (applyKeyToBlock(event.key)) {
    event.preventDefault();
    return;
  }
  const key = event.key.toLowerCase();
  if (key === "n" || key === "p") {
    event.preventDefault();
    stepConflict(key === "n" ? 1 : -1);
    return;
  }
  if (event.key === "[" || event.key === "]") {
    event.preventDefault();
    void switchMergeFile(event.key === "]" ? 1 : -1);
  }
}

async function acceptFinish() {
  if (writes.hasConflicts || writes.busy) return;
  const done = await writes.continueOperation(null);
  if (!done) return;
  if (done.finished) {
    message.success("冲突已解决，操作已收尾");
    void router.replace({ name: "history" });
  } else {
    message.info("下一个提交仍停在中断态，继续处理剩余冲突");
    leaveMerge();
  }
}

function abortOperation() {
  if (writes.busy) return;
  dialog.warning({
    title: "放弃这次操作？",
    content: "会回到操作开始前的状态，已经解决的冲突改动也会一起丢掉。",
    positiveText: "一键退回",
    negativeText: "取消",
    onPositiveClick: async () => {
      leaveMerge();
      await writes.abort();
    },
  });
}

// ---------------------------------------------------------------- 状态联动

// 冲突列表变了：选中的行失效就落到第一条
watch(
  conflicts,
  (list) => {
    if (list.length === 0) {
      selectedPath.value = null;
      listFilter.value = "";
      return;
    }
    if (!selectedPath.value || !list.some((c) => c.path === selectedPath.value)) {
      selectedPath.value = list[0].path;
    }
  },
  { immediate: true },
);

// 切仓库：清掉这个仓库的合并态与选中行
watch(
  () => repos.currentId,
  () => {
    if (mode.value === "merge") leaveMerge();
    selectedPath.value = null;
  },
);

// 不在中断态了（已收尾或被退回）就离开这个上下文页；等仓库状态真的读到了再判断
watch(
  () => [repos.repoState, conflicts.value.length] as const,
  () => {
    const state = repos.repoState;
    if (!state) return;
    if (state.interrupt === "none" && conflicts.value.length === 0 && mode.value === "list") {
      void router.replace({ name: "history" });
    }
  },
  { immediate: true },
);

/** 关窗口 / 刷新前的最后一道拦截：尽力而为，Tauri 桌面端窗口关闭未必会弹 */
function onBeforeUnload(event: BeforeUnloadEvent) {
  if (mode.value === "merge" && dirty.value && !draftSaved.value) {
    event.preventDefault();
    event.returnValue = "";
  }
}

onMounted(() => {
  window.addEventListener("keydown", onMergeKey);
  window.addEventListener("focus", checkWorktreeOnFocus);
  window.addEventListener("beforeunload", onBeforeUnload);
  window.addEventListener("mouseup", onWindowMouseUp);
  window.addEventListener("mousedown", onWindowMouseDown);
  document.addEventListener("visibilitychange", checkWorktreeOnFocus);
});

onBeforeUnmount(() => {
  mergeSeq += 1;
  window.removeEventListener("keydown", onMergeKey);
  window.removeEventListener("focus", checkWorktreeOnFocus);
  window.removeEventListener("beforeunload", onBeforeUnload);
  window.removeEventListener("mouseup", onWindowMouseUp);
  window.removeEventListener("mousedown", onWindowMouseDown);
  document.removeEventListener("visibilitychange", checkWorktreeOnFocus);
});
</script>

<template>
  <div class="conflict-page">
    <!-- ============ 清单态 ============ -->
    <template v-if="mode === 'list'">
      <header class="page-head">
        <div class="head-left">
          <span class="title">合并冲突</span>
          <n-tag v-if="repos.interrupted" size="small" :bordered="false" type="warning">
            {{ interruptLabel }}
          </n-tag>
          <span v-if="conflicts.length" class="muted">剩余 {{ conflicts.length }} 个文件</span>
        </div>
        <div class="head-actions">
          <n-popover trigger="click" placement="bottom-end" :show-arrow="false" raw>
            <template #trigger>
              <n-button
                size="small"
                quaternary
                :disabled="!repoHistory.length"
                :title="
                  repoHistory.length
                    ? '本机保存的最近解决记录，可复制或写回'
                    : '还没有解决记录'
                "
              >
                历史{{ repoHistory.length ? ` (${repoHistory.length})` : "" }}
              </n-button>
            </template>
            <div class="hist-panel">
              <div class="hist-head">
                <span class="hist-title">最近解决</span>
                <span class="muted">仅本机</span>
                <button class="hist-clear" @click="clearHistory">清空</button>
              </div>
              <div v-if="!repoHistory.length" class="hist-empty muted">还没有记录</div>
              <div v-for="(r, i) in repoHistory" :key="`${r.time}-${i}`" class="hist-item">
                <div class="hist-row">
                  <span class="hist-path" :title="r.path">{{ r.path }}</span>
                  <span class="hist-when muted">{{ formatHistoryTime(r.time) }}</span>
                </div>
                <div class="hist-meta muted">
                  {{ historyHowLabel(r.how)
                  }}{{ r.oversize ? " · 内容过大，未保留正文" : "" }}
                </div>
                <div v-if="!r.oversize" class="hist-acts">
                  <button class="hist-act" @click="copyHistory(r, 'result')">复制结果</button>
                  <button
                    v-if="r.draft !== null"
                    class="hist-act"
                    @click="copyHistory(r, 'draft')"
                  >
                    复制草稿
                  </button>
                  <button
                    class="hist-act"
                    :disabled="writes.busy"
                    title="用这份结果覆盖工作区文件（不自动 git add）"
                    @click="writeBackHistory(r)"
                  >
                    写回工作区
                  </button>
                </div>
                <div v-if="repos.interrupted" class="hist-acts">
                  <button
                    class="hist-act"
                    :disabled="writes.busy"
                    title="把这份解决退回未解决状态（恢复索引三方版本与冲突草稿）"
                    @click="undoResolvedHistory(r)"
                  >
                    恢复未解决
                  </button>
                </div>
              </div>
            </div>
          </n-popover>
          <n-button size="small" quaternary :loading="repos.loading" @click="reload">
            重读
          </n-button>
          <n-button size="small" quaternary type="error" :disabled="writes.busy" @click="abortOperation">
            一键退回
          </n-button>
          <n-button
            size="small"
            type="primary"
            :disabled="writes.hasConflicts || writes.busy"
            :title="writes.hasConflicts ? `还有 ${conflicts.length} 个文件未解决` : undefined"
            :loading="writes.busy && !writes.hasConflicts"
            @click="acceptFinish"
          >
            接受并完成
          </n-button>
        </div>
      </header>

      <n-alert
        v-if="writes.error"
        class="page-error"
        type="error"
        :title="writes.error.message"
        closable
        @close="writes.error = null"
      >
        <pre v-if="writes.error.detail" class="err-detail">{{ writes.error.detail }}</pre>
      </n-alert>

      <div v-if="conflicts.length === 0" class="empty-box">
        <div class="empty-title">冲突已全部解决</div>
        <p class="muted">当前的中断操作可以继续收尾了。</p>
        <n-button type="primary" :loading="writes.busy" @click="acceptFinish">接受并完成</n-button>
      </div>

      <div v-else class="list-card">
        <div v-if="conflicts.length > 3" class="list-filter">
          <input
            v-model="listFilter"
            class="filter-input"
            type="text"
            placeholder="按路径过滤冲突文件…"
            spellcheck="false"
            autocomplete="off"
          />
          <span v-if="listFilter.trim()" class="muted">
            {{ filteredConflicts.length }} / {{ conflicts.length }}
          </span>
        </div>
        <div class="row thead">
          <span>文件</span>
          <span>我方（HEAD）</span>
          <span>对方（并入）</span>
          <span class="col-act-head">操作</span>
        </div>
        <div class="tbody">
          <div
            v-for="c in filteredConflicts"
            :key="c.path"
            class="row"
            :class="{ selected: selectedPath === c.path }"
            @click="selectedPath = c.path"
            @dblclick="onRowDblClick(c)"
          >
            <span class="col-file">
              <span class="file-path" :title="c.path">{{ c.path }}</span>
              <span v-if="c.renameFrom" class="other-path" :title="`改名前：${c.renameFrom}`">
                原 {{ c.renameFrom }}
              </span>
              <span v-if="c.otherPath" class="other-path" :title="`对端路径：${c.otherPath}`">
                → {{ c.otherPath }}
              </span>
              <span class="kind" :title="c.label">{{ shortKind(c) }}</span>
            </span>
            <span class="col-side" :class="{ missing: !c.sides.ours }">
              {{ sideState(c, "ours") }}
            </span>
            <span class="col-side" :class="{ missing: !c.sides.theirs }">
              {{ sideState(c, "theirs") }}
            </span>
            <span class="col-act" @click.stop>
              <n-button
                v-if="c.threeWay"
                size="tiny"
                type="primary"
                :disabled="writes.busy"
                @click="openMerge(c)"
              >
                合并…
              </n-button>
              <n-button
                v-if="!c.sides.ours && !c.sides.theirs"
                size="tiny"
                :disabled="writes.busy"
                title="三条索引记录只配到这一条，先接受删除清理它"
                @click="pickSide(c, 'ours')"
              >
                接受删除
              </n-button>
              <n-button
                v-if="c.sides.ours || c.sides.theirs"
                size="tiny"
                :disabled="writes.busy"
                @click="pickSide(c, 'ours')"
              >
                {{ sideActionLabel(c, "ours") }}
              </n-button>
              <n-button
                v-if="c.sides.ours || c.sides.theirs"
                size="tiny"
                :disabled="writes.busy"
                @click="pickSide(c, 'theirs')"
              >
                {{ sideActionLabel(c, "theirs") }}
              </n-button>
            </span>
          </div>
          <div v-if="!filteredConflicts.length" class="list-empty muted">
            没有匹配「{{ listFilter.trim() }}」的冲突文件
          </div>
        </div>
      </div>
    </template>

    <!-- ============ 合并工具态 ============ -->
    <template v-else>
      <header class="merge-head">
        <div class="mh-left">
          <n-button size="small" quaternary title="返回冲突列表" @click="backToList">
            ← 冲突列表
          </n-button>
          <span class="mh-path" :title="mergePath ?? ''">{{ mergePath }}</span>
          <n-tag v-if="mergeConflict" size="small" :bordered="false">{{ shortKind(mergeConflict) }}</n-tag>
          <span class="mh-nav">
            <n-button
              size="tiny"
              quaternary
              :disabled="mergeableCount < 2"
              title="上一个冲突文件（[）"
              @click="switchMergeFile(-1)"
            >
              ‹
            </n-button>
            <span class="muted mh-pos">{{ mergeableCount }} 个可合并</span>
            <n-button
              size="tiny"
              quaternary
              :disabled="mergeableCount < 2"
              title="下一个冲突文件（]）"
              @click="switchMergeFile(1)"
            >
              ›
            </n-button>
          </span>
        </div>
        <div class="mh-mid">
          <n-button
            size="tiny"
            :disabled="mergeLoading || !mergeBlocks.length || manualMode"
            title="只应用左侧的非冲突更改"
            @click="applySideNonConflict('ours')"
          >
            » 左
          </n-button>
          <n-button
            size="tiny"
            :disabled="mergeLoading || !mergeBlocks.length || manualMode"
            title="应用两侧的全部非冲突更改"
            @click="applyAllNonConflict"
          >
            »« 全部
          </n-button>
          <n-button
            size="tiny"
            :disabled="mergeLoading || !mergeBlocks.length || manualMode"
            title="只应用右侧的非冲突更改"
            @click="applySideNonConflict('theirs')"
          >
            « 右
          </n-button>
          <span class="mh-count muted">
            {{ changeCount }} 处更改<template v-if="conflictCount">
              · {{ conflictCount }} 处冲突<template v-if="unresolved.length"
                >（{{ unresolved.length }} 处未解决）</template
              ></template
            >
          </span>
          <span v-if="conflictCount" class="mh-cnav">
            <n-button size="tiny" quaternary title="上一个冲突块（p）" @click="stepConflict(-1)">
              ‹
            </n-button>
            <span class="muted mh-cpos">
              冲突 {{ activeConflictPos || "–" }} / {{ conflictCount }}
            </span>
            <n-button size="tiny" quaternary title="下一个冲突块（n）" @click="stepConflict(1)">
              ›
            </n-button>
          </span>
          <button
            class="tool-toggle"
            :class="{ on: wordHighlight }"
            title="高亮两侧有差异的词"
            @click="wordHighlight = !wordHighlight"
          >
            词高亮
          </button>
          <button
            class="tool-toggle"
            :class="{ on: ignoreWhitespace }"
            :disabled="mergeLoading || !mergeBlocks.length || manualMode"
            title="忽略空白差异后再划分块（只改缩进 / 空格的改动不算冲突）"
            @click="toggleIgnoreWhitespace"
          >
            忽略空白
          </button>
          <button
            class="tool-toggle"
            :class="{ on: collapseUnchanged }"
            :disabled="mergeLoading || !mergeBlocks.length"
            title="把连续未改动的大段内容折叠成一条提示，冲突块上下各留几行上下文"
            @click="toggleCollapseUnchanged"
          >
            折叠未改动
          </button>
          <n-popover trigger="click" placement="bottom-start" :show-arrow="false" raw>
            <template #trigger>
              <button
                class="tool-toggle fold-cfg-btn"
                :disabled="mergeLoading || !mergeBlocks.length"
                title="调整折叠阈值与保留的上下文行数"
              >
                折叠设置
              </button>
            </template>
            <div class="fold-set">
              <label class="fs-row">
                <span>折叠阈值</span>
                <n-input-number
                  size="tiny"
                  :value="foldMin"
                  :min="4"
                  :max="500"
                  :step="1"
                  :show-button="false"
                  class="fs-input"
                  @update:value="setFoldMin"
                />
                <span class="fs-unit muted">行</span>
              </label>
              <label class="fs-row">
                <span>上下文行数</span>
                <n-input-number
                  size="tiny"
                  :value="foldContext"
                  :min="0"
                  :max="10"
                  :step="1"
                  :show-button="false"
                  class="fs-input"
                  @update:value="setFoldContext"
                />
                <span class="fs-unit muted">行</span>
              </label>
              <p class="fs-tip muted">连续未改动达到阈值才折叠，折叠段上下各保留这么多行。</p>
            </div>
          </n-popover>
          <button
            class="tool-toggle"
            :class="{ on: syncScroll }"
            :disabled="mergeLoading || !mergeBlocks.length || manualMode"
            title="滚动任意一栏时，把另外两栏对齐到同一块"
            @click="syncScroll = !syncScroll"
          >
            联动滚动
          </button>
          <n-dropdown
            v-if="!manualMode"
            trigger="click"
            size="small"
            :options="batchOptions"
            :disabled="mergeLoading || !mergeBlocks.length"
            @select="onBatchSelect"
          >
            <n-button size="tiny" quaternary :disabled="mergeLoading || !mergeBlocks.length" title="批量处理冲突块">
              批量 ▾
            </n-button>
          </n-dropdown>
        </div>
      </header>

      <n-alert
        v-if="mergeError"
        class="page-error"
        type="error"
        :title="mergeError.message"
        closable
        @close="mergeError = null"
      >
        <pre v-if="mergeError.detail" class="err-detail">{{ mergeError.detail }}</pre>
      </n-alert>

      <n-alert
        v-if="externalChanged"
        class="page-error"
        type="warning"
        title="工作区里的文件在面板打开后被外部改过"
      >
        <div class="ext-row">
          <span class="muted">直接应用 / 保存草稿会覆盖外部改动。</span>
          <n-button size="tiny" @click="loadExternalContent">读取外部内容</n-button>
          <n-button size="tiny" quaternary @click="externalChanged = false">先不管</n-button>
        </div>
      </n-alert>

      <div class="merge-body">
        <!-- 我方 -->
        <section class="pane ours-pane">
          <div class="pane-head">
            <span class="pane-title">左侧</span>
            <span class="ptabs">
              <button
                class="ptab"
                :class="{ on: leftView === 'ours' }"
                title="显示我方（HEAD）版本"
                @click="leftView = 'ours'"
              >
                我方
              </button>
              <button
                class="ptab"
                :class="{ on: leftView === 'base' }"
                title="显示共同基准版本（stage 1），用来对照两边各改了什么"
                @click="leftView = 'base'"
              >
                基准
              </button>
            </span>
            <span class="pane-lines muted">{{ leftLineCount }} 行</span>
          </div>
          <div ref="oursScroll" class="pane-scroll" @scroll.passive="onPaneScroll('ours')">
            <n-spin v-if="mergeLoading" class="pane-loading" size="small" />
            <template v-else>
              <div
                v-for="b in displayBlocks"
                :key="b.id"
                :data-block="b.id"
                class="blk"
                :style="blockStyle(b)"
                :class="[
                  `k-${b.kind}`,
                  {
                    active: activeBlock === b.id,
                    empty: !b.fold && leftBlockStart(b) === leftBlockEnd(b),
                    folded: !!b.fold,
                  },
                ]"
                @click="onBlockClick(b)"
              >
                <div v-if="b.fold" class="fold-bar" title="点击展开这段未改动的内容">
                  <span>⋯ {{ b.fold }} 行未改动 ⋯</span>
                </div>
                <template v-else>
                  <div
                    v-for="(line, i) in leftBlockLines(b)"
                    :key="i"
                    class="ln"
                    :class="{
                      selectable: lineSelectable(b, 'ours'),
                      selected: leftView === 'ours' && isSideSelected(b, 'ours', i),
                    }"
                    @mousedown="onLineMouseDown(b, 'ours', i, $event)"
                    @mouseenter="onLineMouseEnter(b, 'ours', i)"
                    @click="onLineClick(b, 'ours', $event)"
                  >
                    <span class="no">{{ leftBlockStart(b) + i + 1 }}</span>
                    <span class="code"><span
                        v-for="(seg, j) in leftSegments(b, line, i)"
                        :key="j"
                        :class="segClass(seg)"
                        >{{ seg.text }}</span
                      ></span>
                  </div>
                </template>
              </div>
              <div v-if="!mergeBlocks.length" class="pane-empty muted">没有可合并的内容</div>
            </template>
          </div>
        </section>

        <!-- 结果 -->
        <section class="pane result-pane">
          <div class="pane-head">
            <span class="pane-title">结果</span>
            <span class="pane-sub muted">{{
              manualMode ? "直接编辑文本后写回" : "逐块取舍后写回工作区"
            }}</span>
            <n-button
              v-if="manualMode"
              size="tiny"
              quaternary
              class="pane-action"
              :disabled="mergeLoading || !mergeBlocks.length"
              title="把手动编辑的内容换回当前逐块取舍拼出的结果"
              @click="resetManualToResult"
            >
              重置
            </n-button>
            <n-button
              v-if="!manualMode"
              size="tiny"
              quaternary
              class="pane-action"
              :disabled="mergeLoading || !mergeBlocks.length"
              title="进入直接编辑模式：可以像普通编辑器一样改结果文本"
              @click="enterManual"
            >
              编辑文本…
            </n-button>
            <n-button
              v-else
              size="tiny"
              quaternary
              class="pane-action"
              title="回到逐块取舍（保留已经做过的块选择）"
              @click="exitManual"
            >
              逐块取舍
            </n-button>
          </div>
          <div
            ref="resultScroll"
            class="pane-scroll"
            :class="{ editing: manualMode }"
            @scroll.passive="onPaneScroll('result')"
          >
            <n-spin v-if="mergeLoading" class="pane-loading" size="small" />
            <template v-else-if="manualMode">
              <div class="manual-editor">
                <div class="me-gutter" aria-hidden="true" :style="{ width: manualGutterWidth }">
                  <pre :style="{ transform: `translateY(${-manualScroll.top}px)` }">{{
                    manualLineNumbers
                  }}</pre>
                </div>
                <div class="me-main">
                  <div v-if="!manualTooLarge" class="me-highlight" aria-hidden="true">
                    <pre
                      :style="{
                        transform: `translate(${-manualScroll.left}px, ${-manualScroll.top}px)`,
                      }"
                    ><span
                        v-for="(line, i) in manualLines"
                        :key="i"
                        v-memo="[line, i === manualLines.length - 1]"
                        class="hl-line"
                      ><span
                          v-for="(seg, j) in plainSegments(line)"
                          :key="j"
                          :class="segClass(seg)"
                          >{{ seg.text }}</span
                        >{{ i < manualLines.length - 1 ? "\n" : "" }}</span
                      ></pre
                    >
                  </div>
                  <textarea
                    ref="manualArea"
                    v-model="manualText"
                    class="result-editor"
                    :class="{ composing, plain: manualTooLarge }"
                    spellcheck="false"
                    autocomplete="off"
                    autocapitalize="off"
                    wrap="off"
                    @input="onManualInput"
                    @scroll="onManualScroll"
                    @compositionstart="composing = true"
                    @compositionend="composing = false"
                  ></textarea>
                </div>
              </div>
            </template>
            <template v-else>
              <div
                v-for="b in displayBlocks"
                :key="b.id"
                :data-block="b.id"
                class="blk rblk"
                :style="blockStyle(b)"
                :class="[
                  `k-${b.kind}`,
                  {
                    active: activeBlock === b.id,
                    unresolved: b.kind === 'conflict' && !isDecided(b),
                    partial: b.kind === 'conflict' && hasPicks(b),
                    picking: pickerOpen(b),
                    folded: !!b.fold,
                  },
                ]"
                @click="onBlockClick(b)"
              >
                <div v-if="b.fold" class="fold-bar" title="点击展开这段未改动的内容">
                  <span>⋯ {{ b.fold }} 行未改动 ⋯</span>
                </div>
                <template v-else>
                <div v-if="b.kind === 'conflict'" class="blk-bar" @click.stop>
                  <template v-if="pickerOpen(b)">
                    <span class="bar-label">{{
                      hasPicks(b) ? `已选 ${pickedCount(b)} 行` : "按行取舍"
                    }}</span>
                    <button
                      class="gbtn"
                      :class="{ on: choices.get(b.id) === 'ours' }"
                      @click="setConflict(b, 'ours')"
                    >
                      采用我方
                    </button>
                    <button
                      class="gbtn"
                      :class="{ on: choices.get(b.id) === 'theirs' }"
                      @click="setConflict(b, 'theirs')"
                    >
                      采用对方
                    </button>
                    <button
                      class="gbtn"
                      :class="{ on: choices.get(b.id) === 'both' }"
                      @click="setConflict(b, 'both')"
                    >
                      两边都保留
                    </button>
                    <button
                      v-if="hasPicks(b)"
                      class="gbtn"
                      title="收起勾选框，显示拼好的结果（勾选保留）"
                      @click="finishLinePick(b)"
                    >
                      完成
                    </button>
                  </template>
                  <template v-else>
                    <span class="bar-label"
                      >冲突{{ hasPicks(b) ? ` · 已选 ${pickedCount(b)} 行` : "" }}</span
                    >
                    <button
                      class="gbtn"
                      :class="{ on: choices.get(b.id) === 'ours' }"
                      @click="setConflict(b, 'ours')"
                    >
                      采用我方
                    </button>
                    <button
                      class="gbtn"
                      :class="{ on: choices.get(b.id) === 'theirs' }"
                      @click="setConflict(b, 'theirs')"
                    >
                      采用对方
                    </button>
                    <button
                      class="gbtn"
                      :class="{ on: choices.get(b.id) === 'both' }"
                      @click="setConflict(b, 'both')"
                    >
                      两边都保留
                    </button>
                    <button
                      class="gbtn"
                      title="展开两侧行，逐行勾选要保留的内容"
                      @click="startLinePick(b)"
                    >
                      按行调整
                    </button>
                  </template>
                </div>
                <div
                  v-else-if="b.kind === 'ours' || b.kind === 'theirs'"
                  class="blk-bar subtle"
                  @click.stop
                >
                  <span class="bar-label">{{ b.kind === "ours" ? "我方改动" : "对方改动" }}</span>
                  <button
                    class="gbtn"
                    :class="{ on: (choices.get(b.id) ?? defaultChoice(b)) === 'ours' }"
                    @click="setNonConflict(b, 'ours')"
                  >
                    用我方
                  </button>
                  <button
                    class="gbtn"
                    :class="{ on: (choices.get(b.id) ?? defaultChoice(b)) === 'theirs' }"
                    @click="setNonConflict(b, 'theirs')"
                  >
                    用对方
                  </button>
                </div>

                <template v-if="pickerOpen(b)">
                  <div class="marker ours">&lt;&lt;&lt;&lt;&lt;&lt;&lt; 我方</div>
                  <div
                    v-for="(line, i) in splitLines(b.ours)"
                    :key="`o${i}`"
                    class="ln side-ours"
                    :class="{
                      picked: linePicked(b, 'ours', i),
                      dropped: hasPicks(b) && !linePicked(b, 'ours', i),
                    }"
                  >
                    <label class="ln-pick" @click.stop>
                      <input
                        type="checkbox"
                        :checked="linePicked(b, 'ours', i)"
                        @change="toggleLine(b, 'ours', i)"
                      />
                    </label>
                    <span class="code"><span
                        v-for="(seg, j) in sideSegments(b, 'ours', line, i)"
                        :key="j"
                        :class="segClass(seg)"
                        >{{ seg.text }}</span
                      ></span>
                  </div>
                  <div class="marker">=======</div>
                  <div
                    v-for="(line, i) in splitLines(b.theirs)"
                    :key="`t${i}`"
                    class="ln side-theirs"
                    :class="{
                      picked: linePicked(b, 'theirs', i),
                      dropped: hasPicks(b) && !linePicked(b, 'theirs', i),
                    }"
                  >
                    <label class="ln-pick" @click.stop>
                      <input
                        type="checkbox"
                        :checked="linePicked(b, 'theirs', i)"
                        @change="toggleLine(b, 'theirs', i)"
                      />
                    </label>
                    <span class="code"><span
                        v-for="(seg, j) in sideSegments(b, 'theirs', line, i)"
                        :key="j"
                        :class="segClass(seg)"
                        >{{ seg.text }}</span
                      ></span>
                  </div>
                  <div class="marker theirs">&gt;&gt;&gt;&gt;&gt;&gt;&gt; 对方</div>
                </template>
                <template v-else>
                  <div v-for="(line, i) in splitLines(resolvedText(b) ?? '')" :key="i" class="ln">
                    <span class="code"><span
                        v-for="(seg, j) in resultSegments(b, line, i)"
                        :key="j"
                        :class="segClass(seg)"
                        >{{ seg.text }}</span
                      ></span>
                  </div>
                </template>
                </template>
              </div>
            </template>
          </div>
        </section>

        <!-- 对方 -->
        <section class="pane theirs-pane">
          <div class="pane-head">
            <span class="pane-title">对方</span>
            <span class="pane-sub muted">并入方</span>
            <span class="pane-lines muted">{{ theirsLines.length }} 行</span>
          </div>
          <div ref="theirsScroll" class="pane-scroll" @scroll.passive="onPaneScroll('theirs')">
            <n-spin v-if="mergeLoading" class="pane-loading" size="small" />
            <template v-else>
              <div
                v-for="b in displayBlocks"
                :key="b.id"
                :data-block="b.id"
                class="blk"
                :style="blockStyle(b)"
                :class="[
                  `k-${b.kind}`,
                  {
                    active: activeBlock === b.id,
                    empty: !b.fold && b.theirsStart === b.theirsEnd,
                    folded: !!b.fold,
                  },
                ]"
                @click="onBlockClick(b)"
              >
                <div v-if="b.fold" class="fold-bar" title="点击展开这段未改动的内容">
                  <span>⋯ {{ b.fold }} 行未改动 ⋯</span>
                </div>
                <template v-else>
                  <div
                    v-for="(line, i) in sideBlockLines(b, 'theirs')"
                    :key="i"
                    class="ln"
                    :class="{
                      selectable: lineSelectable(b, 'theirs'),
                      selected: isSideSelected(b, 'theirs', i),
                    }"
                    @mousedown="onLineMouseDown(b, 'theirs', i, $event)"
                    @mouseenter="onLineMouseEnter(b, 'theirs', i)"
                    @click="onLineClick(b, 'theirs', $event)"
                  >
                    <span class="no">{{ b.theirsStart + i + 1 }}</span>
                    <span class="code"><span
                        v-for="(seg, j) in sideSegments(b, 'theirs', line, i)"
                        :key="j"
                        :class="segClass(seg)"
                        >{{ seg.text }}</span
                      ></span>
                  </div>
                </template>
              </div>
              <div v-if="!mergeBlocks.length" class="pane-empty muted">没有可合并的内容</div>
            </template>
          </div>
        </section>
      </div>

      <footer class="merge-foot">
        <div class="mf-left">
          <n-button
            size="small"
            quaternary
            :disabled="writes.busy || mergeLoading || !mergePath"
            title="重新读取索引里的三个版本并重新划分块（仍能对上的取舍会保留）"
            @click="reloadBlocksFromDisk"
          >
            重新读取
          </n-button>
          <n-button
            v-if="editorConfigured"
            size="small"
            quaternary
            :disabled="writes.busy || mergeLoading || !mergePath || manualMode"
            :title="
              manualMode
                ? '手动编辑模式下的改动还在面板里，先保存草稿或切回逐块取舍再打开外部编辑器'
                : '用外部编辑器打开当前文件的工作区草稿'
            "
            @click="openExternal"
          >
            外部编辑
          </n-button>
          <n-button
            size="small"
            quaternary
            :disabled="writes.busy || mergeLoading || !mergePath || manualMode"
            title="外部编辑器保存后：只执行 git add，把文件标记为已解决"
            @click="markResolved"
          >
            标记已解决
          </n-button>
          <n-button
            size="small"
            quaternary
            type="error"
            :disabled="writes.busy || mergeLoading || !mergeBlocks.length"
            title="按索引里的三个版本重写工作区草稿"
            @click="resetResolve"
          >
            还原冲突解决
          </n-button>
        </div>
        <div class="mf-right">
          <span class="mf-keys muted">1/2/3 取舍 · n/p 冲突 · [ ] 文件 · Ctrl+S 草稿 · Ctrl+Enter 应用</span>
          <n-button
            size="small"
            quaternary
            :disabled="writes.busy || mergeLoading || !mergeBlocks.length"
            title="只把结果写回工作区，不标记为已解决"
            @click="saveDraft"
          >
            {{ draftSaved ? "已保存草稿" : "保存草稿" }}
          </n-button>
          <n-tooltip :disabled="!showApplyTip">
            <template #trigger>
              <n-button
                size="small"
                type="primary"
                :disabled="applyDisabled"
                :loading="applying"
                @click="applyMerge"
              >
                应用
              </n-button>
            </template>
            {{ applyTip }}
          </n-tooltip>
        </div>
      </footer>
    </template>

    <div
      v-if="sideSelection && mode === 'merge'"
      class="sel-chip"
      :style="selChipStyle"
      @mousedown.stop
    >
      <span class="sel-chip-text">
        {{ sideSelection.side === "ours" ? "我方" : "对方" }} {{ selCount }} 行
      </span>
      <button
        class="sel-chip-btn"
        :disabled="writes.busy || applying"
        title="把选中的行加入这个冲突块的结果（追加在已选内容之后）"
        @click="applySideSelection"
      >
        加入结果
      </button>
      <button class="sel-chip-x" title="取消选择（Esc）" @click="clearSideSelection">×</button>
    </div>
  </div>
</template>

<style scoped>
.conflict-page {
  height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
  overflow: hidden;
}

/* ---- 顶部两条栏 ---- */
.page-head,
.merge-head {
  flex: none;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  row-gap: 4px;
  min-height: 34px;
}

.head-left,
.mh-left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.mh-left {
  flex: 1;
}

.title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-1);
}

.mh-path {
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.mh-mid {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  row-gap: 2px;
  flex: none;
}

.mh-nav {
  display: flex;
  align-items: center;
  gap: 2px;
  margin-left: 4px;
  flex: none;
}

.mh-pos {
  font-size: 11px;
  white-space: nowrap;
}

.mh-count {
  margin-left: 4px;
  white-space: nowrap;
}

.mh-cnav {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  margin-left: 4px;
}

.mh-cpos {
  font-size: 11px;
  white-space: nowrap;
}

.tool-toggle {
  font: inherit;
  font-size: 11px;
  line-height: 20px;
  padding: 0 7px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--surface);
  color: var(--text-2);
  cursor: pointer;
  white-space: nowrap;
}

.tool-toggle:hover:not(:disabled) {
  background: var(--surface-hover);
  color: var(--text-1);
}

.tool-toggle.on {
  border-color: var(--accent);
  color: var(--accent);
  background: var(--surface-selected);
}

.tool-toggle:disabled {
  opacity: 0.45;
  cursor: default;
}

.fold-cfg-btn {
  color: var(--text-3);
}

/* 「折叠设置」弹层：自己画容器（n-popover 用 raw 模式） */
.fold-set {
  width: 212px;
  padding: 10px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.1);
  font-size: 12px;
  color: var(--text-1);
}

.fs-row {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 8px;
}

.fs-row > span:first-child {
  flex: none;
  width: 64px;
  color: var(--text-2);
}

.fs-input {
  flex: 1;
  min-width: 0;
}

.fs-unit {
  flex: none;
  font-size: 11px;
}

.fs-tip {
  margin: 2px 0 0;
  font-size: 11px;
  line-height: 1.5;
}

/* 清单态「历史」弹层：最近解决记录 */
.hist-panel {
  width: 320px;
  max-height: 380px;
  overflow: auto;
  padding: 8px 0 4px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.1);
  font-size: 12px;
  color: var(--text-1);
}

.hist-head {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 0 10px 6px;
  border-bottom: 1px solid var(--border-soft);
}

.hist-title {
  margin-right: auto;
  font-weight: 600;
}

.hist-clear {
  font: inherit;
  font-size: 11px;
  padding: 0 4px;
  border: none;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
}

.hist-clear:hover {
  color: var(--warn-text);
}

.hist-empty {
  padding: 12px 10px;
  font-size: 11px;
}

.hist-item {
  padding: 7px 10px;
  border-bottom: 1px solid var(--border-soft);
}

.hist-item:last-child {
  border-bottom: none;
}

.hist-row {
  display: flex;
  align-items: baseline;
  gap: 8px;
}

.hist-path {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono);
  font-size: 11px;
}

.hist-when {
  flex: none;
  font-size: 11px;
}

.hist-meta {
  margin-top: 2px;
  font-size: 11px;
}

.hist-acts {
  display: flex;
  align-items: center;
  gap: 4px;
  margin-top: 5px;
}

.hist-act {
  font: inherit;
  font-size: 11px;
  line-height: 18px;
  padding: 0 7px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--surface);
  color: var(--text-2);
  cursor: pointer;
  white-space: nowrap;
}

.hist-act:hover:not(:disabled) {
  background: var(--surface-hover);
  color: var(--text-1);
}

.hist-act:disabled {
  opacity: 0.45;
  cursor: default;
}

.head-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}

.page-error {
  flex: none;
}

.err-detail {
  margin: 4px 0 0;
  font-size: 12px;
  white-space: pre-wrap;
  word-break: break-word;
}

.ext-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  font-size: 12px;
}

/* ---- 清单态 ---- */
.list-card {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}

.list-filter {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 12px;
  border-bottom: 1px solid var(--border-soft);
  font-size: 12px;
}

.filter-input {
  flex: 1;
  min-width: 0;
  height: 24px;
  padding: 0 8px;
  font: inherit;
  font-size: 12px;
  color: var(--text-1);
  background: var(--surface-sunken);
  border: 1px solid var(--border);
  border-radius: 4px;
  outline: none;
}

.filter-input::placeholder {
  color: var(--text-3);
}

.filter-input:focus {
  border-color: var(--accent);
}

.list-empty {
  padding: 18px 12px;
  text-align: center;
  font-size: 12px;
}

.row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 108px 108px 236px;
  align-items: center;
  gap: 8px;
  padding: 0 12px;
  min-height: 36px;
  border-bottom: 1px solid var(--border-soft);
  font-size: 12px;
}

.thead {
  flex: none;
  min-height: 30px;
  background: var(--surface-sunken);
  border-bottom: 1px solid var(--border);
  color: var(--text-2);
  font-size: 11px;
  font-weight: 600;
}

.tbody {
  flex: 1;
  min-height: 0;
  overflow: auto;
}

.tbody .row:hover {
  background: var(--surface-hover);
}

.tbody .row.selected {
  background: var(--surface-selected);
}

.col-file {
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 8px;
}

.file-path {
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.other-path {
  flex: none;
  max-width: 160px;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.kind {
  flex: none;
  font-size: 11px;
  line-height: 16px;
  padding: 0 4px;
  border: 1px solid var(--border);
  border-radius: 3px;
  color: var(--text-3);
}

.col-side {
  font-size: 12px;
  color: var(--text-2);
  white-space: nowrap;
}

.col-side.missing {
  color: var(--error-text);
}

.col-act,
.col-act-head {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 4px;
}

.col-act-head {
  padding-right: 2px;
}

.empty-box {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

.empty-box p {
  margin: 0;
}

.empty-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-1);
}

/* ---- 合并工具态 ---- */
.merge-body {
  flex: 1;
  min-height: 0;
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.18fr) minmax(0, 1fr);
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--surface);
  overflow: hidden;
}

.pane {
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.pane + .pane {
  border-left: 1px solid var(--border);
}

.pane-head {
  flex: none;
  display: flex;
  align-items: baseline;
  gap: 6px;
  padding: 5px 10px;
  border-bottom: 1px solid var(--border);
  background: var(--surface-sunken);
}

.pane-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-1);
}

.pane-sub {
  font-size: 11px;
}

.pane-lines {
  margin-left: auto;
  font-size: 11px;
}

.ptabs {
  display: inline-flex;
  align-items: center;
  gap: 2px;
}

.ptab {
  font: inherit;
  font-size: 11px;
  line-height: 16px;
  padding: 0 6px;
  border: 1px solid transparent;
  border-radius: 4px;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
}

.ptab:hover {
  color: var(--text-1);
  background: var(--surface-hover);
}

.ptab.on {
  color: var(--accent);
  border-color: var(--accent);
  background: var(--surface-selected);
}

.pane-action {
  margin-left: auto;
  flex: none;
}

.pane-scroll {
  position: relative;
  flex: 1;
  min-height: 0;
  overflow: auto;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-1);
}

.pane-loading {
  display: flex;
  justify-content: center;
  padding: 24px 0;
}

/* 手动编辑结果：占满结果栏的等宽文本框，保留原生撤销 / 重做 / 输入法 */
.pane-scroll.editing {
  display: flex;
  overflow: hidden;
  background: var(--surface);
}

.result-editor {
  flex: 1;
  min-width: 0;
  min-height: 0;
  width: 100%;
  box-sizing: border-box;
  margin: 0;
  padding: 6px 10px;
  border: none;
  outline: none;
  resize: none;
  background: var(--surface);
  color: var(--text-1);
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
  white-space: pre;
  overflow: auto;
  tab-size: 2;
}

/* 行号 + 高亮镜像 + 透明 textarea 三层叠出来的轻量编辑器 */
.manual-editor {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  overflow: hidden;
  background: var(--surface);
}

.me-gutter {
  flex: none;
  box-sizing: border-box;
  overflow: hidden;
  border-right: 1px solid var(--border-soft);
  background: var(--surface-sunken);
}

.me-gutter pre {
  margin: 0;
  padding: 6px 8px 6px 0;
  text-align: right;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-3);
  user-select: none;
  will-change: transform;
}

.me-main {
  position: relative;
  flex: 1;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
}

.me-highlight {
  position: absolute;
  inset: 0;
  overflow: hidden;
  pointer-events: none;
}

.me-highlight pre {
  position: absolute;
  top: 0;
  left: 0;
  margin: 0;
  padding: 6px 10px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-1);
  white-space: pre;
  tab-size: 2;
  will-change: transform;
}

/* 文字由底层高亮镜像显示；textarea 自己透明，只负责光标、选区与滚动 */
.me-main .result-editor {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  padding: 6px 10px;
  background: transparent;
  color: transparent;
  caret-color: var(--text-1);
  white-space: pre;
  overflow: auto;
  tab-size: 2;
}

/* 行数太多关掉镜像时退回普通可见文本框 */
.me-main .result-editor.plain {
  background: var(--surface);
  color: var(--text-1);
}

/* 输入法组合期间露出 textarea 自己的文字，候选词下划线才看得见 */
.me-main .result-editor.composing {
  background: var(--surface);
  color: var(--text-1);
}

.me-main .result-editor::selection {
  background: rgba(0, 122, 255, 0.24);
}

.pane-empty {
  padding: 16px 12px;
  font-family: inherit;
}

/* 行高固定成像素值：脚本里按块算等高（ROW_H / BAR_H）要跟这里对得上 */
.ln {
  display: flex;
  height: 20px;
  line-height: 20px;
}

.ln .no {
  flex: none;
  width: 42px;
  padding-right: 8px;
  text-align: right;
  color: var(--text-3);
  font-size: 11px;
  user-select: none;
}

.ln .code {
  flex: 1;
  min-width: 0;
  padding-right: 10px;
  white-space: pre;
}

/* 侧栏冲突块里的行可以拖选 / Shift 点选，加入结果 */
.ln.selectable {
  user-select: none;
}

.ln.selectable:hover {
  background: var(--surface-hover);
}

.ours-pane .ln.selected {
  background: var(--surface-selected);
}

.theirs-pane .ln.selected {
  background: var(--ok-bg);
}

.ln.selected {
  box-shadow: inset 2px 0 0 var(--accent);
}

/* 侧栏块：只有真改动的那一侧上底色；冲突块两侧都用警示色 */
.blk {
  cursor: pointer;
  border-left: 2px solid transparent;
}

.blk.active {
  outline: 1px solid var(--accent);
  outline-offset: -1px;
}

.blk.empty {
  min-height: 14px;
  background: var(--surface-sunken);
}

/* 未改动大段折叠条 */
.blk.folded {
  cursor: pointer;
  min-height: 22px;
}

.fold-bar {
  display: flex;
  align-items: center;
  justify-content: center;
  height: 22px;
  font-size: 11px;
  color: var(--text-3);
  user-select: none;
}

.fold-bar span {
  padding: 0 10px;
  line-height: 16px;
  background: var(--surface-sunken);
  border: 1px dashed var(--border);
  border-radius: 9px;
  white-space: nowrap;
}

.blk.folded:hover .fold-bar span {
  color: var(--text-1);
  border-color: var(--accent);
}

.ours-pane .blk.k-ours,
.ours-pane .blk.k-both {
  background: var(--surface-selected);
}

.theirs-pane .blk.k-theirs,
.theirs-pane .blk.k-both {
  background: var(--ok-bg);
}

.ours-pane .blk.k-conflict,
.theirs-pane .blk.k-conflict {
  background: var(--warn-bg);
}

/* 结果栏：每块自带操作条 */
.rblk {
  cursor: default;
  /* 用内阴影画分隔线，不占高度——否则结果栏每个块比两侧多 1px，三栏块对齐会一路漂移 */
  box-shadow: inset 0 -1px 0 var(--border-soft);
  border-left: none;
}

.rblk.k-conflict {
  background: var(--warn-bg);
}

.rblk.k-conflict:not(.unresolved) {
  background: var(--surface);
}

.rblk.k-ours,
.rblk.k-theirs {
  background: var(--surface);
}

.rblk.k-unchanged .ln .code {
  color: var(--text-1);
}

/* 固定 27px 高（BAR_H）：三栏等高按这个常量算，按钮不换行 */
.blk-bar {
  box-sizing: border-box;
  display: flex;
  align-items: center;
  flex-wrap: nowrap;
  gap: 4px;
  height: 27px;
  padding: 0 8px;
  border-bottom: 1px solid var(--border-soft);
  background: var(--surface-sunken);
  font-family: inherit;
  overflow: hidden;
}

.blk-bar.subtle {
  background: transparent;
}

.bar-label {
  margin-right: 2px;
  font-size: 11px;
  color: var(--text-2);
  flex: none;
  white-space: nowrap;
}

.gbtn {
  flex: none;
  font: inherit;
  font-size: 11px;
  line-height: 18px;
  padding: 0 7px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--surface);
  color: var(--text-2);
  cursor: pointer;
  white-space: nowrap;
}

.gbtn:hover {
  background: var(--surface-hover);
  color: var(--text-1);
}

.gbtn.on {
  border-color: var(--accent);
  color: var(--accent);
  background: var(--surface-selected);
}

/* 侧栏拖选后弹出的浮动操作条 */
.sel-chip {
  position: fixed;
  z-index: 40;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 5px 4px 8px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--surface);
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.18);
  font-size: 11px;
  color: var(--text-2);
  white-space: nowrap;
}

.sel-chip-btn {
  font: inherit;
  font-size: 11px;
  line-height: 18px;
  padding: 0 7px;
  border: 1px solid var(--accent);
  border-radius: 4px;
  background: var(--surface-selected);
  color: var(--accent);
  cursor: pointer;
}

.sel-chip-btn:hover:not(:disabled) {
  background: var(--surface-hover);
}

.sel-chip-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.sel-chip-x {
  font: inherit;
  font-size: 13px;
  line-height: 16px;
  padding: 0 4px;
  border: none;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
}

.sel-chip-x:hover {
  color: var(--text-1);
}

.result-pane .ln .no {
  display: none;
}

.marker {
  box-sizing: border-box;
  height: 20px;
  padding: 0 8px 0 30px;
  font-size: 11px;
  line-height: 20px;
  color: var(--warn-text);
  user-select: none;
}

/* 结果栏行级取舍：每行前的勾选框 */
.ln-pick {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 20px;
  cursor: pointer;
  user-select: none;
}

.ln-pick input {
  margin: 0;
  width: 12px;
  height: 12px;
  accent-color: var(--accent);
  cursor: pointer;
}

.rblk .ln.picked.side-ours {
  background: var(--surface-selected);
}

.rblk .ln.picked.side-theirs {
  background: var(--ok-bg);
}

.rblk .ln.dropped .code {
  opacity: 0.45;
}

.rblk.unresolved .ln.side-ours {
  background: var(--surface-selected);
}

.rblk.unresolved .ln.side-theirs {
  background: var(--ok-bg);
}

.merge-foot {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.mf-left,
.mf-right {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.mf-keys {
  margin-right: 4px;
  font-size: 11px;
  white-space: nowrap;
}

@media (max-width: 1340px) {
  .mf-keys {
    display: none;
  }
}

/* 语法高亮 token 颜色，与 DiffView 同一套 token */
.tk-comment {
  color: var(--code-comment);
}

.tk-string {
  color: var(--code-string);
}

.tk-number {
  color: var(--code-number);
}

.tk-keyword {
  color: var(--code-keyword);
}

.tk-function {
  color: var(--code-function);
}

.tk-type {
  color: var(--code-type);
}

/* 词级差异：两侧对应位置里真正不同的词再叠一层底色（与 DiffView 的 .mark 同款） */
.wd {
  background: rgba(255, 180, 0, 0.42);
  border-radius: 2px;
}
</style>
