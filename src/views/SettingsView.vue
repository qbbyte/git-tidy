<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch, type Component } from "vue";
import { useRouter } from "vue-router";
import { NAlert, NButton, NIcon, NInput, NPopconfirm, NSelect, NSwitch, NTag } from "naive-ui";
import {
  aiApiKeyGet,
  aiApiKeySet,
  PULL_STRATEGY_LABEL,
  sshProbe,
  sshConfigPath,
  storageClearDataDir,
  storageInfo,
  storageSetDataDir,
  type AiConfig,
  type PullStrategy,
  type SshAuth,
  type SshProbe,
  type StorageInfo,
  type StorageSource,
  type ThemeMode,
} from "@/api/prefs";
import {
  aiUsageClear,
  aiUsageExport,
  aiUsageList,
  aiUsageTotals,
  type AiUsagePurpose,
  type AiUsageRecord,
  type AiUsageTotals,
} from "@/api/usage";
import { wrapError } from "@/api/client";
import { dismissUsageWriteError, getUsageWriteError, probeAiConfig } from "@/api/ai";
import { signConfigure, signStatus, type SignStatus } from "@/api/sign";
import { useReposStore } from "@/stores/repos";
import { MAX_DIFF_CHARS, validateConfig } from "@/lib/ai";
import { usePrefsStore } from "@/stores/prefs";
import { checkForUpdate, updateEndpoint, type CheckResult } from "@/api/update";
import { THEME_LABELS } from "@/composables/useTheme";
import { openUrl } from "@tauri-apps/plugin-opener";
import { open, save } from "@tauri-apps/plugin-dialog";
import { SHORTCUTS, TAB_SHORTCUTS, formatKeys } from "@/shortcuts";
import ArrowLeft from "@vicons/tabler/es/ArrowLeft";
import Download from "@vicons/tabler/es/Download";
import ExternalLink from "@vicons/tabler/es/ExternalLink";
import Folder from "@vicons/tabler/es/Folder";
import Keyboard from "@vicons/tabler/es/Keyboard";
import Robot from "@vicons/tabler/es/Robot";
import Search from "@vicons/tabler/es/Search";
import Settings from "@vicons/tabler/es/Settings";
import ShieldCheck from "@vicons/tabler/es/ShieldCheck";

/**
 * 设置页。
 *
 * 原来是弹窗，现在是一整页：左边分组导航 + 搜索，右边是宽行式的设置项。
 * 弹窗的问题不是尺寸，而是它把设置当成"临时任务"——一屏只能塞下三四张卡，
 * 换组要靠左边那列假导航，搜索更没地方放。这一页替代掉的正是那个 760×560 的盒子。
 */
type SectionKey = "general" | "update" | "shortcuts" | "tools" | "sign" | "ai" | "storage";

interface Section {
  key: SectionKey;
  label: string;
  icon: Component;
  desc: string;
  /** 搜索用：把同义词也收进来，免得用户搜"深色"找不到"主题" */
  keywords: string[];
}

const sections: Section[] = [
  {
    key: "general",
    label: "通用",
    icon: Settings,
    desc: "拉取、外观与提交列表的显示方式。这些偏好跟着这台机器走，不进仓库。",
    keywords: ["主题", "深色", "浅色", "暗色", "羊皮纸", "护眼", "纸质", "黄色", "外观", "拉取", "拉取策略", "快进", "rebase", "抓取", "自动抓取", "fetch", "后台", "间隔", "前缀", "git flow", "列", "引用标签", "作者", "时间", "提交号"],
  },
  {
    key: "update",
    label: "更新",
    icon: Download,
    desc: "只查不装：发现新版本只会告诉你，并把你领到 Releases 页。",
    keywords: ["版本", "升级", "release", "releases", "自动检查", "检查更新", "启动时"],
  },
  {
    key: "shortcuts",
    label: "快捷键",
    icon: Keyboard,
    desc: "输入框里不劫持；带修饰键的组合优先于页签数字键。",
    keywords: ["键盘", "热键", "键位", "页签"],
  },
  {
    key: "tools",
    label: "外部工具",
    icon: ExternalLink,
    desc: "用外部编辑器打开工作区文件，冲突时用 git mergetool 解决。命令按独立参数启动，不经过 shell。",
    keywords: [
      "编辑器",
      "editor",
      "vscode",
      "vs code",
      "cursor",
      "idea",
      "sublime",
      "外部",
      "合并",
      "merge",
      "mergetool",
      "冲突",
      "工具",
    ],
  },
  {
    key: "sign",
    label: "提交签名",
    icon: ShieldCheck,
    desc: "给当前仓库配置 GPG 或 SSH 提交签名。启用后，提交页的普通提交与拆分提交都会自动带签名。",
    keywords: ["签名", "验签", "gpg", "ssh", "signingkey", "commit.gpgsign", "密钥", "可信"],
  },
  {
    key: "ai",
    label: "AI 模型",
    icon: Robot,
    desc: "填写 OpenAI 兼容接口（OpenAI / DeepSeek / 通义 / 本地 Ollama 等）。配好后，提交页的「AI 生成」与「AI 拆分提交」会把已暂存改动发给它起草提交信息，结果先确认再写入；没配置时一个请求都不发。下方统计本机发起的请求用量。",
    keywords: ["api", "key", "api key", "base url", "模型", "openai", "deepseek", "ollama", "通义", "拆分", "生成", "用量", "统计", "token", "费用", "消耗"],
  },
  {
    key: "storage",
    label: "存储位置",
    icon: Folder,
    desc: "个人偏好存在本机；团队规范在仓库里，两者互不覆盖。",
    keywords: ["路径", "配置文件", "偏好文件", "api key 文件", "恢复默认", "重置"],
  },
];

const byKey = Object.fromEntries(sections.map((section) => [section.key, section])) as Record<
  SectionKey,
  Section
>;

const navGroups = [
  { title: "常规", keys: ["general", "update"] as SectionKey[] },
  { title: "效率", keys: ["shortcuts"] as SectionKey[] },
  { title: "集成", keys: ["tools", "sign", "ai"] as SectionKey[] },
  { title: "数据", keys: ["storage"] as SectionKey[] },
].map((group) => ({ title: group.title, items: group.keys.map((key) => byKey[key]) }));

const router = useRouter();
const activeKey = ref<SectionKey>("general");
const activeSection = computed(() => byKey[activeKey.value]);
const query = ref("");
const scrollEl = ref<HTMLElement | null>(null);

/**
 * 返回上一层。
 *
 * 正常情况下是 `router.back()`——从"文件"页点齿轮进来，回去还是"文件"页，
 * 不能一律丢回"历史"。只有直接落在 /settings（启动时带了 hash）才没有上一页，
 * 这时给一个明确的落点，免得按了没反应。
 */
function backToApp() {
  const back = router.options.history.state.back;
  if (typeof back === "string") router.back();
  else void router.replace({ name: "history" });
}

function matches(section: Section, needle: string) {
  // 多个词按「都出现」算：搜 "API Key" 要能命中，而不是把整句当一个关键词
  const haystack = `${section.label} ${section.desc} ${section.keywords.join(" ")}`.toLowerCase();
  return needle.split(/\s+/).every((word) => haystack.includes(word));
}

const visibleGroups = computed(() => {
  const needle = query.value.trim().toLowerCase();
  if (!needle) return navGroups;
  return navGroups
    .map((group) => ({ ...group, items: group.items.filter((item) => matches(item, needle)) }))
    .filter((group) => group.items.length > 0);
});

const hasResults = computed(() => visibleGroups.value.length > 0);

// 筛掉当前项时落到第一个命中项：搜索的下一步通常就是"看结果"，不该停在空内容上
watch(query, () => {
  const visible = visibleGroups.value.flatMap((group) => group.items);
  if (visible.length === 0) return;
  if (!visible.some((item) => item.key === activeKey.value)) {
    activeKey.value = visible[0].key;
  }
});

// 换组时回到顶部：右栏内容高度不同，沿用上一组的滚动位置会停在半截
watch(activeKey, async () => {
  await nextTick();
  scrollEl.value?.scrollTo({ top: 0 });
});

const prefsStore = usePrefsStore();
const prefs = computed(() => prefsStore.prefs);

const pullOptions = (Object.keys(PULL_STRATEGY_LABEL) as PullStrategy[]).map((value) => ({
  label: PULL_STRATEGY_LABEL[value],
  value,
}));

const themeOptions = (Object.keys(THEME_LABELS) as ThemeMode[]).map((value) => ({
  label: THEME_LABELS[value],
  value,
}));

function setTheme(value: ThemeMode) {
  prefsStore.patch(() => ({ theme: value }));
}

function setPull(value: PullStrategy) {
  prefsStore.patch(() => ({ pullStrategy: value }));
}

const fetchIntervalOptions = [
  { label: "1 分钟", value: 1 },
  { label: "3 分钟", value: 3 },
  { label: "5 分钟", value: 5 },
  { label: "10 分钟", value: 10 },
  { label: "15 分钟", value: 15 },
  { label: "30 分钟", value: 30 },
];

function setAutoFetch(value: boolean) {
  prefsStore.patch(() => ({ autoFetch: value }));
}

function setFetchInterval(value: number) {
  prefsStore.patch(() => ({ fetchIntervalMin: value }));
}

const columnOptions = [
  { key: "refs" as const, label: "描述列显示引用标签" },
  { key: "author" as const, label: "作者" },
  { key: "time" as const, label: "时间" },
  { key: "sha" as const, label: "提交号" },
];

const flowKeys = ["feature", "hotfix", "release"] as const;

function setColumn(key: "refs" | "author" | "time" | "sha", value: boolean) {
  prefsStore.patch((current) => ({ columns: { ...current.columns, [key]: value } }));
}

function setPrefix(key: "feature" | "hotfix" | "release", value: string) {
  prefsStore.patch((current) => ({ flowPrefixes: { ...current.flowPrefixes, [key]: value } }));
}

function setAutoUpdate(value: boolean) {
  prefsStore.patch(() => ({ autoUpdate: value }));
}

const sshOptions = [
  { label: "跟随系统（ssh-agent / ~/.ssh/config）", value: "system" as SshAuth },
  { label: "指定私钥文件", value: "key" as SshAuth },
];

function setSshAuth(value: SshAuth) {
  prefsStore.patch((current) => ({ ssh: { ...current.ssh, auth: value } }));
}

function setSshKeyPath(value: string) {
  prefsStore.patch((current) => ({ ssh: { ...current.ssh, keyPath: value } }));
}

/** 选私钥文件。对话框给的是路径字符串（多选/取消时是数组或 null），这里只要单个文件 */
async function pickKeyFile() {
  const picked = await open({ multiple: false, directory: false, title: "选择 SSH 私钥" });
  if (typeof picked === "string") setSshKeyPath(picked);
}

const sshConfigFile = ref("");
const sshConfigError = ref<string | null>(null);

async function loadSshConfigPath() {
  try {
    sshConfigFile.value = await sshConfigPath();
  } catch (err) {
    sshConfigError.value = wrapError(err).message;
  }
}

function setSshSync(value: boolean) {
  prefsStore.patch((current) => ({ ssh: { ...current.ssh, syncSystem: value } }));
}

function setSshHost(value: string) {
  prefsStore.patch((current) => ({ ssh: { ...current.ssh, host: value } }));
}

/**
 * 外部工具：编辑器命令与合并工具名都先写本地草稿，失焦或选预设时才落盘，
 * 免得输入命令时每敲一个字就整份重写一次 preferences.json。
 */
const toolDraft = ref({ editor: "", mergeTool: "" });
watch(
  () => prefs.value?.tools,
  (value) => {
    if (!value) return;
    toolDraft.value = { editor: value.editor, mergeTool: value.mergeTool };
  },
  { immediate: true },
);

const EDITOR_PRESETS = [
  { label: "VS Code", value: "vscode", template: "code --goto {file}:{line}:{col}" },
  { label: "Cursor", value: "cursor", template: "cursor --goto {file}:{line}:{col}" },
  { label: "自定义", value: "custom", template: "" },
] as const;

