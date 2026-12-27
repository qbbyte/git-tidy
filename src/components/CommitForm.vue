<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import {
  NAlert,
  NAutoComplete,
  NButton,
  NCard,
  NInput,
  NModal,
  NSelect,
  NSpace,
  NTag,
  useDialog,
  useMessage,
} from "naive-ui";
import { GitTidyError } from "@/api/client";
import { provideShell } from "@/shell";
import {
  commitCreate,
  commitScopes,
  commitTemplate,
  messageCheck,
  specFor,
  SOURCE_LABEL,
  type Draft,
  type Outcome,
  type Spec,
} from "@/api/spec";
import {
  AiCancelled,
  refineCommitMessage,
  requestCommitMessage,
  stagedDiff,
  type CommitConversation,
} from "@/api/ai";
import { listCommits } from "@/api/commit";
import {
  budgetOf,
  shrinkDiff,
  templateFooters,
  type GeneratedCommit,
  type RefineKind,
  type ShrunkDiff,
} from "@/lib/ai";
import { usePrefsStore } from "@/stores/prefs";

/**
 * 规范可视化提交表单（需求 6.2）。
 *
 * 关键约束：合规判定一律由 Rust 侧 `message_check` 给出，前端不自己写规则。
 * 表单里看到的"能不能提交"与符合率报告的计数走的是同一个内核，
 * 所以不会出现"表单放过、报告算不合规"这种解释不了的结果。
 */
/**
 * locked = 仓库正卡在某个中断态里（合并/变基/摘取/回滚未收尾）。
 * 这时候按钮必须灰：Rust 侧的 `commit_create` 同样会拒，前端先挡一层是为了
 * 让人在按下之前就看见原因，而不是收到一条错误码。
 *
 * splitting = 提交页正停在拆分工作台里（本组件只是 v-show 藏起来）：
 * Ctrl+Enter 不能再去提交单条草稿。
 */
const props = defineProps<{
  repoId: number;
  locked: boolean;
  splitting?: boolean;
  /** 工作区没有未提交改动：拆分工作台没有可拆的内容，入口先灰掉 */
  empty?: boolean;
}>();
const emit = defineEmits<{
  (event: "committed"): void;
  (event: "open-split"): void;
}>();

const prefsStore = usePrefsStore();
const message = useMessage();
const dialog = useDialog();

/** 输入停顿后再发 IPC：逐字符发会把每次按键变成一次磁盘读配置 */
const CHECK_DELAY_MS = 200;

const spec = ref<Spec | null>(null);
const scopes = ref<string[]>([]);

const type = ref<string | null>(null);
const scope = ref("");
const description = ref("");
const body = ref("");
const footer = ref("");
const taskId = ref("");

const outcome = ref<Outcome | null>(null);
const checking = ref(false);
const submitting = ref(false);
const templateLoading = ref(false);
const amend = ref(false);
const error = ref<GitTidyError | null>(null);

const typeOptions = computed(() =>
  (spec.value?.types ?? []).map((value) => ({ label: value, value })),
);
const scopeOptions = computed(() => scopes.value);

/** 头部由三段拼出来，用户不必记得标点在哪儿 */
const subject = computed(() => {
  if (!type.value && !description.value.trim()) return "";
  const scopePart = scope.value.trim() ? `(${scope.value.trim()})` : "";
  return `${type.value ?? ""}${scopePart}: ${description.value.trim()}`;
});

/** 任务 ID 单独填，拼成脚注的一行；正则匹配的正是这段文本里的内容 */
const composedFooter = computed(() => {
  const id = taskId.value.trim();
  if (!id) return footer.value;
  const rest = footer.value.trim();
  return rest ? `${rest}\nRefs: ${id}` : `Refs: ${id}`;
});

const draft = computed<Draft>(() => ({
  subject: subject.value,
  body: body.value,
  footer: composedFooter.value,
}));

/** 预览必须和真正落库的那条一致：这段与 Rust 侧 `Draft::compose` 同形
 *  （三段各 trim、空段丢掉、空行分隔、末尾一个换行）。改那边要改这里。 */
const preview = computed(() => {
  const parts = [
    draft.value.subject.trim(),
    draft.value.body.trim(),
    draft.value.footer.trim(),
  ].filter((part) => part.length > 0);
  if (!parts.length) return "";
  return `${parts.join("\n\n")}\n`;
});

const subjectLength = computed(() => [...subject.value].length);
const overLong = computed(
  () => !!spec.value && subjectLength.value > spec.value.subjectMaxLength,
);

const blockers = computed(() => outcome.value?.violations.filter((item) => item.blocking) ?? []);
const warnings = computed(() => outcome.value?.violations.filter((item) => !item.blocking) ?? []);

const canSubmit = computed(
  () =>
    !!outcome.value?.conformant && !checking.value && !submitting.value && !props.locked,
);