const editorPresetOptions = EDITOR_PRESETS.map(({ label, value }) => ({ label, value }));

/** 当前命令恰好等于某个内置预设就显示那个预设，否则显示「自定义」 */
const editorPreset = computed(() => {
  const current = toolDraft.value.editor.trim();
  const preset = EDITOR_PRESETS.find(
    (item) => item.value !== "custom" && item.template === current,
  );
  return preset?.value ?? "custom";
});

function pickEditorPreset(value: string) {
  const preset = EDITOR_PRESETS.find((item) => item.value === value);
  if (!preset || preset.value === "custom") return;
  toolDraft.value = { ...toolDraft.value, editor: preset.template };
  saveTool("editor");
}

function saveTool(key: "editor" | "mergeTool") {
  const value = toolDraft.value[key].trim();
  toolDraft.value = { ...toolDraft.value, [key]: value };
  prefsStore.patch((current) => ({
    tools: { ...current.tools, [key]: value },
  }));
}

const repos = useReposStore();
const signRepoId = computed(() => repos.currentId);
const signState = ref<SignStatus | null>(null);
const signDraft = ref({ enabled: false, format: "openpgp", key: "" });
const signError = ref<string | null>(null);
const signBusy = ref(false);

const SIGN_FORMAT_OPTIONS = [
  { label: "OpenPGP（gpg）", value: "openpgp" },
  { label: "SSH（ssh-keygen）", value: "ssh" },
];

async function loadSign() {
  signError.value = null;
  signState.value = null;
  if (signRepoId.value === null) return;
  try {
    const st = await signStatus(signRepoId.value);
    signState.value = st;
    signDraft.value = { enabled: st.enabled, format: st.format, key: st.key ?? "" };
  } catch (err) {
    signError.value = wrapError(err).message;
  }
}

async function saveSign() {
  if (signRepoId.value === null) return;
  signBusy.value = true;
  signError.value = null;
  try {
    const key = signDraft.value.key.trim();
    const keyArg = key || (signState.value?.key ? "" : null);
    const st = await signConfigure(
      signRepoId.value,
      signDraft.value.enabled,
      signDraft.value.format,
      keyArg,
    );
    signState.value = st;
    signDraft.value = { enabled: st.enabled, format: st.format, key: st.key ?? "" };
  } catch (err) {
    signError.value = wrapError(err).message;
  } finally {
    signBusy.value = false;
  }
}

watch([activeKey, signRepoId], ([key]) => {
  if (key === "sign") void loadSign();
});

const probeHost = ref("github.com");const probeResult = ref<SshProbe | null>(null);
const probeError = ref<string | null>(null);
const probeBusy = ref(false);

/**
 * 探测用的是**已保存**的配置，所以先把写盘队列等完再连——否则刚改完就点，
 * 探的还是上一把钥匙，结论会反着给。
 */
async function runSshProbe() {
  probeBusy.value = true;
  probeError.value = null;
  probeResult.value = null;
  try {
    await prefsStore.patch(() => ({}));
    probeResult.value = await sshProbe(probeHost.value.trim() || "github.com");
  } catch (err) {
    probeError.value = wrapError(err).message;
  } finally {
    probeBusy.value = false;
  }
}

/** 快捷键说明表按分组归拢，顺序跟数组里的一致 */
const grouped = computed(() => {
  const groups: { group: string; rows: { keys: string; label: string; when: string }[] }[] = [];
  for (const shortcut of SHORTCUTS) {
    let bucket = groups.find((item) => item.group === shortcut.group);
    if (!bucket) {
      bucket = { group: shortcut.group, rows: [] };
      groups.push(bucket);
    }
    bucket.rows.push({
      keys: formatKeys(shortcut.keys),
      label: shortcut.label,
      when: shortcut.when,
    });
  }
  return groups;
});

const updateResult = ref<CheckResult | null>(null);
const updateError = ref<string | null>(null);
const updateBusy = ref(false);
const releasesPage = ref("");
const currentVersion = ref("");

async function runUpdateCheck() {
  updateBusy.value = true;
  updateError.value = null;
  try {
    updateResult.value = await checkForUpdate();
  } catch (err) {
    updateResult.value = null;
    updateError.value = err instanceof Error ? err.message : String(err);
  } finally {
    updateBusy.value = false;
  }
}

async function openReleases(url?: string) {
  await openUrl(url && url !== "" ? url : releasesPage.value);
}

/** 恢复被忽略版本在启动时的提示。当前检查结果正被忽略时重查一次，让「去看看」回来 */
async function restoreIgnoredUpdate() {
  await prefsStore.patch(() => ({ ignoredUpdateVersion: null }));
  if (updateResult.value?.ignored) await runUpdateCheck();
}

async function ensureReleasesPage() {
  if (releasesPage.value !== "") return;
  const endpoint = await updateEndpoint();
  releasesPage.value = endpoint.releasesPageUrl;
  currentVersion.value = endpoint.currentVersion;
}

/**
 * AI 三栏先写本地草稿、再防抖落盘：既是明文长串，也是每敲一个字就往磁盘写一次的入口。
 * 失焦立刻落盘；离开这一页时（`onBeforeUnmount`）把还没到点的那次补上。
 */
const aiDraft = ref<AiConfig>({ endpoint: "", apiKey: "", model: "", diffBudget: MAX_DIFF_CHARS });
const AI_SAVE_DELAY_MS = 400;
let aiTimer: ReturnType<typeof setTimeout> | undefined;

function sameAi(a: AiConfig, b: AiConfig): boolean {
  return (
    a.endpoint === b.endpoint &&
    a.apiKey === b.apiKey &&
    a.model === b.model &&
    a.diffBudget === b.diffBudget
  );
}

watch(
  () => prefs.value?.ai,
  (value) => {
    if (!value || sameAi(value, aiDraft.value)) return;
    if (aiTimer !== undefined) return;
    // prefs_get 不返回 apiKey（空串），key 由 aiApiKeyGet 单独加载
    aiDraft.value = {
      endpoint: value.endpoint,
      apiKey: aiDraft.value.apiKey,
      model: value.model,
      diffBudget: value.diffBudget,
    };
  },
  { immediate: true },
);

/** key 落盘的失败单独一条：它不在 `prefsStore.error` 那条链上 */
const aiKeyError = ref<string | null>(null);

async function saveAi() {
  if (aiTimer !== undefined) {
    clearTimeout(aiTimer);
    aiTimer = undefined;
  }
  if (!prefs.value) return;
  // endpoint + model + 预算走通用偏好；api_key 单独存到 .ai_key 文件
  prefsStore.patch(() => ({
    ai: {
      endpoint: aiDraft.value.endpoint,
      apiKey: "",
      model: aiDraft.value.model,
      diffBudget: aiDraft.value.diffBudget,
    },
  }));
  aiKeyError.value = null;
  // 草稿填齐不等于磁盘上写成功了：写失败必须出声，否则要到提交页发请求才暴露
  try {
    await aiApiKeySet(aiDraft.value.apiKey);
  } catch (err: unknown) {
    const e = wrapError(err);
    aiKeyError.value = `API Key 没能写进磁盘：${e.message}（${e.code}）`;
  }
}

/** 测试连接的最近一次结果；草稿一改就作废，免得拿旧结果当新配置的结论 */
const aiProbeBusy = ref(false);
const aiProbeResult = ref<{ ok: boolean; title: string; detail?: string } | null>(null);

async function runAiProbe() {
  if (aiProbeBusy.value) return;
  aiProbeResult.value = null;
  // 先把草稿落盘：测试读的是磁盘上的 key，刚敲完还没失焦时不能拿旧 key 去测
  await saveAi();
  aiProbeBusy.value = true;
  try {
    const got = await probeAiConfig(aiDraft.value);
    aiProbeResult.value = {
      ok: true,
      title: `连接成功（${got.ms} ms）`,
      detail: got.reply ? `模型回复：${got.reply}` : undefined,
    };
  } catch (err) {
    aiProbeResult.value = {
      ok: false,
      title: "连接失败",
      detail: err instanceof Error ? err.message : String(err),
    };
  } finally {
    aiProbeBusy.value = false;
  }
}

watch(
  aiDraft,
  () => {
    aiProbeResult.value = null;
  },
  { deep: true },
);

function setAi(field: keyof AiConfig, value: string) {
  aiDraft.value = { ...aiDraft.value, [field]: value };
  if (aiTimer !== undefined) clearTimeout(aiTimer);
  aiTimer = setTimeout(saveAi, AI_SAVE_DELAY_MS);
}

/**
 * diff 预算档位。
 *
 * 按"模型的上下文长度"分档，而不是让用户自己填数字：没人愿意为了调一个提示词
 * 先去做 token 换算。数字仍然写在标签上，是因为它直接决定"一次能看到多少行改动"，
 * 这个量级用户是能感知的。
 */
const BUDGET_OPTIONS = [
  { label: "8000 · 8k 上下文的本地小模型", value: 8_000 },
  { label: "12000 · 默认，通用", value: 12_000 },
  { label: "24000 · 16k ~ 32k 上下文", value: 24_000 },
  { label: "40000 · 32k 以上", value: 40_000 },
  { label: "80000 · 128k 上下文", value: 80_000 },
];

function setAiBudget(value: number) {
  aiDraft.value = { ...aiDraft.value, diffBudget: value };
  if (aiTimer !== undefined) clearTimeout(aiTimer);
  aiTimer = setTimeout(saveAi, AI_SAVE_DELAY_MS);
}

/** 重置前先丢掉挂起的 AI 草稿，否则 400ms 后它会把刚写回的默认值又盖掉 */
function resetPrefs() {
  if (aiTimer !== undefined) {
    clearTimeout(aiTimer);
    aiTimer = undefined;
  }
  void prefsStore.reset();
}

const aiIssue = computed(() => (prefs.value ? validateConfig(aiDraft.value) : null));

/** 后端把 key 存在偏好文件的同级（`store/prefs.rs` 的 `key_path`），没有单独的 IPC 可问 */
const aiKeyPath = computed(() => {
  const p = prefsStore.path;
  if (!p) return "";
  const cut = Math.max(p.lastIndexOf("/"), p.lastIndexOf("\\"));
  return cut < 0 ? ".ai_key" : `${p.slice(0, cut + 1)}.ai_key`;
});

/* ---------------- AI 用量统计 ---------------- */

const usageRecords = ref<AiUsageRecord[]>([]);
/** 全部历史累计（来自后端；明细超过上限被裁剪后累计也不缩水） */
const usageTotals = ref<AiUsageTotals | null>(null);
const usageLoading = ref(false);
const usageClearing = ref(false);
const usageExporting = ref(false);
const usageCopied = ref(false);
const usageError = ref<string | null>(null);
const usageNotice = ref<string | null>(null);
const usageWriteWarn = ref<string | null>(null);
const usageShowAll = ref(false);
/** 定时推进的"当前时间"：跨零点时「今日」窗口才会自己翻页 */
const usageNow = ref(Date.now());
let usageClockTimer: ReturnType<typeof setInterval> | undefined;
let usageNoticeTimer: ReturnType<typeof setTimeout> | undefined;
/** 读取序号：快速切页/清空时，慢的旧响应不能覆盖新状态 */
let usageSeq = 0;

async function loadUsage() {
  const seq = ++usageSeq;
  usageLoading.value = true;
  usageError.value = null;
  try {
    const [records, totals] = await Promise.all([aiUsageList(), aiUsageTotals()]);
    if (seq !== usageSeq) return;
    usageRecords.value = records;
    usageTotals.value = totals;
    usageWriteWarn.value = getUsageWriteError();
    usageNow.value = Date.now();
  } catch (err) {
    if (seq !== usageSeq) return;
    usageError.value = `读取用量失败：${wrapError(err).message}`;
  } finally {
    if (seq === usageSeq) usageLoading.value = false;
  }
}

watch(
  activeKey,
  (key) => {
    if (key === "ai") void loadUsage();
  },
  { immediate: true },
);

function showUsageNotice(text: string) {
  usageNotice.value = text;
  if (usageNoticeTimer !== undefined) clearTimeout(usageNoticeTimer);
  usageNoticeTimer = setTimeout(() => {
    usageNotice.value = null;
    usageCopied.value = false;
  }, 3000);
}

async function clearUsage() {
  if (usageClearing.value) return;
  // 作废还在路上的读取：清空后不能被旧响应把列表又填回来
  usageSeq += 1;
  usageLoading.value = false;
  usageClearing.value = true;
  usageError.value = null;
  try {
    await aiUsageClear();
    usageRecords.value = [];
    usageTotals.value = null;
    usageShowAll.value = false;
    showUsageNotice("已清空本机用量记录");
  } catch (err) {
    usageError.value = `清空用量失败：${wrapError(err).message}`;
  } finally {
    usageClearing.value = false;
  }
}

function dismissUsageWarn() {
  dismissUsageWriteError();
  usageWriteWarn.value = null;
}

const USAGE_PURPOSE_LABELS: Record<AiUsagePurpose, string> = {
  commit: "提交信息",
  split: "拆分分组",
  release: "发布说明",
};

function purposeLabel(purpose: string): string {
  return USAGE_PURPOSE_LABELS[purpose as AiUsagePurpose] ?? (purpose || "其它");
}

/** token 数展示：上万后缩写成 k/M，完整数字放 title 里 */
function formatTokens(n: number): string {
  // 999_950 起 k 四舍五入后会变成 "1000.0k"，提前进位到 M 显示成 1.00M
  if (n >= 999_950) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 10_000) return `${(n / 1000).toFixed(1)}k`;
  return n.toLocaleString("zh-CN");
}

/**
 * 单价（每百万 token）只影响前端的费用估算，不必落进偏好文件：
 * 存 localStorage，货币单位随用户自己填，界面只显示 ≈ 数值。
 * 结构是 `{ default, models }`；老版本的 `{ input, output }` 读进来当默认单价。
 */
const PRICE_KEY = "git-tidy:ai-usage-price";

interface PricePair {
  input: string;
  output: string;
}

interface PriceStore {
  default: PricePair;
  models: Record<string, PricePair>;
}

function normalizePricePair(raw: unknown): PricePair {
  const obj = (raw && typeof raw === "object" ? raw : {}) as { input?: unknown; output?: unknown };
  return {
    input: typeof obj.input === "string" ? obj.input : "",
    output: typeof obj.output === "string" ? obj.output : "",
  };
}

function readPriceStore(): PriceStore {
  const empty: PriceStore = { default: { input: "", output: "" }, models: {} };
  try {
    const raw = JSON.parse(localStorage.getItem(PRICE_KEY) ?? "null") as Record<string, unknown> | null;
    if (!raw || typeof raw !== "object") return empty;
    // 老格式 { input, output }：当默认单价继续用
    if ("input" in raw || "output" in raw) {
      return { default: normalizePricePair(raw), models: {} };
    }
    const models: Record<string, PricePair> = {};
    const rawModels = raw.models;
    if (rawModels && typeof rawModels === "object") {
      for (const [model, pair] of Object.entries(rawModels as Record<string, unknown>)) {
        models[model] = normalizePricePair(pair);
      }
    }
    return { default: normalizePricePair(raw.default), models };
  } catch {
    return empty;
  }
}

const priceStore = ref<PriceStore>(readPriceStore());

watch(
  priceStore,
  (value) => {
    try {
      // 两格都空的模型条目不存，读回来会沿用默认单价
      const models: Record<string, PricePair> = {};
      for (const [model, pair] of Object.entries(value.models)) {
        if (pair.input.trim() || pair.output.trim()) models[model] = pair;
      }
      localStorage.setItem(PRICE_KEY, JSON.stringify({ default: value.default, models }));
    } catch {
      // 配额满 / 禁用存储：单价只是本页的估算辅助，存不下就算了
    }
  },
  { deep: true },
);