/**
 * 草稿还是空的。
 *
 * 空表单不该一进来就红一片：Rust 侧对空标题必然给出「提交标题为空」这条拦截，
 * 但那是"你还没开始写"，不是"你写错了"。空草稿时把整段校验结果收起来，
 * 等落下第一个字符再显示。
 */
const draftEmpty = computed(
  () =>
    !type.value &&
    !scope.value.trim() &&
    !description.value.trim() &&
    !body.value.trim() &&
    !footer.value.trim() &&
    !taskId.value.trim(),
);

let timer: ReturnType<typeof setTimeout> | undefined;
/** 只认最后一次请求的结果，否则慢的那次会把新草稿的判定覆盖掉 */
let checkSeq = 0;

function scheduleCheck() {
  if (timer !== undefined) clearTimeout(timer);
  timer = setTimeout(runCheck, CHECK_DELAY_MS);
}

async function runCheck() {
  const seq = ++checkSeq;
  checking.value = true;
  try {
    const result = await messageCheck(props.repoId, draft.value);
    if (seq === checkSeq) {
      outcome.value = result;
      error.value = null;
    }
  } catch (err) {
    if (seq === checkSeq) error.value = asError(err);
  } finally {
    if (seq === checkSeq) checking.value = false;
  }
}

function asError(err: unknown) {
  return err instanceof GitTidyError ? err : new GitTidyError("unknown", String(err));
}

function clearDraft() {
  type.value = null;
  scope.value = "";
  description.value = "";
  body.value = "";
  footer.value = "";
  taskId.value = "";
  outcome.value = null;
  resetAi();
}

async function loadTemplate() {
  templateLoading.value = true;
  try {
    const tpl = await commitTemplate(props.repoId);
    if (!tpl) {
      message.info("仓库未配置 commit.template");
      return;
    }
    const lines = tpl.content.replace(/\r\n/g, "\n").split("\n");
    const first = lines.findIndex((line) => line.trim().length > 0);
    if (first < 0) {
      message.info("模板内容为空");
      return;
    }
    const header = lines[first].trim();
    const allowed = spec.value?.types ?? [];
    const match = !header.includes("!")
      ? /^([a-zA-Z][\w-]*)(\(([^)]*)\))?:\s*(.+)$/.exec(header)
      : null;
    const parsed = match && (allowed.length === 0 || allowed.includes(match[1])) ? match : null;
    type.value = parsed ? parsed[1] : null;
    scope.value = parsed?.[3]?.trim() ?? "";
    description.value = parsed ? parsed[4].trim() : header;

    const bodyLines: string[] = [];
    const footerLines: string[] = [];
    let inFooter = false;
    for (const line of lines.slice(first + 1)) {
      if (/^(Refs|BREAKING CHANGE|Closes|Fixes|Signed-off-by):/.test(line.trim())) {
        inFooter = true;
      }
      (inFooter ? footerLines : bodyLines).push(line);
    }
    body.value = bodyLines.join("\n").trim();
    footer.value = footerLines.join("\n").trim();
    taskId.value = "";
    error.value = null;
    message.success(`已载入模板：${tpl.path}`);
  } catch (err) {
    error.value = asError(err);
  } finally {
    templateLoading.value = false;
  }
}

function onLoadTemplate() {
  if (draftEmpty.value) {
    void loadTemplate();
    return;
  }
  dialog.warning({
    title: "载入提交模板",
    content: "会用模板内容覆盖当前已填写的草稿，继续吗？",
    positiveText: "覆盖并载入",
    negativeText: "取消",
    onPositiveClick: () => {
      void loadTemplate();
    },
  });
}

async function open() {
  if (timer !== undefined) clearTimeout(timer);
  // 作废所有在途校验：不然上一个仓库的判定会写进新仓库刚清空的表单
  checkSeq++;
  const repoId = props.repoId;
  spec.value = null;
  scopes.value = [];
  clearDraft();
  error.value = null;
  try {
    const [loaded, historical] = await Promise.all([
      specFor(repoId),
      commitScopes(repoId),
    ]);
    if (repoId !== props.repoId) return;
    spec.value = loaded;
    scopes.value = historical;
    await runCheck();
  } catch (err) {
    if (repoId === props.repoId) error.value = asError(err);
  }
}

async function submit() {
  // 回车也走这里：禁用态只挡得住按钮，挡不住 keyup
  if (!canSubmit.value) return;
  submitting.value = true;
  error.value = null;
  try {
    const wasAmend = amend.value;
    await commitCreate(props.repoId, draft.value, wasAmend);
    clearDraft();
    amend.value = false;
    message.success(wasAmend ? "已修订最近一次提交" : "已提交");
    emit("committed");
  } catch (err) {
    // Rust 侧兜底拦下的（§7.5）：文案里带的是同一条内核给出的原因，和表单提示一致
    error.value = asError(err);
  } finally {
    submitting.value = false;
  }
}

/**
 * AI 生成提交信息：拉暂存区 diff → 调 LLM → 解析 → **先弹窗给人看**，确认后才填表。
 *
 * 为什么不一生成就填：这一步会覆盖用户已经写了一半的草稿，而模型返回的东西十次里有
 * 一次不理想（type 不合规范、描述太笼统）。直接覆盖等于让人重新打一遍字，所以结果先进
 * 弹窗，「填入表单」是唯一会改动草稿的入口。
 *
 * 填回策略：type 只在落在仓库白名单内才写（否则留给用户手选，避免把一个不合规的
 * type 先塞进去触发拦截提示）；scope / description / body 直接覆盖，因为它们本就是由
 * 这次改动决定的。填完顺手重跑一次合规校验，让用户立刻看到结果。
 */
const aiGenerating = ref(false);
const aiError = ref<string | null>(null);
const aiResult = ref<GeneratedCommit | null>(null);
/** diff 超预算被压缩过：要在弹窗里说明，否则模型那份描述是基于半张 diff 的 */
const aiShrink = ref<ShrunkDiff | null>(null);
/** 流式生成的累计正文：生成期间显示在弹窗里，让人看见模型正在写什么 */
const aiStream = ref("");
/**
 * 每一轮 AI 操作的序号（首次生成 / 重新生成 / 微调各算一轮）。
 * 切仓库、取消、重新发起都会让它自增，回来的旧结果对不上号就丢掉——
 * 否则生成途中切仓库，模型写完的提交信息会填进另一个仓库的表单。
 */
let aiRun = 0;
let aiAbort: AbortController | null = null;
/** 微调用的对话现场（首轮提示词 + 历次回答）：接在后面问，diff 不必重发 */
const aiConversation = ref<CommitConversation | null>(null);
/** 当前暂存 diff 的指纹：同一份改动重复点生成时复用它，不重复计费 */
const aiDiffKey = ref<string | null>(null);
/** 本次结果来自缓存（暂存区改动没变），弹窗里要说明 */
const aiReused = ref(false);
/** 模板里的固定脚注（Signed-off-by / Refs 等）：填入时若脚注框为空则原样补上 */
const aiTemplateFooter = ref("");
/** 弹窗里对 AI 草稿做真实 messageCheck，而不是等填回表单才知道合不合规 */
const aiOutcome = ref<Outcome | null>(null);
const aiChecking = ref(false);
let aiCheckTimer: ReturnType<typeof setTimeout> | undefined;
let aiCheckSeq = 0;

interface CachedGeneration {
  result: GeneratedCommit;
  conversation: CommitConversation;
  shrink: ShrunkDiff | null;
}
const AI_CACHE_LIMIT = 8;
/** 按「仓库 + type 白名单 + diff 指纹」缓存最近几次生成结果（组件内存，不落盘） */
const aiCache = new Map<string, CachedGeneration>();