function priceNumber(raw: string): number | null {
  const text = raw.trim();
  if (!text) return null;
  const n = Number(text);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

/** 填了内容但不是合法数字（负数 / 字母 / 溢出）：输入框标红，不静默当空白 */
function priceInvalid(raw: string): boolean {
  return raw.trim() !== "" && priceNumber(raw) === null;
}

function priceStatus(raw: string): "error" | undefined {
  return priceInvalid(raw) ? "error" : undefined;
}

interface PriceNumbers {
  input: number | null;
  output: number | null;
  /** 有填了文本但不是合法数字的格子：整条单价不可用，不能把非法值当 0 算 */
  invalid: boolean;
}

/**
 * 模型自己的单价优先，按字段回退：只填了输出时输入仍沿用默认单价，不会按 0 算。
 * 任一格填了非法值（如 abc）时该字段不回退默认，整条单价标记为 invalid（不计费）。
 */
function priceForModel(model: string): PriceNumbers {
  const pair = priceStore.value.models[model];
  const def = priceStore.value.default;
  const pick = (ownRaw: string, defRaw: string): { value: number | null; invalid: boolean } => {
    const raw = ownRaw.trim() !== "" ? ownRaw : defRaw;
    if (raw.trim() === "") return { value: null, invalid: false };
    const value = priceNumber(raw);
    return { value, invalid: value === null };
  };
  const input = pick(pair?.input ?? "", def.input);
  const output = pick(pair?.output ?? "", def.output);
  return {
    input: input.value,
    output: output.value,
    invalid: input.invalid || output.invalid,
  };
}

function costOf(promptTokens: number, completionTokens: number, price: PriceNumbers): number | null {
  if (price.invalid) return null;
  if (price.input === null && price.output === null) return null;
  return (
    (promptTokens / 1_000_000) * (price.input ?? 0) +
    (completionTokens / 1_000_000) * (price.output ?? 0)
  );
}

function setModelPrice(model: string, field: keyof PricePair, value: string) {
  const current = priceStore.value.models[model] ?? { input: "", output: "" };
  priceStore.value.models[model] = { ...current, [field]: value };
}

function hasModelPrice(model: string): boolean {
  // 按"有没有填文本"判断：填了非法值（如 abc）也要能一键清空，不能因为解析失败就藏掉按钮
  const pair = priceStore.value.models[model];
  return !!pair && (pair.input.trim() !== "" || pair.output.trim() !== "");
}

function removeModelPrice(model: string) {
  delete priceStore.value.models[model];
}

const hasAnyPrice = computed(() => {
  if (priceStore.value.default.input.trim() || priceStore.value.default.output.trim()) return true;
  return Object.values(priceStore.value.models).some(
    (pair) => pair.input.trim() !== "" || pair.output.trim() !== "",
  );
});

function clearAllPrices() {
  priceStore.value = { default: { input: "", output: "" }, models: {} };
}

/** 出现过请求的模型 + 已经填过单价的模型，供分模型单价行使用 */
const usageModelOptions = computed(() => {
  const names = new Set<string>();
  for (const record of usageRecords.value) {
    if (record.model) names.add(record.model);
  }
  if (usageTotals.value) {
    for (const name of Object.keys(usageTotals.value.byModel)) {
      if (name) names.add(name);
    }
  }
  for (const name of Object.keys(priceStore.value.models)) {
    if (name) names.add(name);
  }
  return [...names].sort((a, b) => a.localeCompare(b));
});

const USAGE_RECENT_PREVIEW = 10;

interface UsageSummary {
  requests: number;
  failed: number;
  estimated: number;
  promptTokens: number;
  completionTokens: number;
  cost: number | null;
  unpriced: number;
}

function emptySummary(): UsageSummary {
  return {
    requests: 0,
    failed: 0,
    estimated: 0,
    promptTokens: 0,
    completionTokens: 0,
    cost: null,
    unpriced: 0,
  };
}

function summarizeUsage(records: AiUsageRecord[]): UsageSummary {
  const out = emptySummary();
  for (const record of records) {
    out.requests += 1;
    if (!record.ok) out.failed += 1;
    // 失败且服务端没给 usage 的请求不消耗 token；billed 的失败请求按服务端 usage 计
    if (!record.ok && !record.billed) continue;
    if (record.estimated) out.estimated += 1;
    out.promptTokens += record.promptTokens;
    out.completionTokens += record.completionTokens;
    const price = priceForModel(record.model);
    const part = costOf(record.promptTokens, record.completionTokens, price);
    if (part === null) out.unpriced += 1;
    else out.cost = (out.cost ?? 0) + part;
  }
  return out;
}

/** 后端累计结构（总计 / 单日 / 全部历史）都转成同一份摘要，费用按模型分桶分别算 */
function summaryFromTotals(totals: AiUsageTotals): UsageSummary {
  const out = emptySummary();
  out.requests = totals.requests;
  out.failed = totals.failed;
  out.estimated = totals.estimated;
  out.promptTokens = totals.promptTokens;
  out.completionTokens = totals.completionTokens;
  for (const [model, bucket] of Object.entries(totals.byModel)) {
    const tokens = bucket.promptTokens + bucket.completionTokens;
    if (tokens === 0) continue;
    const part = costOf(bucket.promptTokens, bucket.completionTokens, priceForModel(model));
    if (part === null) {
      // 成功请求与已计费的失败请求都消耗了 token，按"消耗了 token 的请求数"提示未计价
      const okRequests = Math.max(0, bucket.requests - bucket.failed);
      out.unpriced += okRequests + (bucket.billed ?? 0);
    } else {
      out.cost = (out.cost ?? 0) + part;
    }
  }
  return out;
}

function mergeSummary(a: UsageSummary, b: UsageSummary): UsageSummary {
  return {
    requests: a.requests + b.requests,
    failed: a.failed + b.failed,
    estimated: a.estimated + b.estimated,
    promptTokens: a.promptTokens + b.promptTokens,
    completionTokens: a.completionTokens + b.completionTokens,
    cost: a.cost === null ? b.cost : b.cost === null ? a.cost : a.cost + b.cost,
    unpriced: a.unpriced + b.unpriced,
  };
}

function usageDayKey(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** 以今天为最后一天，往前数 count 个本地日历日（含今天） */
function usageWindow(count: number, today: Date): { keys: string[]; fromTs: number } {
  const start = new Date(today);
  start.setDate(start.getDate() - (count - 1));
  const keys: string[] = [];
  for (let i = 0; i < count; i += 1) {
    const d = new Date(start);
    d.setDate(start.getDate() + i);
    keys.push(usageDayKey(d));
  }
  return { keys, fromTs: start.getTime() };
}

const usagePeriods = computed(() => {
  const today = new Date(usageNow.value);
  today.setHours(0, 0, 0, 0);
  const records = usageRecords.value;
  const totals = usageTotals.value;
  const byDay = totals?.byDay ?? {};

  /**
   * 周期统计走后端按天分桶（不受明细 2000 条上限影响）。
   * 按天汇总上线前的旧明细没有 day 字段，它们不在 byDay 里，按时间单独补进来，不会重复算。
   */
  const windowSummary = (count: number): UsageSummary => {
    const { keys, fromTs } = usageWindow(count, today);
    if (!totals) return summarizeUsage(records.filter((record) => record.ts >= fromTs));
    let acc = emptySummary();
    for (const key of keys) {
      const day = byDay[key];
      if (day) acc = mergeSummary(acc, summaryFromTotals(day));
    }
    const legacy = records.filter((record) => !record.day && record.ts >= fromTs);
    if (legacy.length) acc = mergeSummary(acc, summarizeUsage(legacy));
    return acc;
  };

  return [
    { key: "today", label: "今日", ...windowSummary(1) },
    { key: "week", label: "近 7 天", ...windowSummary(7) },
    { key: "month", label: "近 30 天", ...windowSummary(30) },
    {
      key: "all",
      label: "累计",
      ...(totals ? summaryFromTotals(totals) : summarizeUsage(records)),
    },
  ];
});

/** 近 7 天柱条最高像素：容器高 38，留一点余量给空桶的 2px 短条 */
const TREND_BAR_MAX_PX = 36;

const usageDailyTrend = computed(() => {
  const today = new Date(usageNow.value);
  today.setHours(0, 0, 0, 0);
  const todayKey = usageDayKey(today);
  const { keys } = usageWindow(7, today);
  const byDay = usageTotals.value?.byDay ?? {};
  const rows = keys.map((key) => {
    let summary = byDay[key] ? summaryFromTotals(byDay[key]) : emptySummary();
    // 按天汇总上线前的旧明细没有 day 字段，按时间补进来（与周期统计同一口径）
    const legacy = usageRecords.value.filter(
      (record) => !record.day && usageDayKey(new Date(record.ts)) === key,
    );
    if (legacy.length) summary = mergeSummary(summary, summarizeUsage(legacy));
    const tokens = summary.promptTokens + summary.completionTokens;
    return {
      key,
      label: key === todayKey ? "今天" : key.slice(5),
      isToday: key === todayKey,
      requests: summary.requests,
      tokens,
      title: `${key}：${summary.requests} 次，输入 ${summary.promptTokens.toLocaleString("zh-CN")} · 输出 ${summary.completionTokens.toLocaleString("zh-CN")} token${summary.cost !== null ? `，≈ ${formatCost(summary.cost)}` : ""}`,
    };
  });
  const maxTokens = Math.max(0, ...rows.map((row) => row.tokens));
  return rows.map((row) => ({
    ...row,
    height:
      row.tokens > 0 && maxTokens > 0
        ? `${Math.max(2, Math.round((row.tokens / maxTokens) * TREND_BAR_MAX_PX))}px`
        : "2px",
  }));
});

const usageByPurpose = computed(() => {
  const totals = usageTotals.value;
  if (totals) {
    return Object.entries(totals.byPurpose)
      .map(([key, bucket]) => ({
        key,
        label: purposeLabel(key),
        requests: bucket.requests,
        failed: bucket.failed,
        tokens: bucket.promptTokens + bucket.completionTokens,
      }))
      .sort((a, b) => b.requests - a.requests || a.key.localeCompare(b.key));
  }
  const buckets = new Map<
    string,
    { key: string; label: string; requests: number; failed: number; tokens: number }
  >();
  for (const record of usageRecords.value) {
    const key = record.purpose || "other";
    const bucket = buckets.get(key) ?? {
      key,
      label: purposeLabel(key),
      requests: 0,
      failed: 0,
      tokens: 0,
    };
    bucket.requests += 1;
    if (!record.ok) bucket.failed += 1;
    if (record.ok || record.billed) {
      bucket.tokens += record.promptTokens + record.completionTokens;
    }
    buckets.set(key, bucket);
  }
  return [...buckets.values()].sort((a, b) => b.requests - a.requests);
});

const usageByModel = computed(() => {
  const totals = usageTotals.value;
  const rows: {
    model: string;
    rawModel: string;
    requests: number;
    failed: number;
    promptTokens: number;
    completionTokens: number;
  }[] = [];
  if (totals) {
    for (const [rawModel, bucket] of Object.entries(totals.byModel)) {
      rows.push({
        model: rawModel || "（未填模型名）",
        rawModel,
        requests: bucket.requests,
        failed: bucket.failed,
        promptTokens: bucket.promptTokens,
        completionTokens: bucket.completionTokens,
      });
    }
  } else {
    const buckets = new Map<string, (typeof rows)[number]>();
    for (const record of usageRecords.value) {
      const rawModel = record.model;
      const bucket = buckets.get(rawModel) ?? {
        model: rawModel || "（未填模型名）",
        rawModel,
        requests: 0,
        failed: 0,
        promptTokens: 0,
        completionTokens: 0,
      };
      bucket.requests += 1;
      if (!record.ok) bucket.failed += 1;
      if (record.ok || record.billed) {
        bucket.promptTokens += record.promptTokens;
        bucket.completionTokens += record.completionTokens;
      }
      buckets.set(rawModel, bucket);
    }
    rows.push(...buckets.values());
  }
  return rows
    .map((row) => ({
      ...row,
      tokens: row.promptTokens + row.completionTokens,
      cost: costOf(row.promptTokens, row.completionTokens, priceForModel(row.rawModel)),
    }))
    .sort((a, b) => b.tokens - a.tokens || b.requests - a.requests);
});

const usageRecent = computed(() => {
  const all = [...usageRecords.value].reverse();
  return usageShowAll.value ? all : all.slice(0, USAGE_RECENT_PREVIEW);
});

function formatCost(value: number): string {
  if (value === 0) return "0";
  // 极小的非零费用不能四舍五入成 0，否则看起来像免费
  if (value < 0.0001) return "<0.0001";
  if (value < 0.01) return value.toFixed(4);
  if (value < 1) return value.toFixed(3);
  return value.toFixed(2);
}

function formatDuration(ms: number): string {
  return ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;
}

function formatUsageTime(ts: number): string {
  const d = new Date(ts);
  const now = new Date(usageNow.value);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  return sameDay ? `${hh}:${mm}` : `${d.getMonth() + 1}-${d.getDate()} ${hh}:${mm}`;
}

function formatUsageDateTime(ts: number): string {
  const d = new Date(ts);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function recordTokens(record: AiUsageRecord): string {
  if (!record.ok && !record.billed) return "—";
  const total = record.promptTokens + record.completionTokens;
  return `${record.estimated ? "≈" : ""}${formatTokens(total)}`;
}

function recordTokensTitle(record: AiUsageRecord): string {
  if (!record.ok && !record.billed) return "失败请求不计 token";
  const base = `输入 ${record.promptTokens.toLocaleString("zh-CN")} · 输出 ${record.completionTokens.toLocaleString("zh-CN")} token${record.estimated ? "（估算）" : ""}`;
  return record.ok ? base : `服务端已返回 usage，token 仍计入（${base}）`;
}

function recordTitle(record: AiUsageRecord): string {
  const lines = [recordTokensTitle(record)];
  lines.push(`端点：${record.endpointHost || "（未记录）"}`);
  if (!record.ok && record.error) lines.push(`错误：${record.error}`);
  return lines.join("\n");
}

function csvCell(value: unknown): string {
  const text = value === null || value === undefined ? "" : String(value);
  return /[",\r\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
}

function buildUsageCsv(): string {
  const header = [
    "时间",
    "用途",
    "模型",
    "端点",
    "输入token",
    "输出token",
    "估算",
    "耗时ms",
    "结果",
    "费用估算",
    "错误",
  ];
  const rows = usageRecords.value.map((record) => {
    const cost =
      record.ok || record.billed
        ? costOf(record.promptTokens, record.completionTokens, priceForModel(record.model))
        : null;
    const status = record.ok ? "成功" : record.billed ? "失败（已计费）" : "失败";
    return [
      formatUsageDateTime(record.ts),
      purposeLabel(record.purpose),
      record.model,
      record.endpointHost,
      record.promptTokens,
      record.completionTokens,
      record.estimated ? "是" : "否",
      record.durationMs,
      status,
      cost === null ? "" : formatCost(cost),
      record.error ?? "",
    ];
  });
  const lines = [header, ...rows].map((row) => row.map(csvCell).join(","));
  // 明细只保留最近 2000 条，累计与周期统计来自后端按天/历史汇总，一并附在文件尾部
  lines.push("");
  lines.push(["汇总范围", "请求次数", "失败次数", "输入token", "输出token", "估算费用"].map(csvCell).join(","));
  for (const period of usagePeriods.value) {
    lines.push(
      [
        period.label,
        period.requests,
        period.failed,
        period.promptTokens,
        period.completionTokens,
        period.cost === null ? "" : formatCost(period.cost),
      ]
        .map(csvCell)
        .join(","),
    );
  }
  return lines.join("\r\n");
}

async function copyUsageCsv() {
  if (!usageRecords.value.length) return;
  usageError.value = null;
  try {
    await navigator.clipboard.writeText(buildUsageCsv());
    usageCopied.value = true;
    showUsageNotice(`已复制 ${usageRecords.value.length} 条记录的 CSV`);
  } catch (err) {
    usageError.value = `复制 CSV 失败：${wrapError(err).message}`;
  }
}

function usageCsvFileName(): string {
  const d = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  return `ai-usage-${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}.csv`;
}

async function exportUsageCsv() {
  if (!usageRecords.value.length || usageExporting.value) return;
  // 先置忙再弹保存框：对话框打开期间连点不会弹出多个；内容也在点击时定格
  usageExporting.value = true;
  usageError.value = null;
  const content = `\ufeff${buildUsageCsv()}`;
  try {
    const picked = await save({
      defaultPath: usageCsvFileName(),
      filters: [{ name: "CSV", extensions: ["csv"] }],
    });
    if (!picked) return;
    await aiUsageExport(picked, content);
    showUsageNotice(`已导出到 ${picked}`);
  } catch (err) {
    usageError.value = `导出 CSV 失败：${wrapError(err).message}`;
  } finally {
    usageExporting.value = false;
  }
}

function tickUsageClock() {
  usageNow.value = Date.now();
  // 停在设置页时，别的页面在途请求写用量失败不会触发 loadUsage；
  // 这里顺手同步一次警告状态（后续写成功会自动清掉），不用等用户手动刷新
  if (activeKey.value === "ai") {
    const warn = getUsageWriteError();
    if (warn !== usageWriteWarn.value) usageWriteWarn.value = warn;
  }
}

const storage = ref<StorageInfo | null>(null);
const storageError = ref<string | null>(null);
const storageBusy = ref(false);
/** 改完给的回执：写进去了、以及"要重启"这件事必须说出来 */
const storageNotice = ref<string | null>(null);
const STORAGE_SOURCE_LABEL: Record<StorageSource, string> = {
  default: "默认位置",
  portable: "便携模式",
  config: "设置页指定",
  env: "环境变量指定",
  arg: "启动参数指定",
};

async function loadStorage() {
  try {
    storage.value = await storageInfo();
  } catch (err) {
    const e = wrapError(err);
    storageError.value = `读取存储位置失败：${e.message}（${e.code}）`;
  }
}

/**
 * 选一个新目录当存储根。只写"下次启动用哪儿"——**不搬旧数据**：
 * 索引库正被 sqlite 占着，边跑边拷会拷出半截文件，不如让人关掉应用手动复制。
 */
async function pickDataDir() {
  // dialog 的重载在 `directory + multiple:false` 下会把返回类型退化成数组分支，
  // 所以这里两种形状都接下来，不硬转——真拿到数组时不能把数组当成路径发过去
  const picked = (await open({
    title: "选择数据目录",
    directory: true,
    multiple: false,
  } as const)) as string | string[] | null;
  const dir = typeof picked === "string" ? picked : Array.isArray(picked) ? picked[0] : null;
  if (!dir) return;
  storageBusy.value = true;
  storageNotice.value = null;
  storageError.value = null;
  try {
    await storageSetDataDir(picked as string);
    storageNotice.value = `已设为 ${picked}。重启 git-tidy 后生效；旧数据不会自动迁移，要保留请先关掉应用把原目录复制过去。`;
  } catch (err) {
    const e = wrapError(err);
    storageError.value = `设置存储位置失败：${e.message}（${e.code}）`;
  } finally {
    storageBusy.value = false;
  }
}

/** 清掉设置页那份指定，回到便携标记 / 系统默认。同样重启后生效 */
async function resetDataDir() {
  storageBusy.value = true;
  storageNotice.value = null;
  storageError.value = null;
  try {
    await storageClearDataDir();
    storageNotice.value = "已清除，重启 git-tidy 后回到便携标记或系统默认位置。";
  } catch (err) {
    const e = wrapError(err);
    storageError.value = `清除存储位置失败：${e.message}（${e.code}）`;
  } finally {
    storageBusy.value = false;
  }
}

onMounted(async () => {
  // App 启动时已经读过偏好；这里只在缺失时补读，避免和落盘队列抢同一份文件
  if (!prefsStore.prefs) await prefsStore.load();
  try {
    aiDraft.value = { ...aiDraft.value, apiKey: await aiApiKeyGet() };
  } catch {
    // 读不到就用空串，用户重新填一次即可
  }
  void ensureReleasesPage();
  void loadStorage();
  void loadSshConfigPath();
  // 跨零点时「今日」统计要自己翻页：每分钟与窗口重新获得焦点时推进一次当前时间
  tickUsageClock();
  usageClockTimer = setInterval(tickUsageClock, 60_000);
  window.addEventListener("focus", tickUsageClock);
  document.addEventListener("visibilitychange", tickUsageClock);
});

onBeforeUnmount(() => {
  if (aiTimer !== undefined) saveAi();
  if (usageClockTimer !== undefined) clearInterval(usageClockTimer);
  if (usageNoticeTimer !== undefined) clearTimeout(usageNoticeTimer);
  window.removeEventListener("focus", tickUsageClock);
  document.removeEventListener("visibilitychange", tickUsageClock);
});
</script>

<template>
  <div class="settings-page">
    <aside class="settings-side">
      <button class="back" type="button" @click="backToApp">
        <n-icon :component="ArrowLeft" size="15" />
        <span>返回应用</span>
      </button>

      <n-input v-model:value="query" class="search" size="small" clearable placeholder="搜索设置...">
        <template #prefix>
          <n-icon :component="Search" size="14" />
        </template>
      </n-input>

      <div class="side-scroll">
        <div v-for="group in visibleGroups" :key="group.title" class="nav-group">
          <div class="nav-group-title">{{ group.title }}</div>
          <button
            v-for="item in group.items"
            :key="item.key"
            class="side-item"
            :class="{ active: activeKey === item.key }"
            type="button"
            @click="activeKey = item.key"
          >
            <n-icon :component="item.icon" size="15" />
            <span>{{ item.label }}</span>
          </button>
        </div>
        <div v-if="!hasResults" class="nav-empty">没有匹配的设置项</div>
      </div>
    </aside>

    <div class="settings-main">
      <div ref="scrollEl" class="settings-scroll">
        <div v-if="query.trim() && !hasResults" class="empty-state">
          没有找到与「{{ query.trim() }}」匹配的设置
        </div>

        <div v-else class="settings-column">
          <header class="page-head">
            <h1>{{ activeSection.label }}</h1>
            <p>{{ activeSection.desc }}</p>
          </header>

          <n-alert
            v-if="prefsStore.error"
            class="prefs-error"
            type="error"
            :title="prefsStore.error.message"
          >
            <div>错误码：{{ prefsStore.error.code }}</div>
          </n-alert>

          <!-- 通用 -->
          <template v-if="activeKey === 'general'">
            <section class="card">
              <div class="card-title">拉取</div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">拉取策略</div>
                  <div class="row-desc">
                    默认是"只快进"：远端有本地没有的提交就停下来问，不自动制造合并提交。
                  </div>
                </div>
                <div class="row-control">
                  <n-select
                    :value="prefs?.pullStrategy ?? 'ff_only'"
                    :options="pullOptions"
                    size="small"
                    style="width: 220px"
                    :disabled="!prefs"
                    @update:value="setPull"
                  />
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">后台自动抓取</div>
                  <div class="row-desc">
                    打开仓库、窗口回到前台以及每隔一段时间静默执行 <code>git fetch</code>，
                    只更新远程跟踪引用，不改本地分支和工作区。历史页靠它看到远程新提交（和 IDEA 的后台抓取一样）。
                  </div>
                </div>
                <div class="row-control">
                  <n-switch
                    :value="prefs?.autoFetch ?? true"
                    size="small"
                    :disabled="!prefs"
                    @update:value="setAutoFetch"
                  />
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">抓取间隔</div>
                  <div class="row-desc">后台抓取的定时周期。手动「仅抓取」和窗口获焦时的抓取不受它限制。</div>
                </div>
                <div class="row-control">
                  <n-select
                    :value="prefs?.fetchIntervalMin ?? 5"
                    :options="fetchIntervalOptions"
                    size="small"
                    style="width: 160px"
                    :disabled="!prefs || !(prefs?.autoFetch ?? true)"
                    @update:value="setFetchInterval"
                  />
                </div>
              </div>
            </section>

            <section class="card">
              <div class="card-title">远程认证</div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">认证方式</div>
                  <div class="row-desc">
                    跟随系统时不动任何环境，git 照常用 ssh-agent 里已加载的钥匙、或 HTTPS 的凭据管理器。
                    指定私钥只影响本应用起的 git 进程，不改仓库配置。
                  </div>
                </div>
                <div class="row-control">
                  <n-select
                    :value="prefs?.ssh?.auth ?? 'system'"
                    :options="sshOptions"
                    size="small"
                    style="width: 280px"
                    :disabled="!prefs"
                    @update:value="setSshAuth"
                  />
                </div>
              </div>
              <div v-if="(prefs?.ssh?.auth ?? 'system') === 'key'" class="row">
                <div class="row-text">
                  <div class="row-label">私钥文件</div>
                  <div class="row-desc">
                    只记住这个路径，不复制私钥。带口令的私钥请先 <code>ssh-add</code> 到 ssh-agent——
                    应用是 GUI 进程，没有终端可以让你输口令。
                  </div>
                </div>
                <div class="row-control ssh-key">
                  <n-input
                    :value="prefs?.ssh?.keyPath ?? ''"
                    size="small"
                    placeholder="C:\Users\you\.ssh\id_ed25519"
                    @update:value="setSshKeyPath"
                  />
                  <n-button size="small" quaternary @click="pickKeyFile">选择…</n-button>
                </div>
              </div>
              <div v-if="(prefs?.ssh?.auth ?? 'system') === 'key'" class="row">
                <div class="row-text">
                  <div class="row-label">同时写入本机 ~/.ssh/config</div>
                  <div class="row-desc">
                    打开之后终端、IDE、其它 git 客户端访问这个主机也用这把钥匙——只影响这一台主机，
                    不会波及 gitee、公司 GitLab 等用别的钥匙的远端。关掉会整块撤掉。
                  </div>
                </div>
                <div class="row-control">
                  <n-switch
                    :value="prefs?.ssh?.syncSystem ?? false"
                    size="small"
                    :disabled="!prefs"
                    @update:value="setSshSync"
                  />
                </div>
              </div>
              <div v-if="(prefs?.ssh?.auth ?? 'system') === 'key' && (prefs?.ssh?.syncSystem ?? false)" class="row">
                <div class="row-text">
                  <div class="row-label">主机</div>
                  <div class="row-desc">
                    写进配置的 <code>Host</code> 段。可以粘 `git@github.com:org/repo.git` 这种整串，会自动取主机名。
                  </div>
                </div>
                <div class="row-control">
                  <n-input
                    :value="prefs?.ssh?.host ?? 'github.com'"
                    size="small"
                    style="width: 220px"
                    placeholder="github.com"
                    @update:value="setSshHost"
                  />
                </div>
              </div>
              <div v-if="(prefs?.ssh?.auth ?? 'system') === 'key' && (prefs?.ssh?.syncSystem ?? false)" class="card-note">
                会写进 <code class="path-inline">{{ sshConfigFile || '~/.ssh/config' }}</code>，内容包在
                <code># >>> git-tidy managed >>></code> 与
                <code># &lt;&lt;&lt; git-tidy managed &lt;&lt;&lt;</code> 之间；你自己手写的其它 Host 段一个字节都不会动。
                <span v-if="sshConfigError" class="warn">读不到路径：{{ sshConfigError }}</span>
              </div>

              <div class="row">
                <div class="row-text">
                  <div class="row-label">测试连接</div>
                  <div class="row-desc">
                    用当前已保存的配置只做一次认证，不碰任何仓库。先「保存即生效」——改完立刻按这个为准。
                  </div>
                </div>
                <div class="row-control ssh-key">
                  <n-input
                    v-model:value="probeHost"
                    size="small"
                    placeholder="github.com"
                    style="width: 150px"
                  />
                  <n-button size="small" :loading="probeBusy" @click="runSshProbe">测试</n-button>
                </div>
              </div>
              <n-alert
                v-if="probeResult"
                :type="probeResult.ok ? 'success' : 'error'"
                :title="probeResult.ok ? `连接成功（${probeResult.durationMs} ms）` : '连接失败'"
                class="probe-alert"
              >
                <pre class="probe-msg">{{ probeResult.message }}</pre>
              </n-alert>
              <n-alert v-else-if="probeError" type="error" :title="probeError" class="probe-alert" />
              <div class="card-note">
                github.com 的 443 端口在部分网络下不通，而 22 端口可能仍然可用——遇到
                <code>Failed to connect to github.com port 443</code> 时，把远端换成 SSH 地址就能绕开。
              </div>
            </section>

            <section class="card">
              <div class="card-title">外观</div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">主题</div>
                  <div class="row-desc">
                    月之亮面是浅色主题，月之暗面是深色主题，羊皮纸是偏黄的纸色底（长时间看代码不那么刺眼），跟随系统会自动切换。
                  </div>
                </div>
                <div class="row-control">
                  <n-select
                    :value="prefs?.theme ?? 'system'"
                    :options="themeOptions"
                    size="small"
                    style="width: 220px"
                    :disabled="!prefs"
                    @update:value="setTheme"
                  />
                </div>
              </div>
            </section>

            <section class="card">
              <div class="card-title">Git Flow 命名前缀</div>
              <div
                v-for="key in flowKeys"
                :key="key"
                class="row"
              >
                <div class="row-text">
                  <div class="row-label">{{ key }}</div>
                  <div class="row-desc">
                    生成示例：<code>{{ prefs?.flowPrefixes[key] ?? '' }}{{ key === "release" ? "1.2.0" : "示例" }}</code>
                  </div>
                </div>
                <div class="row-control">
                  <n-input
                    :value="prefs?.flowPrefixes[key] ?? ''"
                    size="small"
                    style="width: 220px"
                    :placeholder="key"
                    @update:value="(value: string) => setPrefix(key, value)"
                  />
                </div>
              </div>
              <div class="card-note">
                清空即不加前缀。Git Flow 是自组合的，不依赖系统里装了 git-flow。
              </div>
            </section>

            <section class="card">
              <div class="card-title">提交列表显示的列</div>
              <div v-for="option in columnOptions" :key="option.key" class="row">
                <div class="row-text">
                  <div class="row-label">{{ option.label }}</div>
                </div>
                <div class="row-control">
                  <n-switch
                    :value="prefs?.columns[option.key] ?? true"
                    size="small"
                    :disabled="!prefs"
                    @update:value="(value: boolean) => setColumn(option.key, value)"
                  />
                </div>
              </div>
              <div class="card-note">
                关掉只是不显示，数据还在——报告与 CHANGELOG 照样按它们统计。
              </div>
            </section>
          </template>

          <!-- 更新 -->
          <template v-else-if="activeKey === 'update'">
            <section class="card">
              <div class="card-title">更新</div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">启动时检查一次新版本</div>
                  <div class="row-desc">
                    关掉就完全不联网问版本。只查不装：发现新版只会告诉你，并把你领到 Releases 页。
                  </div>
                </div>
                <div class="row-control">
                  <n-switch
                    :value="prefs?.autoUpdate ?? true"
                    size="small"
                    :disabled="!prefs"
                    @update:value="setAutoUpdate"
                  />
                </div>
              </div>
              <div v-if="prefs?.ignoredUpdateVersion" class="row">
                <div class="row-text">
                  <div class="row-label">已忽略的版本</div>
                  <div class="row-desc">
                    v{{ prefs.ignoredUpdateVersion }} 不再在启动时提示；发布更新的版本时照常提示。手动检查不受影响。
                  </div>
                </div>
                <div class="row-control">
                  <n-button size="small" quaternary @click="restoreIgnoredUpdate">恢复提示</n-button>
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">手动检查</div>
                  <div class="row-desc">
                    <template v-if="currentVersion">当前版本 v{{ currentVersion }}。</template>
                    <template v-else>读取版本信息中…</template>
                  </div>
                </div>
                <div class="row-control">
                  <n-button size="small" :loading="updateBusy" @click="runUpdateCheck">
                    检查更新
                  </n-button>
                  <n-button size="small" quaternary :loading="updateBusy" @click="openReleases()">
                    打开发布页
                  </n-button>
                </div>
              </div>
              <div v-if="updateError || updateResult" class="result">
                <n-alert v-if="updateError" type="warning" :bordered="false">{{ updateError }}</n-alert>
                <n-alert
                  v-else-if="updateResult && (updateResult.available || updateResult.ignored)"
                  type="info"
                  :bordered="false"
                  :title="`发现新版本 v${updateResult.latest?.version}（当前 v${updateResult.current}${updateResult.ignored ? '，已忽略启动提示' : ''}）`"
                >
                  <div>{{ updateResult.latest?.name }}</div>
                  <div style="margin-top: 8px; display: flex; gap: 8px">
                    <n-button
                      size="small"
                      type="primary"
                      @click="openReleases(updateResult.latest?.url)"
                    >
                      去看看
                    </n-button>
                    <n-button
                      v-if="updateResult.ignored"
                      size="small"
                      quaternary
                      @click="restoreIgnoredUpdate"
                    >
                      恢复提示
                    </n-button>
                  </div>
                </n-alert>
                <div v-else-if="updateResult" class="muted">
                  已是最新（v{{ updateResult.current }}）。
                </div>
              </div>
            </section>
          </template>

          <!-- 快捷键 -->
          <template v-else-if="activeKey === 'shortcuts'">
            <section class="card">
              <div class="card-title">快捷键</div>
              <div v-for="bucket in grouped" :key="bucket.group" class="shortcut-group">
                <div class="group-label">{{ bucket.group }}</div>
                <table class="shortcut-table">
                  <tbody>
                    <tr v-for="row in bucket.rows" :key="row.keys">
                      <td class="keys">
                        <n-tag size="small" :bordered="false">{{ row.keys }}</n-tag>
                      </td>
                      <td>{{ row.label }}</td>
                      <td class="when">{{ row.when }}</td>
                    </tr>
                  </tbody>
                </table>
              </div>

              <div class="shortcut-group">
                <div class="group-label">主区页签直达</div>
                <table class="shortcut-table">
                  <tbody>
                    <tr v-for="tab in TAB_SHORTCUTS" :key="tab.key">
                      <td class="keys">
                        <n-tag size="small" :bordered="false">{{ tab.key }}</n-tag>
                      </td>
                      <td>切到「{{ tab.label }}」</td>
                      <td class="when"></td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </section>
          </template>

          <!-- 外部工具 -->
          <template v-else-if="activeKey === 'tools'">
            <section class="card">
              <div class="card-title">外部编辑器</div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">编辑器命令</div>
                  <div class="row-desc">
                    支持 <code>{file}</code>、<code>{line}</code>、<code>{col}</code> 三个占位符；
                    命令里没写 <code>{file}</code> 时，会把文件绝对路径追加为最后一个参数。
                    程序路径含空格时用引号包住，例如
                    <code>"C:\Program Files\Microsoft VS Code\Code.exe" --goto {file}:{line}:{col}</code>。
                  </div>
                </div>
                <div class="row-control wide tools-editor">
                  <n-select
                    size="small"
                    class="preset"
                    :value="editorPreset"
                    :options="editorPresetOptions"
                    :disabled="!prefs"
                    @update:value="pickEditorPreset"
                  />
                  <n-input
                    :value="toolDraft.editor"
                    size="small"
                    placeholder="code --goto {file}:{line}:{col}"
                    :disabled="!prefs"
                    @update:value="(value: string) => (toolDraft.editor = value)"
                    @blur="saveTool('editor')"
                  />
                </div>
              </div>
              <div class="card-note">
                填 <code>code</code> / <code>cursor</code> 即可：Windows 上它们通常是 .cmd 包装脚本，
                应用会自动找到同目录的 <code>.exe</code>；找不到时会把包装脚本的路径指出来，让你改成真正的 .exe。
                命令按独立参数启动，不经过 shell，路径会被安全地当作参数传过去。
                配置后，提交页差异栏、文件页、搜索结果与冲突文件都会出现「在编辑器中打开」。
              </div>
            </section>

            <section class="card">
              <div class="card-title">合并工具</div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">mergetool 工具名</div>
                  <div class="row-desc">
                    冲突文件标题上的「合并工具」按
                    <code>git mergetool --no-prompt --tool=&lt;名字&gt; -- &lt;文件&gt;</code> 启动。
                    留空则沿用本机 git 的 <code>merge.tool</code> 配置。常见值：
                    <code>vscode</code>、<code>meld</code>、<code>tortoisemerge</code>、<code>winmerge</code>、<code>kdiff3</code>。
                    只填工具名，不要带空格或路径。
                  </div>
                </div>
                <div class="row-control wide">
                  <n-input
                    :value="toolDraft.mergeTool"
                    size="small"
                    placeholder="留空沿用 git 的 merge.tool"
                    :disabled="!prefs"
                    @update:value="(value: string) => (toolDraft.mergeTool = value)"
                    @blur="saveTool('mergeTool')"
                  />
                </div>
              </div>
              <div class="card-note">
                合并工具是独立的图形窗口：调用会等到窗口关闭才返回，期间按钮保持加载中；关闭后应用会重新读取
                工作区与冲突清单。git 已把解决好的文件标成已解决，仍需你自己确认暂存与提交。
              </div>
            </section>
          </template>

          <!-- 提交签名 -->
          <template v-else-if="activeKey === 'sign'">
            <section class="card">
              <div class="card-title">当前仓库</div>
              <div v-if="signRepoId === null" class="card-note">
                先在左侧打开一个仓库，再配置它的提交签名。签名配置写在仓库自己的
                <code>.git/config</code> 里，不跟着这台机器走。
              </div>
              <template v-else>
                <div class="row">
                  <div class="row-text">
                    <div class="row-label">启用提交签名</div>
                    <div class="row-desc">
                      写入 <code>commit.gpgsign = true</code>。启用后，提交页的普通提交与拆分提交都会调用 git
                      签名；密钥或代理没配好时 git 会直接拒绝提交，不会生成未签名提交。
                    </div>
                  </div>
                  <div class="row-control">
                    <n-switch
                      :value="signDraft.enabled"
                      @update:value="(value: boolean) => (signDraft.enabled = value)"
                    />
                  </div>
                </div>
                <div class="row">
                  <div class="row-text">
                    <div class="row-label">签名格式</div>
                    <div class="row-desc">对应 <code>gpg.format</code>。</div>
                  </div>
                  <div class="row-control wide">
                    <n-select
                      :value="signDraft.format"
                      :options="SIGN_FORMAT_OPTIONS"
                      size="small"
                      @update:value="(value: string) => (signDraft.format = value)"
                    />
                  </div>
                </div>
                <div class="row">
                  <div class="row-text">
                    <div class="row-label">签名密钥</div>
                    <div class="row-desc">
                      对应 <code>user.signingkey</code>。留空沿用 git 的默认密钥；清空已有值并保存会移除这项配置。
                    </div>
                  </div>
                  <div class="row-control wide">
                    <n-input
                      :value="signDraft.key"
                      size="small"
                      placeholder="留空使用 git 默认密钥"
                      @update:value="(value: string) => (signDraft.key = value)"
                    />
                  </div>
                </div>
                <div class="row">
                  <div class="row-text" />
                  <div class="row-control">
                    <n-button size="small" type="primary" :loading="signBusy" @click="saveSign">
                      保存签名配置
                    </n-button>
                  </div>
                </div>
                <n-alert v-if="signError" type="error" :bordered="false">{{ signError }}</n-alert>
              </template>
              <div class="card-note">
                本机工具：<code>gpg</code> {{ signState?.gpgAvailable ? "可用" : "未检测到" }}，
                <code>ssh-keygen</code> {{ signState?.sshAvailable ? "可用" : "未检测到" }}。
                SSH 签名要验签，还需配置 <code>gpg.ssh.allowedSignersFile</code>
                {{ signState?.allowedSigners ? `（当前：${signState.allowedSigners}）` : "（当前未设置）" }}。
                历史页会显示每条提交的签名徽标，点开可看 <code>git verify-commit</code> 的验签详情。
              </div>
            </section>
          </template>

          <!-- AI 模型 -->
          <template v-else-if="activeKey === 'ai'">
            <section class="card">
              <div class="card-title">接入</div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">Base URL</div>
                  <div class="row-desc">
                    填到 <code>/v1</code> 即可，<code>/chat/completions</code> 会自动补上。
                  </div>
                </div>
                <div class="row-control wide">
                  <n-input
                    :value="aiDraft.endpoint"
                    size="small"
                    placeholder="https://api.openai.com/v1"
                    :disabled="!prefs"
                    @update:value="(value: string) => setAi('endpoint', value)"
                    @blur="saveAi"
                  />
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">API Key</div>
                  <div class="row-desc">
                    只保存在本机的 <code>.ai_key</code> 文件里，随请求发给你填写的端点。
                  </div>
                </div>
                <div class="row-control wide">
                  <n-input
                    :value="aiDraft.apiKey"
                    size="small"
                    type="password"
                    show-password-on="click"
                    placeholder="sk-..."
                    :disabled="!prefs"
                    @update:value="(value: string) => setAi('apiKey', value)"
                    @blur="saveAi"
                  />
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">模型</div>
                  <div class="row-desc">这个端点上用来起草提交信息的模型名。</div>
                </div>
                <div class="row-control wide">
                  <n-input
                    :value="aiDraft.model"
                    size="small"
                    placeholder="gpt-4o-mini / deepseek-chat / qwen-..."
                    :disabled="!prefs"
                    @update:value="(value: string) => setAi('model', value)"
                    @blur="saveAi"
                  />
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">diff 预算</div>
                  <div class="row-desc">
                    一次最多把多少字符的改动发给模型。超出时按文件、按 hunk 压缩，并给被截断的
                    文件附上「关键行」，不会整份丢掉。上下文越长可以给得越大。
                  </div>
                </div>
                <div class="row-control wide">
                  <n-select
                    size="small"
                    :value="aiDraft.diffBudget"
                    :options="BUDGET_OPTIONS"
                    :disabled="!prefs"
                    @update:value="setAiBudget"
                  />
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">测试连接</div>
                  <div class="row-desc">
                    发一条最小请求，验证地址、Key 与模型名是否都通；不计入用量统计。
                  </div>
                </div>
                <div class="row-control wide">
                  <n-button
                    size="small"
                    :loading="aiProbeBusy"
                    :disabled="!prefs"
                    @click="runAiProbe"
                  >
                    测试连接
                  </n-button>
                </div>
              </div>
              <n-alert
                v-if="aiProbeResult"
                :type="aiProbeResult.ok ? 'success' : 'error'"
                :bordered="false"
                :title="aiProbeResult.title"
                class="probe-alert"
              >
                <pre v-if="aiProbeResult.detail" class="probe-msg">{{ aiProbeResult.detail }}</pre>
              </n-alert>
              <div class="result">
                <n-alert v-if="aiKeyError" type="error" :bordered="false">{{ aiKeyError }}</n-alert>
                <n-alert v-else-if="aiIssue" type="warning" :bordered="false">{{ aiIssue }}</n-alert>
                <n-tag v-else-if="prefs" size="small" :bordered="false" type="success">
                  已配置，可在提交页使用
                </n-tag>
              </div>
              <div class="card-note warn">
                API Key 由你自己提供：本应用不内置、不附带、不分发任何 key，只会用你填的这一个。
                它以明文存在与偏好文件同级的 <code>.ai_key</code> 里（完整路径见「存储位置」），
                请仅在可信设备填写。
              </div>
            </section>

            <section class="card usage-card">
              <div class="card-title usage-head">
                <span>用量统计</span>
                <div class="usage-actions">
                  <n-button size="tiny" quaternary :loading="usageLoading" @click="loadUsage">
                    刷新
                  </n-button>
                  <n-button
                    size="tiny"
                    quaternary
                    :disabled="!usageRecords.length"
                    @click="copyUsageCsv"
                  >
                    {{ usageCopied ? "已复制" : "复制 CSV" }}
                  </n-button>
                  <n-button
                    size="tiny"
                    quaternary
                    :disabled="!usageRecords.length"
                    :loading="usageExporting"
                    @click="exportUsageCsv"
                  >
                    导出 CSV
                  </n-button>
                  <n-popconfirm
                    positive-text="清空"
                    negative-text="取消"
                    :disabled="!usageRecords.length && !usageTotals"
                    @positive-click="clearUsage"
                  >
                    <template #trigger>
                      <n-button
                        size="tiny"
                        quaternary
                        :disabled="!usageRecords.length && !usageTotals"
                        :loading="usageClearing"
                      >
                        清空
                      </n-button>
                    </template>
                    清空本机记录的全部 AI 用量（明细与累计一起归零）？无法恢复，建议先导出 CSV。
                  </n-popconfirm>
                </div>
              </div>

              <div v-if="usageNotice" class="usage-notice">{{ usageNotice }}</div>

              <n-alert
                v-if="usageWriteWarn"
                type="warning"
                closable
                class="usage-alert"
                @close="dismissUsageWarn"
              >
                {{ usageWriteWarn }}
              </n-alert>
              <n-alert v-if="usageError" type="warning" :bordered="false" class="usage-alert">
                {{ usageError }}
              </n-alert>

              <div class="usage-periods">
                <div v-for="period in usagePeriods" :key="period.key" class="usage-period">
                  <div class="up-label">{{ period.label }}</div>
                  <div class="up-main">
                    {{ period.requests }}<span class="up-unit"> 次</span>
                  </div>
                  <div
                    class="up-sub"
                    :title="`输入 ${period.promptTokens.toLocaleString('zh-CN')} · 输出 ${period.completionTokens.toLocaleString('zh-CN')}`"
                  >
                    输入 {{ formatTokens(period.promptTokens) }} · 输出
                    {{ formatTokens(period.completionTokens) }}
                  </div>
                  <div class="up-meta">
                    <span v-if="period.failed">失败 {{ period.failed }}</span>
                    <span v-if="period.estimated">含估算</span>
                    <span
                      v-if="period.cost !== null"
                      :title="
                        period.unpriced
                          ? `有 ${period.unpriced} 条消耗 token 的请求，其模型未填单价或单价非法，未计入费用`
                          : '按单价估算'
                      "
                    >
                      ≈ {{ formatCost(period.cost) }}
                    </span>
                  </div>
                </div>
              </div>

              <div v-if="usageTotals" class="usage-trend">
                <div class="up-label">近 7 天（按天）</div>
                <div class="trend-bars">
                  <div
                    v-for="day in usageDailyTrend"
                    :key="day.key"
                    class="trend-col"
                    :title="day.title"
                  >
                    <div class="trend-bar-area">
                      <div
                        class="trend-bar"
                        :class="{ empty: day.tokens === 0 }"
                        :style="{ height: day.height }"
                      />
                    </div>
                    <div class="trend-date" :class="{ today: day.isToday }">{{ day.label }}</div>
                    <div class="trend-count">{{ day.requests || "" }}</div>
                  </div>
                </div>
              </div>

              <div class="usage-price">
                <div class="up-label">默认单价（每百万 token，留空则不算费用）</div>
                <div class="usage-price-inputs">
                  <span class="price-tag">输入</span>
                  <n-input
                    v-model:value="priceStore.default.input"
                    size="tiny"
                    placeholder="如 2"
                    class="price-input"
                    :status="priceStatus(priceStore.default.input)"
                    :title="priceInvalid(priceStore.default.input) ? '请输入非负数字，留空则不计这一项' : undefined"
                  />
                  <span class="price-tag">输出</span>
                  <n-input
                    v-model:value="priceStore.default.output"
                    size="tiny"
                    placeholder="如 8"
                    class="price-input"
                    :status="priceStatus(priceStore.default.output)"
                    :title="priceInvalid(priceStore.default.output) ? '请输入非负数字，留空则不计这一项' : undefined"
                  />
                  <n-button
                    v-if="hasAnyPrice"
                    size="tiny"
                    quaternary
                    class="price-reset"
                    title="清空默认与全部分模型单价（不会动用量记录）"
                    @click="clearAllPrices"
                  >
                    清空单价
                  </n-button>
                </div>
              </div>

              <div v-if="usageModelOptions.length" class="usage-model-prices">
                <div class="up-label">分模型单价（留空沿用默认）</div>
                <div v-for="model in usageModelOptions" :key="model" class="model-price-row">
                  <span class="split-name" :title="model">{{ model }}</span>
                  <div class="usage-price-inputs">
                    <span class="price-tag">输入</span>
                    <n-input
                      size="tiny"
                      placeholder="默认"
                      class="price-input"
                      :value="priceStore.models[model]?.input ?? ''"
                      :status="priceStatus(priceStore.models[model]?.input ?? '')"
                      :title="
                        priceInvalid(priceStore.models[model]?.input ?? '')
                          ? '请输入非负数字，留空沿用默认单价'
                          : undefined
                      "
                      @update:value="
                        (value: string) => setModelPrice(model, 'input', value)
                      "
                    />
                    <span class="price-tag">输出</span>
                    <n-input
                      size="tiny"
                      placeholder="默认"
                      class="price-input"
                      :value="priceStore.models[model]?.output ?? ''"
                      :status="priceStatus(priceStore.models[model]?.output ?? '')"
                      :title="
                        priceInvalid(priceStore.models[model]?.output ?? '')
                          ? '请输入非负数字，留空沿用默认单价'
                          : undefined
                      "
                      @update:value="
                        (value: string) => setModelPrice(model, 'output', value)
                      "
                    />
                    <n-button
                      v-if="hasModelPrice(model)"
                      size="tiny"
                      quaternary
                      class="price-reset"
                      @click="removeModelPrice(model)"
                    >
                      清空
                    </n-button>
                  </div>
                </div>
              </div>

              <div v-if="usageByPurpose.length || usageByModel.length" class="usage-split">
                <div v-if="usageByPurpose.length" class="usage-split-col">
                  <div class="up-label">按用途（全部历史）</div>
                  <div v-for="row in usageByPurpose" :key="row.key" class="split-row">
                    <span class="split-name">{{ row.label }}</span>
                    <span class="split-val">
                      {{ row.requests }} 次 · {{ formatTokens(row.tokens) }} token<template
                        v-if="row.failed"
                      >
                        · 失败 {{ row.failed }}</template
                      >
                    </span>
                  </div>
                </div>
                <div v-if="usageByModel.length" class="usage-split-col">
                  <div class="up-label">按模型（全部历史）</div>
                  <div v-for="row in usageByModel" :key="row.rawModel" class="split-row">
                    <span class="split-name" :title="row.rawModel">{{ row.model }}</span>
                    <span
                      class="split-val"
                      :title="`输入 ${row.promptTokens.toLocaleString('zh-CN')} · 输出 ${row.completionTokens.toLocaleString('zh-CN')} token${row.failed ? ` · 失败 ${row.failed}` : ''}${row.cost === null ? ' · 未填单价' : ''}`"
                    >
                      {{ row.requests }} 次<template v-if="row.failed">
                        · 失败 {{ row.failed }}</template
                      >
                      · {{ formatTokens(row.tokens) }} token<template v-if="row.cost !== null">
                        · ≈ {{ formatCost(row.cost) }}</template
                      >
                    </span>
                  </div>
                </div>
              </div>

              <div class="usage-recent">
                <div class="up-label">最近请求</div>
                <div v-if="!usageRecent.length" class="usage-empty muted">
                  {{
                    usageLoading
                      ? "读取中…"
                      : "还没有记录：在提交页、拆分提交或 CHANGELOG 页调用一次 AI 后就会出现在这里。"
                  }}
                </div>
                <div
                  v-for="(record, index) in usageRecent"
                  :key="`${record.ts}-${index}`"
                  class="recent-row"
                  :class="{ failed: !record.ok }"
                  :title="recordTitle(record)"
                >
                  <span class="recent-time">{{ formatUsageTime(record.ts) }}</span>
                  <span class="recent-purpose">{{ purposeLabel(record.purpose) }}</span>
                  <span class="recent-model" :title="record.model">{{ record.model || "—" }}</span>
                  <span class="recent-tokens" :title="recordTokensTitle(record)">
                    {{ recordTokens(record) }}
                  </span>
                  <span class="recent-duration">{{ formatDuration(record.durationMs) }}</span>
                  <span class="recent-status" :title="record.error ?? ''">
                    {{ record.ok ? "成功" : "失败" }}
                  </span>
                </div>
                <button
                  v-if="usageRecords.length > USAGE_RECENT_PREVIEW"
                  type="button"
                  class="usage-more"
                  @click="usageShowAll = !usageShowAll"
                >
                  {{ usageShowAll ? "收起" : `展开全部（${usageRecords.length} 条）` }}
                </button>
              </div>

              <div class="card-note">
                只统计本机这个工具发出的请求（提交信息、拆分分组、发布说明），不含同一个 Key
                在别处的消耗。明细存在数据目录下的 <code>ai_usage.jsonl</code>（最近 2000 条），
                全部历史累计与按天汇总另存在 <code>ai_usage_totals.json</code>；失败请求只记次数、耗时与原因，不计
                token（服务端已返回 usage 的仍按该数值计入）；token
                优先取服务端返回的 usage，拿不到时按字符估算并标 ≈；单价只在本机换算展示，CSV 导出含明细与汇总。
              </div>
            </section>
          </template>

          <!-- 存储位置 -->
          <template v-else>
            <section class="card">
              <div class="card-title">这些设置存在哪</div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">存储方式</div>
                  <div class="row-desc">启动时确定，改完要重启；旧数据不会自动搬过去。</div>
                </div>
                <div class="row-control">
                  <n-tag size="small" :bordered="false">
                    {{ storage ? STORAGE_SOURCE_LABEL[storage.source] : "读取中" }}
                  </n-tag>
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">数据目录</div>
                  <div class="row-desc">索引库与远程克隆缓存；自定义时偏好和 API Key 也在这个根下。</div>
                </div>
                <div class="row-control">
                  <code class="path">{{ storage?.dataDir || "读取中" }}</code>
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">更改数据目录</div>
                  <div class="row-desc">
                    选一个新目录，<strong>下一次启动生效</strong>。旧数据不会自动迁移——
                    索引库在运行时被占用，要保留请先关掉应用把原目录复制过去。
                  </div>
                </div>
                <div class="row-control">
                  <n-button size="small" :loading="storageBusy" @click="pickDataDir">
                    选择目录…
                  </n-button>
                  <n-button
                    size="small"
                    quaternary
                    :disabled="storage?.source !== 'config'"
                    :loading="storageBusy"
                    @click="resetDataDir"
                  >
                    恢复默认
                  </n-button>
                </div>
              </div>
              <n-alert v-if="storageNotice" type="success" :bordered="false" class="result">
                {{ storageNotice }}
              </n-alert>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">偏好文件</div>
                  <div class="row-desc">主题、拉取策略、列显示、AI 接入配置都在这里。</div>
                </div>
                <div class="row-control">
                  <code class="path">{{ prefsStore.path || "读取中" }}</code>
                </div>
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">API Key 文件</div>
                  <div class="row-desc">与偏好文件同级，明文保存，不写进仓库。</div>
                </div>
                <div class="row-control">
                  <code class="path">{{ aiKeyPath || "读取中" }}</code>
                </div>
              </div>
              <n-alert v-if="storageError" type="warning" :bordered="false" class="result">
                {{ storageError }}
              </n-alert>
              <div class="card-note">
                个人偏好跟着这台机器走，不进仓库；团队规范在仓库里的
                <code>git-tidy.config.json</code>（或 commitlint / versionrc / cliff）——两者不互相覆盖。
                <br />
                要换存储位置，任选一种，均在下一次启动时生效：上面那个按钮最直接
                （写进默认配置目录的 <code>storage.json</code>，所以它不跟着数据目录走）；
                或启动时加 <code>--data-dir &lt;目录&gt;</code>；或设置环境变量
                <code>GIT_TIDY_DATA_DIR</code>。优先级：启动参数 &gt; 环境变量 &gt; 设置页 &gt; portable.flag &gt; 默认。
                旧数据不会自动迁移。
                <br />
                绿色版（解压即用）把空的 <code>portable.flag</code> 放在 <code>git-tidy.exe</code>
                旁边，数据就写进同目录的 <code>data/</code>——整个文件夹拷走即搬走全部数据。
                这个标记只对绿色版有效：安装包里的 exe 在 <code>Program Files</code> 或
                <code>%LOCALAPPDATA%</code>，那里通常是只读的，不要往旁边建它。
              </div>
              <div class="row">
                <div class="row-text">
                  <div class="row-label">恢复默认偏好</div>
                  <div class="row-desc">
                    主题、拉取策略、Git Flow 前缀、列显示和 AI 的 Base URL / 模型一次写回默认值，
                    没有撤销。API Key 在另一个文件里，不会被动。
                  </div>
                </div>
                <div class="row-control">
                  <n-popconfirm
                    positive-text="恢复默认"
                    negative-text="取消"
                    @positive-click="resetPrefs"
                  >
                    <template #trigger>
                      <n-button size="small" quaternary>恢复默认偏好</n-button>
                    </template>
                    确认把这些偏好写回默认值？这一步没有撤销。
                  </n-popconfirm>
                </div>
              </div>
            </section>
          </template>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* 项目没有全局 border-box；本页多处 width:100% + padding，不补会让侧栏项和滚动区溢出 */
.settings-page,
.settings-page *,
.settings-page *::before,
.settings-page *::after {
  box-sizing: border-box;
}

.settings-page {
  display: flex;
  height: 100%;
  min-height: 0;
  background: var(--surface);
  color: var(--text-1);
}

/* ---- 左栏 ---- */
.settings-side {
  flex: none;
  display: flex;
  flex-direction: column;
  width: 260px;
  min-height: 0;
  padding: 12px 12px 8px;
  background: var(--surface-app);
  border-right: 1px solid var(--border);
}

.back {
  display: inline-flex;
  align-items: center;
  align-self: flex-start;
  gap: 6px;
  padding: 4px 6px;
  border: 0;
  border-radius: 6px;
  background: none;
  color: var(--text-2);
  font-family: inherit;
  font-size: 13px;
  cursor: pointer;
}

.back:hover {
  background: var(--surface-hover);
  color: var(--text-1);
}

.search {
  margin: 12px 0 14px;
}

.side-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

.nav-group + .nav-group {
  margin-top: 16px;
}

.nav-group-title {
  padding: 0 8px 4px;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.04em;
  color: var(--text-3);
}

.side-item {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 7px 8px;
  border: 0;
  border-radius: 6px;
  background: none;
  color: var(--text-2);
  font-family: inherit;
  font-size: 13px;
  text-align: left;
  cursor: pointer;
}

.side-item:hover {
  background: var(--surface-hover);
  color: var(--text-1);
}

.side-item.active {
  background: var(--surface-sunken);
  color: var(--text-1);
  font-weight: 600;
}

.nav-empty {
  padding: 12px 8px;
  font-size: 12px;
  color: var(--text-3);
}

/* ---- 右栏 ---- */
.settings-main {
  flex: 1;
  min-width: 0;
  min-height: 0;
  background-color: var(--surface);
  /* 参考稿里的点阵底纹：只是给大片留白一点质感，不承载信息 */
  background-image: radial-gradient(circle, var(--border-soft) 1px, transparent 1px);
  background-size: 16px 16px;
}

.settings-scroll {
  height: 100%;
  overflow-y: auto;
  padding: 36px 40px 56px;
}

.settings-column {
  max-width: 780px;
  margin: 0 auto;
}

.page-head {
  margin-bottom: 22px;
}

.page-head h1 {
  margin: 0 0 6px;
  font-size: 20px;
  font-weight: 600;
}

.page-head p {
  margin: 0;
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-3);
}

.prefs-error {
  margin-bottom: 16px;
}

.card {
  padding: 2px 22px 4px;
  border: 1px solid var(--border-soft);
  border-radius: 10px;
  background: var(--surface);
}

.card + .card {
  margin-top: 16px;
}

.card-title {
  padding: 14px 0 4px;
  font-size: 14px;
  font-weight: 600;
}

.row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 340px);
  gap: 28px;
  align-items: center;
  padding: 13px 0;
}

/* 最小窗口（960）下主区只剩 ~620px，收窄控件列给说明留出行宽 */
@media (max-width: 1100px) {
  .row {
    grid-template-columns: minmax(0, 1fr) minmax(0, 280px);
    gap: 20px;
  }
}

.row + .row {
  border-top: 1px solid var(--border-soft);
}

.row-label {
  font-size: 13px;
}

.row-desc {
  margin-top: 3px;
  font-size: 12px;
  line-height: 1.55;
  color: var(--text-3);
}

.row-control {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  justify-self: end;
  width: 100%;
  min-width: 0;
}

/* NInput 根节点是 inline-flex、按内容取宽，不会自己撑满这一列 */
.row-control.wide :deep(.n-input) {
  flex: 1 1 auto;
  min-width: 0;
}

.result {
  padding: 2px 0 12px;
}

.card-note {
  padding: 10px 0 12px;
  border-top: 1px solid var(--border-soft);
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-3);
}