/** FNV-1a 短指纹：只用来判断 diff 是否相同，不做安全用途 */
function fingerprint(text: string): string {
  let hash = 0x811c9dc5;
  for (let index = 0; index < text.length; index += 1) {
    hash ^= text.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return `${text.length}:${(hash >>> 0).toString(16)}`;
}

function trimAiCache() {
  while (aiCache.size > AI_CACHE_LIMIT) {
    const oldest = aiCache.keys().next().value;
    if (oldest === undefined) break;
    aiCache.delete(oldest);
  }
}

function cancelAi() {
  if (aiAbort) {
    aiAbort.abort();
    aiAbort = null;
  }
}

/** 清掉全部 AI 状态并作废在途请求：换仓库、提交完成、清空草稿时走这里 */
function resetAi() {
  cancelAi();
  aiRun += 1;
  aiGenerating.value = false;
  aiStream.value = "";
  aiResult.value = null;
  aiError.value = null;
  aiShrink.value = null;
  aiConversation.value = null;
  aiDiffKey.value = null;
  aiReused.value = false;
  aiTemplateFooter.value = "";
  aiOutcome.value = null;
  aiChecking.value = false;
  if (aiCheckTimer !== undefined) {
    clearTimeout(aiCheckTimer);
    aiCheckTimer = undefined;
  }
}

/**
 * 压缩说明。
 *
 * 只说"太长了已截断"没有用——用户没法判断这次描述可不可信。所以分开报：
 * 有多少文件的正文被切短、有多少锁文件/生成物被折叠成统计、有没有文件整个没进去。
 * 三样都没有时说明虽然超预算但每段都留全了（比如全是锁文件），也如实说。
 */
const aiShrinkHint = computed(() => {
  const result = aiShrink.value;
  if (!result?.truncated) return "";
  const parts: string[] = [];
  if (result.clippedFiles > 0) parts.push(`${result.clippedFiles} 个文件的长正文按 hunk 截短了`);
  if (result.foldedFiles > 0) parts.push(`${result.foldedFiles} 个锁文件 / 生成物只保留了增删统计`);
  if (result.skippedFiles > 0) parts.push(`${result.skippedFiles} 个文件的 diff 整个没纳入`);
  return `暂存区 diff 超过预算，已按文件分配额度：${parts.join("，") || "正文已按额度截短"}。每个文件都保留了文件头与增删统计，描述可能漏掉被折叠的细节。`;
});

const aiConfig = computed(() => prefsStore.prefs?.ai);
const aiEnabled = computed(() => {
  const ai = aiConfig.value;
  // API key 不再随 prefs_get 返回，这里只检查 endpoint + model；
  // key 缺失时由 requestCommitMessage 在发请求前报错
  return !!ai && !!ai.endpoint.trim() && !!ai.model.trim();
});
/** 草稿里已经有东西时，弹窗要点破"会覆盖"，别让人以为在追加 */
const aiWillOverwrite = computed(() => !!description.value.trim() || !!body.value.trim());

/** 风格参照取几条：够模型看出粒度就行，太多会把提示词挤满，也容易诱导它抄现成的 */
const STYLE_SAMPLES = 12;

/**
 * 读这个仓库最近的合规提交当风格参照。
 *
 * 只取 `commitType !== null` 的：不合规的历史（「update」「临时提交」）正是我们要它别学的，
 * 混进去等于给模型一个坏榜样。读失败不报错——风格参照是加分项，不该挡住生成本身。
 */
async function recentStyle(): Promise<string[]> {
  try {
    const page = await listCommits(props.repoId, 0, STYLE_SAMPLES * 2);
    return page.commits
      .filter((commit) => commit.commitType !== null)
      .slice(0, STYLE_SAMPLES)
      .map((commit) => commit.subject);
  } catch {
    return [];
  }
}

/** 弹窗开关：生成中也要开着，才能看见流式输出并随时取消 */
const aiModalOpen = computed(() => aiGenerating.value || !!aiResult.value);

/** 弹窗里正在编辑的草稿（用于真实校验） */
const aiDraft = computed<Draft>(() => {
  const result = aiResult.value;
  if (!result) return { subject: "", body: "", footer: "" };
  const scopePart = result.scope.trim() ? `(${result.scope.trim()})` : "";
  return {
    subject: `${result.type ?? ""}${scopePart}: ${result.description.trim()}`,
    body: result.body,
    footer: "",
  };
});

const aiHeaderLength = computed(() => [...aiDraft.value.subject].length);
const aiHeaderOver = computed(
  () => !!spec.value && aiHeaderLength.value > spec.value.subjectMaxLength,
);
const aiBlockers = computed(
  () => aiOutcome.value?.violations.filter((item) => item.blocking) ?? [],
);
const aiWarnings = computed(
  () => aiOutcome.value?.violations.filter((item) => !item.blocking) ?? [],
);

function setAiResult(result: GeneratedCommit) {
  // 拷一份再编辑：用户改了弹窗里的字段不该悄悄改写缓存里的原始结果
  aiResult.value = { ...result };
  aiOutcome.value = null;
  scheduleAiCheck();
}

function scheduleAiCheck() {
  if (aiCheckTimer !== undefined) clearTimeout(aiCheckTimer);
  aiCheckTimer = setTimeout(runAiCheck, CHECK_DELAY_MS);
}

async function runAiCheck() {
  if (!aiResult.value) {
    aiOutcome.value = null;
    return;
  }
  const seq = ++aiCheckSeq;
  const repoId = props.repoId;
  aiChecking.value = true;
  try {
    const result = await messageCheck(repoId, aiDraft.value);
    if (seq === aiCheckSeq && repoId === props.repoId) aiOutcome.value = result;
  } catch {
    // 校验失败不挡住弹窗里的编辑与填入：填回表单后还会再走一遍校验
    if (seq === aiCheckSeq) aiOutcome.value = null;
  } finally {
    if (seq === aiCheckSeq) aiChecking.value = false;
  }
}

watch(aiResult, (value) => {
  if (value) scheduleAiCheck();
}, { deep: true });

/**
 * AI 生成提交信息：拉暂存区 diff → 调 LLM → 解析 → **先弹窗给人看**，确认后才填表。
 *
 * 为什么不一生成就填：这一步会覆盖用户已经写了一半的草稿，而模型返回的东西十次里有
 * 一次不理想（type 不合规范、描述太笼统）。直接覆盖等于让人重新打一遍字，所以结果先进
 * 弹窗，「填入表单」是唯一会改动草稿的入口。
 *
 * `force = false` 时，同一份暂存 diff 会复用上次结果（不重复计费）；
 * 弹窗里的「重新生成」传 `true` 强制重新问模型。
 */
async function onAiGenerate(force = false) {
  const config = aiConfig.value;
  if (!spec.value || !config || !aiEnabled.value) return;
  cancelAi();
  const run = ++aiRun;
  const repoId = props.repoId;
  aiError.value = null;
  aiReused.value = false;
  aiGenerating.value = true;
  aiStream.value = "";
  const controller = new AbortController();
  aiAbort = controller;
  try {
    const [diff, style, template] = await Promise.all([
      stagedDiff(repoId),
      recentStyle(),
      commitTemplate(repoId).catch(() => null),
    ]);
    if (run !== aiRun || repoId !== props.repoId) return;

    // 模板里的固定脚注由表单原样补进脚注框；缓存键也带上模板与 scope 词表，
    // 同一份 diff 下仓库改了模板或 scope 习惯时不该复用旧结果
    aiTemplateFooter.value = template ? templateFooters(template.content) : "";
    const key = [
      repoId,
      spec.value.types.join(","),
      scopes.value.join(","),
      fingerprint(template?.content ?? ""),
      fingerprint(diff),
    ].join("|");
    aiDiffKey.value = key;
    const cached = aiCache.get(key);
    if (cached && !force) {
      aiShrink.value = cached.shrink;
      aiConversation.value = cached.conversation;
      aiReused.value = true;
      setAiResult(cached.result);
      return;
    }

    // 提示词里实际用的预算要和设置里那一档一致，否则"已压缩"的提示会对不上真实发送的内容
    const shrink = shrinkDiff(diff, budgetOf(config));
    aiShrink.value = shrink;
    const generated = await requestCommitMessage(config, diff, spec.value.types, style, {
      scopes: scopes.value,
      template: template?.content ?? undefined,
      hooks: {
        signal: controller.signal,
        onDelta: (text) => {
          if (run === aiRun) aiStream.value = text;
        },
      },
    });
    if (run !== aiRun || repoId !== props.repoId) return;
    aiConversation.value = generated.conversation;
    setAiResult(generated.result);
    aiCache.set(key, {
      result: generated.result,
      conversation: generated.conversation,
      shrink,
    });
    trimAiCache();
  } catch (err) {
    if (err instanceof AiCancelled || run !== aiRun) return;
    if (run === aiRun) aiError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (run === aiRun) {
      aiGenerating.value = false;
      aiStream.value = "";
      if (aiAbort === controller) aiAbort = null;
    }
  }
}

/** 定向微调：更短 / 更具体。复用上一轮对话，只改被点名的毛病 */
async function onAiRefine(kind: RefineKind) {
  const config = aiConfig.value;
  const conversation = aiConversation.value;
  if (!config || !conversation || aiGenerating.value) return;
  cancelAi();
  const run = ++aiRun;
  const repoId = props.repoId;
  aiError.value = null;
  aiReused.value = false;
  aiGenerating.value = true;
  aiStream.value = "";
  const controller = new AbortController();
  aiAbort = controller;
  try {
    const generated = await refineCommitMessage(config, conversation, kind, {
      signal: controller.signal,
      onDelta: (text) => {
        if (run === aiRun) aiStream.value = text;
      },
    });
    if (run !== aiRun || repoId !== props.repoId) return;
    aiConversation.value = generated.conversation;
    setAiResult(generated.result);
    if (aiDiffKey.value) {
      aiCache.set(aiDiffKey.value, {
        result: generated.result,
        conversation: generated.conversation,
        shrink: aiShrink.value,
      });
      trimAiCache();
    }
  } catch (err) {
    if (err instanceof AiCancelled || run !== aiRun) return;
    if (run === aiRun) aiError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (run === aiRun) {
      aiGenerating.value = false;
      aiStream.value = "";
      if (aiAbort === controller) aiAbort = null;
    }
  }
}

async function applyAiResult() {
  const result = aiResult.value;
  if (!result) return;
  if (result.type) type.value = result.type;
  scope.value = result.scope;
  description.value = result.description;
  body.value = result.body;
  // 模板里的固定脚注（Signed-off-by / Refs 等）模型不生成，脚注框空着时原样补上
  if (!footer.value.trim() && aiTemplateFooter.value) {
    footer.value = aiTemplateFooter.value;
  }
  aiResult.value = null;
  aiConversation.value = null;
  aiDiffKey.value = null;
  aiReused.value = false;
  await runCheck();
}

function closeAiResult() {
  cancelAi();
  aiResult.value = null;
  aiConversation.value = null;
  aiDiffKey.value = null;
  aiReused.value = false;
  aiStream.value = "";
  // 微调失败的提示留在表单里没有意义：弹窗关掉就一起清掉
  aiError.value = null;
}

watch(draft, scheduleCheck);
watch(() => props.repoId, open);

onMounted(open);
onUnmounted(() => {
  if (timer !== undefined) clearTimeout(timer);
  // 离开页面时中断在途请求，别让已经没人看的流继续烧 token
  resetAi();
});

/**
 * Ctrl+Enter 提交（需求 7.23）与按钮、回车走的是同一个 `submit`。
 *
 * 写在这里而不是只写在 App.vue：能不能提交取决于本地草稿判定（`canSubmit`），
 * 外壳拿不到这个状态，硬接就变成“绕过表单校验直接提交”。
 */
let release: (() => void) | undefined;
onMounted(() => {
  release = provideShell("submit", () => {
    if (!props.splitting) void submit();
  });
});
onUnmounted(() => release?.());
</script>

<template>
  <n-card title="提交" size="small">
    <template #header-extra>
      <n-space align="center" size="small">
        <!-- 来源是元信息，用默认灰标签；蓝色的 info 会在标题栏抢走主按钮的注意力 -->
        <n-tag size="small" :bordered="false">
          规范来源：{{ spec ? SOURCE_LABEL[spec.source] : "读取中" }}
        </n-tag>
        <n-button size="small" :loading="checking" @click="open">重新读取</n-button>
      </n-space>
    </template>

    <n-space vertical size="small">
      <!--
        type 与 scope 各占一半：两个并排控件宽度不同时，右边总留着一截说不清的空白，
        而表单栏只有 430px，那点宽度不如让 scope 多显示几个字符。
      -->
      <div class="identity-row">
        <div class="identity-cell">
          <!-- 仓库没给白名单（"任何 `word: ` 都算有 type"）时放开手输，否则下拉是空的 -->
          <n-select
            v-model:value="type"
            :options="typeOptions"
            placeholder="type"
            :loading="!spec"
            filterable
            :tag="typeOptions.length === 0"
          />
        </div>
        <div class="identity-cell">
          <n-auto-complete
            v-model:value="scope"
            :options="scopeOptions"
            :placeholder="spec?.scopeRequired ? 'scope（本仓库必填）' : 'scope（可选）'"
            clearable
          />
        </div>
      </div>

      <div class="desc-field">
        <n-input
          v-model:value="description"
          placeholder="描述这次改动，例如：修复导出 CSV 时列错位"
          @keyup.enter="submit"
        />
        <!-- 计数只在该写的时候出现：空表单上挂一个 0 / 72 只是白多一行灰字 -->
        <div v-if="subjectLength" class="counter" :class="{ over: overLong }">
          <span :title="overLong ? '超长只告警，不拦截' : '标题长度'">
            {{ subjectLength }} / {{ spec?.subjectMaxLength ?? 72 }}
          </span>
        </div>
      </div>

      <n-input
        v-model:value="body"
        type="textarea"
        placeholder="正文（可选）：一行一个要点，如 1. 修复导出列错位"
        :autosize="{ minRows: 3, maxRows: 8 }"
      />

      <n-input
        v-model:value="footer"
        type="textarea"
        placeholder="脚注（可选）：Refs: #123 / Closes: #456"
        :autosize="{ minRows: 2, maxRows: 4 }"
      />

      <!-- 不写死宽度：表单栏最窄 290px，固定 320px 的输入框会把这一栏撑出横向滚动条 -->
      <n-input
        v-if="spec?.taskIdPattern"
        v-model:value="taskId"
        :placeholder="`任务 ID，本仓库要求匹配 ${spec?.taskIdPattern ?? ''}`"
      />

      <div v-if="preview" class="preview">
        <div class="preview-label">最终提交信息</div>
        <pre class="preview-text">{{ preview }}</pre>
      </div>

      <!-- 空草稿不摆校验结果：这时候"提交标题为空"是必然的，说它等于什么都没说 -->
      <div v-if="!draftEmpty && (blockers.length || warnings.length)" class="violations">
        <div v-for="item in [...blockers, ...warnings]" :key="item.reason" class="violation">
          <n-tag :type="item.blocking ? 'error' : 'warning'" size="small" :bordered="false">
            {{ item.blocking ? "拦截" : "告警" }}
          </n-tag>
          <div class="violation-text">
            <span class="violation-title">{{ item.title }}</span>
            <span class="muted">{{ item.hint }}</span>
          </div>
        </div>
      </div>
      <div v-else-if="outcome?.conformant" class="muted">这条信息符合本仓库规范</div>

      <n-alert v-if="error" type="error" :title="error.message">
        <div>错误码：{{ error.code }}</div>
        <div v-if="error.detail" class="detail-label">
          {{ error.code === "hook_failed" ? "钩子输出" : "原始输出" }}
        </div>
        <pre v-if="error.detail" class="raw-output">{{ error.detail }}</pre>
      </n-alert>

      <!--
        按钮一行、说明一行。三个按钮加一段说明挤在同一行时，430px 的表单栏放不下，
        说明会被折到第二行、还和按钮左边缘错开；按钮尺寸不统一也会高低不齐。
      -->
      <div class="action-block">
        <div class="actions">
          <n-button
            size="small"
            type="primary"
            :disabled="!canSubmit"
            :loading="submitting"
            @click="submit"
          >
            {{ amend ? "修订提交" : "提交" }}
          </n-button>
          <n-button
            size="small"
            :disabled="!spec || aiGenerating || !aiEnabled"
            :loading="aiGenerating"
            :title="aiEnabled ? '根据已暂存的改动生成提交信息' : '先在设置里配置 AI 模型'"
            @click="onAiGenerate()"
          >
            AI 生成
          </n-button>
          <n-button
            size="small"
            :disabled="!spec || locked || submitting || empty"
            :title="
              empty
                ? '工作区没有未提交的改动'
                : aiEnabled
                  ? '切到拆分工作台，把全部未提交改动按功能点拆成多条提交'
                  : 'AI 未配置时也可以切过去手动分组'
            "
            @click="emit('open-split')"
          >
            拆分提交
          </n-button>
          <n-button
            size="small"
            :loading="templateLoading"
            title="从仓库的 commit.template 载入提交信息模板"
            @click="onLoadTemplate"
          >
            模板
          </n-button>
        </div>
        <label v-if="!splitting && !locked" class="amend">
          <n-checkbox v-model:checked="amend" :disabled="submitting" />
          修订最近一次提交（--amend）
        </label>
        <!-- 说明按重要程度三选一：卡在半路的操作 > 拦截级问题 > AI 未配置 -->
        <div v-if="locked" class="action-note">
          有操作卡在半路，先完成或中止（见顶部提示条），期间不能提交
        </div>
        <div v-else-if="!draftEmpty && !outcome?.conformant" class="action-note">
          {{ checking ? "校验中" : "有拦截级问题，改完再提交" }}
        </div>
        <div v-else-if="!aiEnabled" class="action-note">AI 模型未配置，见设置</div>
      </div>

      <n-alert v-if="aiError" type="warning" :bordered="false">{{ aiError }}</n-alert>
    </n-space>

    <!-- AI 结果：确认后才填表，覆盖草稿这件事必须由用户按过键才发生 -->
    <n-modal
      :show="aiModalOpen"
      preset="card"
      :title="aiGenerating ? 'AI 正在生成…' : 'AI 生成的提交信息'"
      class="ai-modal"
      :bordered="false"
      :mask-closable="false"
      @update:show="(value: boolean) => !value && closeAiResult()"
    >
      <n-space vertical size="small">
        <!-- 生成中：流式显示模型正在写的内容，并可随时取消 -->
        <template v-if="aiGenerating">
          <div class="ai-stream-label">
            {{ aiStream ? "模型正在输出（确认前不会写入表单）" : "等待模型响应…" }}
          </div>
          <pre class="ai-stream">{{ aiStream || "…" }}</pre>
          <n-space justify="end">
            <n-button size="small" @click="cancelAi">取消生成</n-button>
          </n-space>
        </template>

        <template v-else-if="aiResult">
          <n-alert v-if="aiWillOverwrite" type="info" :bordered="false">
            填入会覆盖当前已写的描述与正文。
          </n-alert>
          <n-alert v-if="aiReused" type="info" :bordered="false">
            暂存区改动与上次生成时相同，已复用上次结果；想重新问模型点「重新生成」。
          </n-alert>
          <n-alert v-if="aiShrinkHint" type="warning" :bordered="false">
            {{ aiShrinkHint }}
          </n-alert>
          <n-alert v-if="!aiResult.type" type="warning" :bordered="false">
            模型给的 type 不在本仓库白名单内，请在上面手选一个。
          </n-alert>
          <div v-if="aiTemplateFooter" class="muted">
            填入时脚注框会补上模板里的固定脚注：{{ aiTemplateFooter }}
          </div>

          <!-- 字段直接可编辑：不让人为了改一个字先填回表单再改 -->
          <div class="identity-row">
            <div class="identity-cell">
              <n-select
                v-model:value="aiResult.type"
                :options="typeOptions"
                placeholder="type"
                filterable
                :tag="typeOptions.length === 0"
              />
            </div>
            <div class="identity-cell">
              <n-auto-complete
                v-model:value="aiResult.scope"
                :options="scopeOptions"
                placeholder="scope（可选）"
                clearable
              />
            </div>
          </div>
          <div class="desc-field">
            <n-input v-model:value="aiResult.description" placeholder="描述" />
            <div class="counter" :class="{ over: aiHeaderOver }">
              <span :title="aiHeaderOver ? '超长只告警，不拦截' : '标题长度'">
                {{ aiHeaderLength }} / {{ spec?.subjectMaxLength ?? 72 }}
              </span>
            </div>
          </div>
          <n-input
            v-model:value="aiResult.body"
            type="textarea"
            placeholder="正文（可选）"
            :autosize="{ minRows: 3, maxRows: 8 }"
          />

          <!-- 用真实内核校验弹窗里的草稿，改完立刻知道能不能过 -->
          <div v-if="aiBlockers.length || aiWarnings.length" class="violations">
            <div v-for="item in [...aiBlockers, ...aiWarnings]" :key="item.reason" class="violation">
              <n-tag :type="item.blocking ? 'error' : 'warning'" size="small" :bordered="false">
                {{ item.blocking ? "拦截" : "告警" }}
              </n-tag>
              <div class="violation-text">
                <span class="violation-title">{{ item.title }}</span>
                <span class="muted">{{ item.hint }}</span>
              </div>
            </div>
          </div>
          <div v-else-if="aiOutcome?.conformant" class="muted">这条信息符合本仓库规范</div>

          <details class="ai-raw-wrap">
            <summary>模型原文</summary>
            <pre class="ai-raw">{{ aiResult.raw }}</pre>
          </details>

          <n-alert v-if="aiError" type="warning" :bordered="false">{{ aiError }}</n-alert>

          <n-space justify="space-between" align="center">
            <n-space size="small">
              <n-button
                size="small"
                :disabled="aiGenerating"
                title="让模型把这条信息改短一些"
                @click="onAiRefine('shorter')"
              >
                更短
              </n-button>
              <n-button
                size="small"
                :disabled="aiGenerating"
                title="让模型写得更具体一些"
                @click="onAiRefine('detailed')"
              >
                更具体
              </n-button>
            </n-space>
            <n-space size="small">
              <n-button size="small" quaternary @click="closeAiResult">丢弃</n-button>
              <n-button size="small" @click="onAiGenerate(true)">重新生成</n-button>
              <n-button size="small" type="primary" :disabled="aiChecking" @click="applyAiResult">
                填入表单
              </n-button>
            </n-space>
          </n-space>
        </template>
      </n-space>
    </n-modal>
  </n-card>
</template>

<style scoped>
/* type / scope 并排等宽：多出来的宽度给 scope 看历史值，而不是留成一截空白 */
.identity-row {
  display: flex;
  gap: 8px;
}

.identity-cell {
  flex: 1 1 0;
  min-width: 0;
}

/* naive 的 select / auto-complete 根节点默认按内容宽，放进格子要显式铺满 */
.identity-cell > * {
  width: 100%;
}

/* 描述 + 右对齐的计数：计数自己不再独占一行 */
.desc-field {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.counter {
  align-self: flex-end;
  font-size: 11px;
  line-height: 1.4;
  color: var(--text-3);
}

.counter.over {
  color: var(--warn-text);
}

/* 按钮与说明归成一组，外层 n-space 只按一次间距算 */
.action-block {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.action-note {
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-3);
}

.preview {
  border: 1px dashed var(--border);
  border-radius: 6px;
  padding: 8px 10px;
}

.preview-label {
  font-size: 12px;
  opacity: 0.65;
  margin-bottom: 4px;
}

.preview-text {
  margin: 0;
  font-size: 12px;
  white-space: pre-wrap;
  word-break: break-word;
}

.violations {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.violation {
  display: flex;
  align-items: flex-start;
  gap: 8px;
}

.violation-text {
  display: flex;
  flex-direction: column;
  font-size: 12px;
  line-height: 1.5;
}

.violation-title {
  font-weight: 600;
}

.muted {
  font-size: 12px;
  opacity: 0.7;
}

.raw-output {
  margin: 8px 0 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}

.ai-raw {
  margin: 0;
  padding: 8px 10px;
  border: 1px dashed var(--border);
  border-radius: 6px;
  white-space: pre-wrap;
  word-break: break-word;
  font-size: 12px;
  line-height: 1.6;
}

.ai-stream-label {
  font-size: 12px;
  color: var(--text-3);
}

.ai-stream {
  margin: 0;
  padding: 8px 10px;
  border: 1px dashed var(--border);
  border-radius: 6px;
  min-height: 72px;
  max-height: 260px;
  overflow: auto;
  white-space: pre-wrap;
  word-break: break-word;
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-1);
}

.ai-raw-wrap {
  font-size: 12px;
}

.ai-raw-wrap > summary {
  cursor: pointer;
  color: var(--text-3);
  user-select: none;
  margin-bottom: 6px;
}

.amend {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-top: 8px;
  font-size: 11px;
  color: var(--text-2);
  cursor: pointer;
}

.detail-label {
  margin-top: 4px;
  font-size: 11px;
  color: var(--text-2);
}
</style>

<style>
/* 弹窗卡片在 body 里，scoped 样式盖不到，宽度与内边距在全局里定 */
.n-card.ai-modal {
  width: 620px;
  max-width: 90vw;
}
</style>