/* 私钥路径 + 选择按钮：输入框吃掉剩余宽度，按钮不缩 */
.ssh-key {
  display: flex;
  gap: 6px;
  align-items: center;
  width: 380px;
}

.ssh-key :deep(.n-input) {
  flex: 1 1 auto;
  min-width: 0;
}

/* 编辑器预设 + 命令输入框：预设定宽，命令吃掉剩余宽度 */
.tools-editor :deep(.preset) {
  flex: none;
  width: 110px;
}

.probe-alert {
  margin: 4px 0 10px;
}

/* 写进用户文件里的路径：等宽、可以整段折行 */
.path-inline {
  font-family: var(--font-mono);
  font-size: 11px;
  word-break: break-all;
}

/* ssh 的原话要能整段读：换行保留，但长行折开，不横向滚动 */
.probe-msg {
  margin: 0;
  font-family: var(--font-mono);
  font-size: 11px;
  line-height: 1.6;
  white-space: pre-wrap;
  word-break: break-word;
}

/* ---- AI 用量统计 ---- */
.usage-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 12px;
}

.usage-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 4px;
}

.usage-notice {
  margin: 2px 0 8px;
  font-size: 11px;
  color: var(--text-2);
  word-break: break-all;
}

.usage-alert {
  margin: 4px 0 10px;
}

.usage-periods {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 10px;
  padding: 8px 0 14px;
}

.usage-period {
  min-width: 0;
  padding: 10px 12px;
  border: 1px solid var(--border-soft);
  border-radius: 8px;
  background: var(--surface-sunken);
}

.up-label {
  font-size: 11px;
  color: var(--text-3);
}

.up-main {
  margin-top: 4px;
  font-size: 20px;
  font-weight: 600;
  line-height: 1.2;
  font-variant-numeric: tabular-nums;
}

.up-unit {
  font-size: 11px;
  font-weight: 400;
  color: var(--text-3);
}

.up-sub {
  margin-top: 3px;
  font-size: 11px;
  line-height: 1.5;
  color: var(--text-2);
  word-break: break-word;
}

.up-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 8px;
  min-height: 16px;
  margin-top: 2px;
  font-size: 11px;
  color: var(--text-3);
}

.usage-trend {
  padding: 12px 0 6px;
  border-top: 1px solid var(--border-soft);
}

.trend-bars {
  display: grid;
  grid-template-columns: repeat(7, minmax(0, 1fr));
  gap: 8px;
  margin-top: 8px;
}

.trend-col {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 4px;
  min-width: 0;
}

.trend-bar-area {
  display: flex;
  align-items: flex-end;
  justify-content: center;
  width: 100%;
  height: 38px;
}

.trend-bar {
  width: 100%;
  max-width: 26px;
  border-radius: 3px 3px 0 0;
  background: var(--accent);
  opacity: 0.7;
}

.trend-bar.empty {
  background: var(--border);
  opacity: 1;
}

.trend-date {
  font-size: 11px;
  color: var(--text-3);
  font-variant-numeric: tabular-nums;
}

.trend-date.today {
  font-weight: 600;
  color: var(--text-1);
}

.trend-count {
  min-height: 14px;
  font-size: 11px;
  color: var(--text-2);
  font-variant-numeric: tabular-nums;
}

.usage-price {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 12px 0;
  border-top: 1px solid var(--border-soft);
}

.usage-price-inputs {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}

.price-tag {
  font-size: 11px;
  color: var(--text-3);
}

.usage-price-inputs :deep(.price-input) {
  width: 78px;
  flex: none;
}

.usage-model-prices {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 0 0 12px;
  border-top: 1px solid var(--border-soft);
  padding-top: 10px;
}

.model-price-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 6px 12px;
  font-size: 12px;
}

.model-price-row .split-name {
  flex: 1 1 140px;
  min-width: 0;
}

.model-price-row .usage-price-inputs {
  flex: none;
}

.price-reset {
  flex: none;
  margin-left: -2px;
}

.usage-split {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 20px;
  padding: 12px 0;
  border-top: 1px solid var(--border-soft);
}

.usage-split-col {
  min-width: 0;
}

.split-row {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  padding: 5px 0;
  font-size: 12px;
}

.split-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-2);
}

.split-val {
  flex: none;
  font-size: 11px;
  color: var(--text-3);
  font-variant-numeric: tabular-nums;
}

.usage-recent {
  padding: 12px 0 4px;
  border-top: 1px solid var(--border-soft);
}

.usage-empty {
  padding: 10px 0 6px;
  line-height: 1.6;
}

.recent-row {
  display: grid;
  grid-template-columns: 72px 64px minmax(0, 1fr) 76px 56px 36px;
  gap: 8px;
  align-items: center;
  padding: 6px 0;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}

.recent-row + .recent-row {
  border-top: 1px solid var(--border-soft);
}

.recent-time,
.recent-duration,
.recent-tokens {
  font-size: 11px;
  color: var(--text-3);
}

.recent-purpose {
  color: var(--text-2);
}

.recent-model {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-2);
}

.recent-tokens {
  text-align: right;
}

.recent-status {
  text-align: right;
  font-size: 11px;
  color: var(--text-3);
}

.recent-row.failed .recent-status {
  color: var(--warn-text);
}

.usage-more {
  margin-top: 6px;
  padding: 2px 0;
  border: none;
  background: none;
  font: inherit;
  font-size: 11px;
  color: var(--text-2);
  cursor: pointer;
}

.usage-more:hover {
  color: var(--text-1);
}

@media (max-width: 1100px) {
  .usage-periods {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .usage-split {
    grid-template-columns: minmax(0, 1fr);
    gap: 10px;
  }
}

.card-note.warn {
  color: var(--warn-text);
}

.muted {
  font-size: 12px;
  color: var(--text-3);
}

.path {
  font-family: var(--font-mono);
  font-size: 11px;
  line-height: 1.5;
  color: var(--text-3);
  text-align: right;
  word-break: break-all;
}

/* ---- 快捷键表 ---- */
.shortcut-group + .shortcut-group {
  margin-top: 18px;
}

.group-label {
  margin-bottom: 6px;
  font-size: 11px;
  font-weight: 600;
  color: var(--text-3);
}

.shortcut-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}

.shortcut-table td {
  padding: 5px 8px 5px 0;
  border-bottom: 1px solid var(--border-soft);
  vertical-align: top;
}

.keys {
  width: 120px;
}

.when {
  width: 240px;
  color: var(--text-3);
}

.empty-state {
  max-width: 780px;
  margin: 100px auto 0;
  text-align: center;
  font-size: 13px;
  color: var(--text-3);
}
</style>
