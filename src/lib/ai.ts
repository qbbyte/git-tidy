/**
 * AI 提交信息生成的纯逻辑：配置校验、endpoint 归一、提示词拼装、返回文本解析、type 收敛。
 *
 * 放在 `lib/` 而不是 `api/`：这一层不碰网络也不碰 IPC，提示词与解析是整个功能里最容易
 * 悄悄坏掉的两段（模型改口风就解析不出来），必须能脱离界面单独看、单独验。
 */

/** 用户可填的 OpenAI 兼容接入配置，落在 preferences.json（见 `store/prefs.rs`）。 */
export interface AiConfig {
  /** `/chat/completions` 的基址。可填 `https://host/v1`，也可直接粘完整 URL */
  endpoint: string;
  apiKey: string;
  model: string;
  /** 送进提示词的 diff 字符预算。0 或缺失按 `MAX_DIFF_CHARS` 算（老配置文件没有这一项） */
  diffBudget: number;
}

/** 预算下限：再小就只剩文件头和统计，模型只能凭文件名猜 */
export const MIN_DIFF_BUDGET = 2_000;

/** 预算上限：再大既烧钱又容易撞上 60 秒空闲超时 */
export const MAX_DIFF_BUDGET = 120_000;

/**
 * 实际要用的预算。
 *
 * 前后端都夹一次不是重复：Rust 侧夹的是**落盘的**值，这里夹的是**这一份**值——
 * 老配置文件没有 `diffBudget`（读到 undefined）、手改过的文件、以及别处传来的对象
 * 都得在这条路上能跑，不能指望调用方先规范化。
 */
export function budgetOf(config: Pick<AiConfig, "diffBudget">): number {
  const value = Math.round(config.diffBudget ?? 0);
  if (!Number.isFinite(value) || value <= 0) return MAX_DIFF_CHARS;
  return Math.min(MAX_DIFF_BUDGET, Math.max(MIN_DIFF_BUDGET, value));
}

/** 一次生成的结果。字段与提交表单一一对应，填回时不需要再翻译。 */
export interface GeneratedCommit {
  /** 不在仓库白名单内（或模型没给）时留 null，由用户手选，不硬塞一个不合规的 type */
  type: string | null;
  scope: string;
  description: string;
  body: string;
  /** 模型返回的原文，用于在弹窗里原样展示与"保留以便排查" */
  raw: string;
}

/**
 * header 的长度上限（字符数，一个汉字算 1）。
 *
 * git 习惯说的 72 是 ASCII 字符宽度：一个汉字在终端里占两格，照 72 写会得到一句
 * 四十来字的描述，`git log --oneline` 直接截成「…」。50 相当于 25 个汉字，够写清楚。
 */
export const HEADER_MAX = 50;

/** 正文每条的字符上限，同理 */
const BODY_LINE_MAX = 40;

/**
 * 这些词出现在描述里等于没说：它们不指任何具体行为，却极容易被模型当成安全答案。
 * 只收「一眼判定其空」的，别把正常的「优化查询」这种带宾语的也误伤。
 */
const CLICHE = [
  "优化代码",
  "修改代码",
  "更新文件",
  "完善代码",
  "调整代码",
  "若干处",
  "一些改动",
  "提升体验",
  "提升用户体验",
];

/**
 * 「改了一些东西」式写法：动词 + 虚指数量词。比逐个词列更耐造——模型换一个字就不再命中，
 * 但句式是稳定的。
 */
const VAGUE_DESCRIPTION = /(修改|更新|调整|优化|完善)了?(一些|若干|部分|相关|多个|一下)/;

/**
 * 事后检查：挑出**客观可判**的几条毛病。
 *
 * 只在规则能判的地方拦：长度、空、套话、"本次"开头。写得好不好不在这层管——
 * 前者能靠一次重试修好，后者只能交给人改。
 *
 * 返回问题清单（一顿号分隔），没问题返回 null。
 */
export function reviewCommit(info: GeneratedCommit): string | null {
  const issues: string[] = [];
  if (!info.type) issues.push("没有给出合法的 type");
  if (!info.description.trim()) issues.push("描述是空的");

  const header = headerOf(info);
  if (header.length > HEADER_MAX) {
    issues.push(`header 共 ${header.length} 个字符，超过 ${HEADER_MAX}，在 git log 里会被截断`);
  }
  const cliche = CLICHE.find((word) => info.description.includes(word));
  if (cliche) issues.push(`描述里的「${cliche}」是空话，没说清改出了什么`);
  else if (VAGUE_DESCRIPTION.test(info.description)) {
    issues.push("描述只说「改了一些东西」，没说清具体改了什么");
  }

  if (/^(本次|此次|这个提交|这条提交)/.test(info.description.trim())) {
    issues.push("描述以「本次 / 此次」开头");
  }
  const tooLong = info.body
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line !== "")
    .find((line) => line.length > BODY_LINE_MAX);
  if (tooLong) issues.push(`正文有一行 ${tooLong.length} 个字符，超过 ${BODY_LINE_MAX}`);

  return issues.length === 0 ? null : issues.join("；");
}

/** 拼回最终会落进 git log 的第一行，用来量长度 */
export function headerOf(info: GeneratedCommit): string {
  const scope = info.scope.trim() === "" ? "" : `(${info.scope.trim()})`;
  return `${info.type ?? ""}${scope}: ${info.description.trim()}`;
}

/**
 * 重试提示词：把上一轮的回答原样带回去，只指出问题。
 *
 * 好处是不必重发 diff——对话里上一轮的用户消息还在，模型自己看得到；
 * 而"哪里不合格"说具体（几个字符、哪个词），比让它再猜一遍有效。
 */
export function buildRetryPrompt(previous: string, problem: string): string {
  return [
    "你上一次的输出是：",
    previous.trim(),
    "",
    `这次输出不满足要求，问题在：${problem}。`,
    `请重写一遍：header 控制在 ${HEADER_MAX} 个字符以内，描述具体说清这次改动带来了什么，不要空话。`,
    "只输出提交信息本身，不要解释。",
  ].join("\n");
}

/** 结果不理想时的两个常见方向：太长、太笼统 */
export type RefineKind = "shorter" | "detailed";

/**
 * 微调提示词。接在上一轮对话后面发出去，所以 diff 不用重发——
 * 模型自己看得到首轮的用户消息。比"重新生成"更可控：它只改被点名的那个毛病，
 * 不会把已经写对的部分也重新摇一遍。
 */
export function buildRefinePrompt(kind: RefineKind): string {
  if (kind === "shorter") {
    return [
      "上面这条提交信息太长了，请改得更简短。",
      "要求：保留核心行为与关键对象，header 尽量控制在 30 个字符以内；正文能省就省，最多留一条；",
      "不要改变 type 的含义，不要新增 diff 里没有的内容。只输出提交信息本身，不要解释。",
    ].join("\n");
  }
  return [
    "上面这条提交信息太笼统了，请写得更具体。",
    "要求：点明改了哪个模块 / 哪个行为、带来了什么效果或修掉了什么场景下的问题；",
    "只使用 diff 与概览里确实有的信息，不要编造；header 仍不超过 50 个字符。只输出提交信息本身，不要解释。",
  ].join("\n");
}

/**
 * 从 `commit.template` 里抽出固定脚注行（Signed-off-by / Refs / Closes / Fixes / BREAKING CHANGE）。
 *
 * 模板里的这些行是仓库要求必须带的固定文本（签名、关联单号），模型不该去改写或编造，
 * 所以在提示词里让模型别写，由表单在填入时原样补进脚注框。
 * 判定规则与 CommitForm 的「载入模板」保持一致：遇到第一条脚注行后，其后非空行都算脚注。
 */
export function templateFooters(template: string): string {
  const lines = template.replace(/\r\n/g, "\n").split("\n");
  const footers: string[] = [];
  let inFooter = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (/^(Refs|BREAKING CHANGE|Closes|Fixes|Signed-off-by):/.test(trimmed)) {
      inFooter = true;
    }
    if (inFooter && trimmed) footers.push(trimmed);
  }
  return footers.join("\n");
}

/** 校验三件套是否填全。返回错误文案，OK 时返回 null。 */
export function validateConfig(config: AiConfig): string | null {
  if (!config.endpoint.trim()) return "AI 未配置：请先在设置里填写 Base URL";
  // 协议只放行 http/https：本地 Ollama 是 http，云端服务是 https，都在里面；
  // 而 `file://` 这类不该出现在一个"往哪发请求"的输入框里
  if (!/^https?:\/\//i.test(config.endpoint.trim())) {
    return "Base URL 必须以 http:// 或 https:// 开头";
  }
  if (!config.apiKey.trim()) return "AI 未配置：请先在设置里填写 API Key";
  if (!config.model.trim()) return "AI 未配置：请先在设置里填写模型名";
  return null;
}

/**
 * 把用户填的 endpoint 归一成"实际请求的 URL"。
 *
 * 两种填法都得认：填到 `/v1` 就补 `/chat/completions`；整条 URL 粘进来就原样用。
 * 用户从各家文档里复制粘贴，粘到哪一步全凭运气，让他自己判断后缀属于我们的错。
 */
export function normalizeEndpoint(raw: string): string {
  const endpoint = raw.trim().replace(/\/+$/, "");
  if (/\/chat\/completions$/i.test(endpoint)) return endpoint;
  return `${endpoint}/chat/completions`;
}

/**
 * 抹掉错误文本里可能出现的 key。
 *
 * 有些网关在 4xx 的响应体里原样回显请求头，那段文本会一路走到界面上，而界面上还带着
 * 用户刚填的明文 key。报错文案会被截图、被粘进 issue，所以这里默认抹掉。
 */
export function redactKey(text: string, config: AiConfig): string {
  const key = config.apiKey.trim();
  if (!key) return text;
  return text.split(key).join("***");
}

/**
 * 送进提示词的 diff 总预算（字符数）。
 *
 * 超了不是静默截断：压缩过程会在 `buildPrompt` 里明说，界面也会显示"已压缩"，
 * 因为模型只看到一部分这件事必须让人看见——否则它会对着半张 diff 编一个看起来很
 * 自信的提交说明。
 *
 * 注意它现在是**总预算**而不是"前 N 个字符"：`shrinkDiff` 会先把这笔钱按文件分，
 * 保证每个改了文件的都露头（以前的写法是硬切，第 3 个文件之后连文件名都进不了提示词）。
 */
export const MAX_DIFF_CHARS = 12000;

/**
 * 拆分分组的单独预算，比单条提交信息小一半。
 *
 * 分组要回答的是"哪些文件属于同一个功能点"，依据是完整文件清单 + 每个文件改了多少；
 * diff 正文只是辅助。提示词短一半，模型吐得更快（长提交很容易撞上超时），
 * 也不会把真正想看的那点正文挤掉——文件清单本来就不参与压缩，覆盖范围不受影响。
 */
export const GROUP_MAX_DIFF_CHARS = 6000;

/**
 * 这一类文件的逐行内容对"写提交信息"没有价值，只会把额度吃光：
 * 锁文件是包管理器算出来的，产物是编译器吐出来的。它们仍然要出现在提示词里
 * （否则模型不知道这次还改了依赖），但只给文件名 + 增删统计。
 */
const NOISE_FILE = [
  /(^|\/)(package-lock\.json|npm-shrinkwrap\.json|yarn\.lock|pnpm-lock\.yaml|bun\.lockb?)$/,
  /(^|\/)(Cargo\.lock|Gemfile\.lock|composer\.lock|poetry\.lock|Pipfile\.lock|go\.sum|flake\.lock)$/,
  /\.min\.(js|css)$/,
  /\.(map|snap)$/,
  /(^|\/)(dist|build|out|coverage|target)\/.+$/,
];

/** 一次压缩的结果。字段是给界面用的：它得说清楚"有多少文件没给全、为什么"。 */
export interface ShrunkDiff {
  text: string;
  /** 送进模型的不是完整 diff（无论是因为切了正文，还是折叠了锁文件） */
  truncated: boolean;
  /** 正文被额度切短的文件数 */
  clippedFiles: number;
  /** 锁文件 / 生成物：正文整块折叠掉的文件数 */
  foldedFiles: number;
  /** 连文件头和统计都没放进去的文件数（几百个文件的极端情况） */
  skippedFiles: number;
}

/** 一个文件的段落：头部元信息（diff --git / index / --- / +++）+ hunk 正文 */
interface DiffChunk {
  path: string;
  head: string;
  body: string;
  noise: boolean;
}

function isNoiseFile(path: string): boolean {
  return NOISE_FILE.some((pattern) => pattern.test(path));
}

/**
 * 按 `diff --git` 把整片 diff 切成一个文件一段。
 *
 * 头部取到第一个 `@@` 之前而不是"前 4 行"：新增文件有 `new file mode`、重命名有
 * `rename from/to`、二进制只有一句 `Binary files differ`——行数都不一样，按行数切会
 * 把 `+++` 行切进正文里，统计就错了。
 */
function splitDiff(diff: string): DiffChunk[] {
  return diff
    .split(/^(?=diff --git )/m)
    .filter((block) => block.trim() !== "")
    .map((block) => {
      const lines = block.split("\n");
      const at = lines.findIndex((line) => line.startsWith("@@"));
      const head = (at === -1 ? lines : lines.slice(0, at)).join("\n");
      const body = at === -1 ? "" : lines.slice(at).join("\n");
      const named = block.match(/^diff --git a\/(.+?) b\/(.+)$/m);
      const path = named?.[2] ?? "(未知文件)";
      return { path, head, body, noise: isNoiseFile(path) };
    });
}

function countChanges(body: string) {
  let added = 0;
  let deleted = 0;
  let hunks = 0;
  for (const line of body.split("\n")) {
    if (line.startsWith("@@")) hunks += 1;
    else if (line.startsWith("+")) added += 1;
    else if (line.startsWith("-")) deleted += 1;
  }
  return { added, deleted, hunks };
}

/**
 * 挂在每个文件头后面的一行说明：即使正文一个字都没给，模型也知道这个文件改了多少。
 *
 * `keys` 是被截断时从**完整正文**里抽出来的结构行（函数/接口/路由/注释）。它比正文切片
 * 值钱得多：两百行改动里，模型真正需要的是「改了哪几个方法」，而不是 import 段的前 80 字。
 */
function summaryLine(
  stat: { added: number; deleted: number; hunks: number },
  folded: boolean,
  clipped: boolean,
  keys: string[] = [],
): string {
  const scale = `+${stat.added} −${stat.deleted}`;
  const base = folded
    ? `（锁文件 / 生成物，${stat.hunks} 个 hunk 的正文已折叠：${scale}）`
    : clipped
      ? `（${stat.hunks} 个 hunk，${scale}；正文只给了每处改动附近几行）`
      : `（${stat.hunks} 个 hunk，${scale}）`;
  return keys.length > 0 ? `${base}\n关键行：${keys.join("；")}` : base;
}

/** 关键行最多留几条：再多就退化成把正文抄一遍，还挤掉真正的正文额度 */
const KEY_MAX = 4;

/** 单独一行最长多少字符，超了截断——这一行是"认得出是哪个函数"，不是代码本身 */
const KEY_LINE_MAX = 60;

/** 一条新增行像不像"结构声明"：认得出来的才值得进关键行 */
const KEY_PATTERNS = [
  /^\s*(export\s+)?(default\s+)?(async\s+)?(function|class|interface|type|enum|struct|impl|fn|def)\b/,
  /^\s*(export\s+)?(const|let|var)\s+[A-Za-z_$][\w$]*\s*[=:]/,
  /^\s*(public|private|protected|internal|static)\s+[\w<>[\], .]+\s+\w+\s*\(/,
  /^\s*<[A-Za-z][\w.-]*(\s|\/?>)/,
  /^\s*(defineProps|defineEmits|defineModel)\b/,
  /^\s*(app|router|api)\.(get|post|put|delete|patch|use|push)\b/,
  /^\s*(path|name|component)\s*[:=]/,
  /^\s*@[A-Za-z]\w*/, // 装饰器 / Java 注解
];

/** 带中文的注释行：写 diff 的人往往把"为什么这么改"留在注释里 */
function isChineseComment(text: string): boolean {
  return /^\s*(\/\/|\/\*|\*|#|--|<!--)\s*\S*[\u4e00-\u9fa5]/.test(text);
}

function isKeyLine(text: string): boolean {
  return KEY_PATTERNS.some((pattern) => pattern.test(text)) || isChineseComment(text);
}

/**
 * 从一个文件的完整正文里抽「关键行」。
 *
 * 优先新增行（改动意图基本都在新增里）；一条都抽不到时退回删除行——纯删除的提交
 * （删接口、删路由）同样要能看出删了什么。
 */
function keyLinesOf(body: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  const lines = body.split("\n");

  const collect = (prefix: string) => {
    for (const raw of lines) {
      if (out.length >= KEY_MAX) return;
      if (!raw.startsWith(prefix)) continue;
      const text = raw.slice(1).trim();
      // `+++` / `---` 是文件头，`@@` 是定位，都不是内容
      if (text === "" || text.startsWith("+++") || text.startsWith("---")) continue;
      if (!isKeyLine(text)) continue;
      const short = text.length > KEY_LINE_MAX ? `${text.slice(0, KEY_LINE_MAX)}…` : text;
      if (seen.has(short)) continue;
      seen.add(short);
      out.push(short);
    }
  };

  collect("+");
  if (out.length === 0) collect("-");
  return out;
}

/** 一个文件里最多摆几个 hunk：再多就只留头尾，中间的按数量说明 */
const MAX_HUNKS = 8;

/** 正文按 hunk 切开。没有 `@@` 的（二进制、纯差异说明）整段当一个 hunk */
function splitHunks(body: string): string[] {
  const parts = body.split(/^(?=@@)/m).filter((part) => part.trim() !== "");
  if (parts.length > 0) return parts;
  return body.trim() === "" ? [] : [body];
}

/** 一行是不是改动（`+++` / `---` 是文件头，`@@` 是定位，都不算） */
function isChangeLine(line: string): boolean {
  if (line.startsWith("+++") || line.startsWith("---") || line.startsWith("@@")) return false;
  return line.startsWith("+") || line.startsWith("-");
}

/** 从第 from 行起按字符额度取行，返回取到的行与停在哪一行 */
function takeLines(
  lines: string[],
  from: number,
  quota: number,
): { taken: string[]; next: number } {
  const taken: string[] = [];
  let used = 0;
  let index = from;
  while (index < lines.length) {
    const cost = lines[index].length + (taken.length > 0 ? 1 : 0);
    if (used + cost > quota) break;
    taken.push(lines[index]);
    used += cost;
    index += 1;
  }
  return { taken, next: index };
}

/**
 * 截一个 hunk。默认从头取；**如果取出来的全是没改动的上下文，就从第一处改动前一行重取**。
 *
 * 这条兜底不是锦上添花：git 的 hunk 前面是定位用的上下文，一个 40 行的 hunk 里
 * 前十几行可能一行没改，截出来的"开头"全是没动的代码——模型看完只会说
 * 「调整了分页查询」这种谁都能说的话。
 *
 * 不管怎么取，返回的一定不超过额度：跳过的行两头都标出来，绝不在"挪了窗口"之后
 * 把整个 hunk 原样吐回去（那等于当场把预算撑爆）。
 */
function clipHunk(hunk: string, quota: number): string {
  const lines = hunk.split("\n");
  // `@@` 那一行是这个 hunk 的坐标，永远留着：丢了它，模型看到的就是一段没有来处的代码
  const header = lines[0]?.startsWith("@@") ? lines[0] : null;

  const head = takeLines(lines, 0, quota);
  let from = 0;
  if (!head.taken.some(isChangeLine)) {
    const first = lines.findIndex((line, index) => index > 0 && isChangeLine(line));
    if (first > 0) from = Math.max(header ? 1 : 0, first - 3);
  }

  if (from === 0) {
    if (head.next >= lines.length) return hunk;
    return [...head.taken, `…（下面省略 ${lines.length - head.next} 行）`].join("\n");
  }

  // 平移过窗口：`@@` 头 + 「上面省略 N 行」也要吃额度，先扣掉
  const budget = Math.max(0, quota - (header ? header.length + 1 : 0) - 14);
  const { taken, next } = takeLines(lines, from, budget);
  if (taken.length === 0) return header ?? "";
  const above = from - (header ? 1 : 0);
  return [
    ...(header ? [header] : []),
    ...(above > 0 ? [`…（上面省略 ${above} 行）`] : []),
    ...taken,
    ...(next < lines.length ? [`…（下面省略 ${lines.length - next} 行）`] : []),
  ].join("\n");
}

/**
 * 额度不够时按 hunk 分配，而不是从整个文件的正文上切一刀。
 *
 * 只留开头的问题很实在：改动往往集中在某个方法里，而它可能落在截断线之后——
 * 于是一个改了两百行的文件，模型只看到文件顶部的 import，写出来就是「修改了 xxx」。
 * 按 hunk 分，每一处改动都露头，看到的是「改了几处、每处长什么样」。
 */
function clipBody(body: string, grant: number): string {
  const hunks = splitHunks(body);
  if (hunks.length <= 1) return body.slice(0, grant);

  let picked = hunks;
  if (hunks.length > MAX_HUNKS) {
    const half = MAX_HUNKS / 2;
    picked = [
      ...hunks.slice(0, half),
      `…（中间省略 ${hunks.length - MAX_HUNKS} 个 hunk）`,
      ...hunks.slice(hunks.length - half),
    ];
  }

  // 每个 hunk 后面可能要多加一行省略标记，先把这笔固定开销从额度里扣掉。
  // 按 `…（此处省略 1234 行）` 估：估宽不估窄，窄了就会在组装时触发兜底截断
  const room = Math.max(0, grant - picked.length * 20);
  const grants = fairShare(
    picked.map((hunk) => hunk.length),
    room,
  );

  return picked
    .map((hunk, index) => {
      const quota = grants[index];
      if (quota <= 0) return "";
      if (quota >= hunk.length) return hunk;
      return clipHunk(hunk, quota);
    })
    .filter((part) => part !== "")
    .join("\n");
}

/**
 * 把额度按"最大最小公平"分给各个文件：每人先按人头均分，吃饱的人把余量让出来。
 *
 * 这样做的理由是**覆盖优先于深度**：模型知道"这次还改了 RefPanel"远比"App.vue 的
 * 每一行都看到了"重要——前者决定 header 该不该带 scope、正文要不要分条。
 */
function fairShare(demand: number[], room: number): number[] {
  const grants = demand.map(() => 0);
  let left = room;
  let pending = demand.map((need, index) => (need > 0 ? index : -1)).filter((index) => index >= 0);
  while (pending.length > 0) {
    const share = Math.floor(left / pending.length);
    if (share <= 0) break;
    const hungry: number[] = [];
    for (const index of pending) {
      const give = Math.min(demand[index] - grants[index], share);
      grants[index] += give;
      left -= give;
      if (grants[index] < demand[index]) hungry.push(index);
    }
    pending = hungry;
  }
  return grants;
}

/**
 * 压缩送进模型的 diff：给每个文件留头 + 统计，正文按额度公平分配。
 *
 * `budget` 默认是 `MAX_DIFF_CHARS`；拆分分组会传更小的 `GROUP_MAX_DIFF_CHARS`。
 *
 * 旧的写法是 `diff.slice(0, MAX_DIFF_CHARS)`——一刀切在第 N 个字符上，切点之后的文件
 * 连名字都进不了提示词，模型于是对着一小半改动写说明（实测一次 6 文件的提交里，
 * 后 4 个文件全部消失）。现在的顺序是：
 *
 * 1. 没超预算就原样返回（大多数提交走这条，提示词里不会有任何额外说明）；
 * 2. 超了：锁文件 / 生成物先折叠成"文件名 + 增删统计"；
 * 3. 剩下的额度按文件均分，饿的让给没吃饱的（`fairShare`）；
 * 4. 文件内部再按 hunk 分一次，让这一处处的改动都露头，而不是只看见文件开头；
 * 5. 正文被截断的文件，从完整正文里抽几条「关键行」（函数/接口/路由/中文注释）附在统计后面——
 *    模型据此知道改了哪几个方法，这是切片给不了的；
 * 6. 仍有文件放不下就连头部一起丢，并计入 `skippedFiles`。
 *
 * 任何一步动了内容，`truncated` 都为 true——界面据此提示用户，不静默。
 */
export function shrinkDiff(diff: string, budget: number = MAX_DIFF_CHARS): ShrunkDiff {
  if (diff.length <= budget) {
    return { text: diff, truncated: false, clippedFiles: 0, foldedFiles: 0, skippedFiles: 0 };
  }

  const chunks = splitDiff(diff);
  if (chunks.length === 0) {
    return {
      text: diff.slice(0, budget),
      truncated: true,
      clippedFiles: 0,
      foldedFiles: 0,
      skippedFiles: 0,
    };
  }

  const stats = chunks.map((chunk) => countChanges(chunk.body));
  const demand = chunks.map((chunk) => (chunk.noise ? 0 : chunk.body.length));
  // 固定开销：每块的文件头 + 摘要行 + 3 个换行（块内两个、块间一个），且摘要行按**最长**
  // 的那种估（正文被切过 / 被折叠的版本）。估宽不估窄——窄了就会在组装时触发兜底截断，
  // 白白把一个正文还放得下的文件切掉。
  const fixedCost = chunks.reduce(
    (sum, chunk, index) =>
      sum + chunk.head.length + summaryLine(stats[index], chunk.noise, !chunk.noise).length + 3,
    0,
  );
  const grants = fairShare(demand, Math.max(0, budget - fixedCost));

  const parts: string[] = [];
  let used = 0;
  let clippedFiles = 0;
  let foldedFiles = 0;
  let skippedFiles = 0;

  for (let index = 0; index < chunks.length; index++) {
    const chunk = chunks[index];
    // 关键行从**完整正文**里读，不受额度影响；但它的长度要从这文件自己的额度里扣，
    // 不从别人的碗里拿——否则一个文件的关键行会挤掉另一个文件的正文
    const keys =
      !chunk.noise && grants[index] < chunk.body.length ? keyLinesOf(chunk.body) : [];
    const reserve = keys.length === 0 ? 0 : keys.join("；").length + 5;
    const grant = Math.max(0, grants[index] - reserve);
    const clipped = grant < chunk.body.length;
    let piece = [
      chunk.head,
      summaryLine(stats[index], chunk.noise, clipped, keys),
      grant > 0 ? clipBody(chunk.body, grant) : "",
    ]
      .filter((value) => value !== "")
      .join("\n");

    // 固定开销已经算进预算，正常路径不会走到下面这两个分支：只有病态输入才会——
    // 整片当成一个文件（没有 `diff --git` 段头）、或者文件多到光文件头就超预算。
    const room = budget - used - 1;
    if (room <= 0) {
      skippedFiles += 1;
      continue;
    }
    let cut = clipped;
    if (piece.length > room) {
      piece = `${piece.slice(0, Math.max(0, room - 20))}\n…（已省略）`;
      cut = true;
    }

    parts.push(piece);
    used += piece.length + 1;
    if (chunk.noise) foldedFiles += 1;
    else if (cut) clippedFiles += 1;
  }

  if (skippedFiles > 0) {
    parts.push(`（另有 ${skippedFiles} 个文件的 diff 未纳入：整片改动超过预算太多）`);
  }

  return { text: parts.join("\n"), truncated: true, clippedFiles, foldedFiles, skippedFiles };
}

/** 文件在 diff 头里能认出来的状态；认不出就按"修改"写 */
function statusOf(head: string): string {
  if (/^new file mode/m.test(head)) return "新增";
  if (/^deleted file mode/m.test(head)) return "删除";
  if (/^rename from/m.test(head)) return "重命名";
  return "修改";
}

/** 概览最多列这么多个文件：再多就只给总数，把预算留给 diff 正文 */
const MAX_MANIFEST_FILES = 40;

/**
 * 给模型看的"这次改了哪些文件"总览。
 *
 * 单给 diff 有个结构性毛病：正文被压缩后，模型要从一堆 hunk 里自己归纳出"这次动了三个模块"，
 * 小模型多半归纳不出来，于是 header 写成「修改了一些代码」。文件名 + 状态 + 增删统计是
 * 写 header 真正需要的全部信息，而且几乎不占预算（一行一个文件）。
 */
function buildManifest(diff: string): string {
  const chunks = splitDiff(diff);
  if (chunks.length === 0) return "";

  let added = 0;
  let deleted = 0;
  const lines: string[] = [];
  chunks.slice(0, MAX_MANIFEST_FILES).forEach((chunk) => {
    const stat = countChanges(chunk.body);
    added += stat.added;
    deleted += stat.deleted;
    lines.push(`- ${chunk.path}（${statusOf(chunk.head)}，+${stat.added} −${stat.deleted}）`);
  });
  // 被截掉的也得把账算进总数，否则概览的头尾对不上
  chunks.slice(MAX_MANIFEST_FILES).forEach((chunk) => {
    const stat = countChanges(chunk.body);
    added += stat.added;
    deleted += stat.deleted;
  });

  const head = `本次改动概览（共 ${chunks.length} 个文件，+${added} −${deleted}）：`;
  if (chunks.length > MAX_MANIFEST_FILES) {
    lines.push(`（另有 ${chunks.length - MAX_MANIFEST_FILES} 个文件未列出）`);
  }
  return [head, ...lines].join("\n");
}

/**
 * 拼提示词。
 *
 * 约束写进提示词而不是指望前端修：type 白名单来自仓库规范，模型不按它来就会给出
 * 一个表单当场拦下的 type，那次往返就白费了。
 *
 * `styleSamples` 是这个仓库最近的合规 subject（`type(scope): 描述`）。规则只能约束格式，
 * 语气和粒度得靠仓库自己的既有写法：同一个项目里「修复登录态丢失」和
 * 「fix(auth): 修复 token 过期后仍复用旧缓存的问题」是两种粒度，规则说不清哪个对。
 */
/** 提示词的额外素材：都来自仓库本身，让模型贴合这个仓库的习惯而不是凭空发挥 */
export interface CommitPromptOptions {
  /** 仓库历史用过的 scope（来自 commit_scopes），模型优先复用，减少自造新 scope */
  scopes?: string[];
  /** 仓库 commit.template 的原文，只作结构参考 */
  template?: string;
}

export function buildPrompt(
  diff: string,
  allowedTypes: string[],
  styleSamples: string[] = [],
  budget: number = MAX_DIFF_CHARS,
  options: CommitPromptOptions = {},
): string {
  const allowed =
    allowedTypes.length > 0 ? allowedTypes.join("、") : "（本仓库未限制，按惯例选）";
  const { text, truncated } = shrinkDiff(diff, budget);
  const manifest = buildManifest(diff);
  const scopes = (options.scopes ?? []).map((item) => item.trim()).filter((item) => item !== "");
  const template = (options.template ?? "").trim().slice(0, 800);
  const scopeRule =
    scopes.length > 0
      ? `- scope 只填一个模块名，优先从本仓库用过的 scope 里选：${scopes.join("、")}；都不合适时再按概览里的目录新起一个短名；拿不准就整个括号都不写；`
      : "- scope 只填一个模块名（从概览里的目录判断）；拿不准就整个括号都不写；";
  return [
    "你是一个 Git 提交信息助手。根据本次改动写一条 Conventional Commits 风格的提交信息。",
    "",
    "格式：",
    "- 第一行是 header，形如 `<type>(<scope 可选>): <描述>`，整行**不超过 50 个字符**（一个汉字算 1 个字符，即约 25 个汉字；再长会在 git log 里被截断）；",
    `- type 必须且只能从下面列表里选一个，不要自创：${allowed}`,
    scopeRule,
    "",
    "内容：",
    "- 描述这次改动让项目多出了什么能力、或修掉了什么问题，而不是「改了哪几个文件」；",
    "- 只写 diff 里确实有的东西；看不出意图的改动就平实地写，不要编动机；",
    "- 不要空话：禁止出现「优化代码」「修改代码」「更新文件」「若干处」「提升体验」这类不指向具体行为的说法；",
    "- 不要以「本次」「此次」「这个提交」开头，结尾不要加句号；",
    "- 正文只在有两个以上互不相干的改动时才写：用 `1. ` `2. ` 依次分条，一条一个要点，每条不超过 40 个字符，最多 3 条；只有一个改动就完全省略正文；",
    "- 只输出提交信息本身，不要解释、不要加引号、不要 markdown 代码块。",
    "",
    "示例一（只有一处改动，不写正文）：",
    "feat(sync): 推送失败自动重试三次",
    "",
    "示例二（多处互不相干的改动，写正文）：",
    "feat(diff): 差异支持并排查看",
    "",
    "1. 差异视图可切换统一与并排两种摆法",
    "2. 提交表单接入 AI 生成提交信息",
    "",
    "不要写成这样：",
    "- `update: 修改了一些文件`（等于没说）",
    "- `feat: 优化了 diff 的代码，提升了用户体验`（空话，没说清多出了什么能力）",
    ...(styleSamples.length > 0
      ? [
          "",
          "本仓库最近的提交信息（照这个语气与粒度写，不要照抄内容）：",
          ...styleSamples.map((sample) => `- ${sample}`),
        ]
      : []),
    ...(template
      ? [
          "",
          "本仓库配置了提交模板，输出结构请尽量与它一致（第一行仍写成上面的 header 格式，不要照抄模板里的提示文字）：",
          "模板里的固定脚注行（如 Signed-off-by / Refs / Closes / Fixes）由表单自动补上，输出时不要重复写脚注。",
          "```",
          template,
          "```",
        ]
      : []),
    ...(manifest ? ["", manifest] : []),
    ...(truncated
      ? [
          "",
          "注意：diff 过长已被截断。处理方式是——每个文件都保留文件头与「（N 个 hunk，+A −D）」统计；正文按 hunk 分配额度，每处改动周围都留了几行，被跳过的行标了省略数量；被截断的文件后面还附了「关键行」，那是从完整正文里抽出的函数 / 接口 / 路由 / 注释，用来说明这个文件到底改了什么。锁文件与生成物只给统计。请以文件清单、统计和关键行为准判断范围，正文只是细节，不要臆造你没看到的内容。",
        ]
      : []),
    "",
    "以下是 git diff：",
    "```",
    text,
    "```",
  ].join("\n");
}

/** 拆分提示词里的一个文件。只带分组需要的字段，不把整个 WorkingFile 拖进纯逻辑层。 */
export interface GroupPromptFile {
  path: string;
  indexStatus: string;
  worktreeStatus: string;
  fromPath: string | null;
  untracked: boolean;
}

/** 模型给出的一组：字段与界面上的分组卡片一一对应。 */
export interface GeneratedGroup {
  /** 不在白名单内（或模型没给）时留 null，由用户手选 */
  type: string | null;
  scope: string;
  description: string;
  body: string;
  files: string[];
}

export interface GeneratedGroups {
  groups: GeneratedGroup[];
  /** 模型返回的原文，用于失败排查与"原样展示" */
  raw: string;
}

const STATUS_WORD: Record<string, string> = {
  M: "修改",
  A: "新增",
  D: "删除",
  R: "重命名",
  C: "复制",
  U: "冲突",
};

function describeFile(file: GroupPromptFile): string {
  if (file.fromPath) return `重命名自 ${file.fromPath}`;
  if (file.untracked) return "未跟踪的新文件";
  const parts: string[] = [];
  if (file.indexStatus !== " " && file.indexStatus !== "?") {
    parts.push(`已暂存：${STATUS_WORD[file.indexStatus] ?? file.indexStatus}`);
  }
  if (file.worktreeStatus !== " ") {
    parts.push(`未暂存：${STATUS_WORD[file.worktreeStatus] ?? file.worktreeStatus}`);
  }
  return parts.join("；") || "有改动";
}

/**
 * 拆分提交的提示词。
 *
 * 文件清单先于 diff 给出，且是**完整**的：diff 再压缩也不能丢覆盖范围，
 * 否则模型会把没看见的文件当成不存在，分组必然漏文件。清单里也写明每个文件的状态，
 * 未跟踪文件即使正文被省略，模型仍知道它是个新文件。
 *
 * diff 正文只给 `GROUP_MAX_DIFF_CHARS`：分组靠清单与统计，正文是把它们归类得更准的
 * 辅助材料；预算越小，模型返回越快，撞上超时的机会越少。
 */
export function buildGroupPrompt(
  files: GroupPromptFile[],
  diff: string,
  allowedTypes: string[],
  omitted: string[] = [],
  scopes: string[] = [],
): string {
  const allowed =
    allowedTypes.length > 0 ? allowedTypes.join("、") : "（本仓库未限制，按惯例选）";
  const scopeWords = scopes.map((item) => item.trim()).filter((item) => item !== "");
  const scopeRule =
    scopeWords.length > 0
      ? `scope 可选、只填单个模块名，优先从本仓库用过的 scope 里选：${scopeWords.join("、")}；都不合适时再按目录新起一个短名；`
      : "scope 可选、只填单个模块名；";
  const { text, truncated } = shrinkDiff(diff, GROUP_MAX_DIFF_CHARS);
  const fileLines = files.map((file) => `- ${file.path}（${describeFile(file)}）`);
  return [
    "你是一个 Git 提交拆分助手。下面是一次改动里的全部文件，以及这些改动的 diff。",
    "请按独立的功能点分组，每组之后会单独提交一次。",
    "",
    "要求：",
    "- 只能使用文件清单里的路径，必须逐字复制；不要改写、不要编造；",
    "- 每个文件必须且只能分到一组，一个都不能漏；",
    "- 按功能点分组：新功能、修复、重构、文档、测试各自独立；同一个功能点涉及的文件放进同一组；",
    "- 一个文件里混了多个功能点也只能整文件归入一组（当前按文件拆分，不做行级拆分）；",
    "- 组的顺序就是提交顺序：被依赖的改动放前面，纯文档 / 测试跟在其服务的改动后面；",
    `- 每组给一条 Conventional Commits 信息：type 从白名单选；${scopeRule}header 不超过 50 个字符；描述写这组改动多出了什么能力，不要写「改了哪些文件」，也不要「优化代码」这类空话；`,
    "- body 只在有多个独立改动时写，用有序列表分条（1. 2.），每条不超过 40 个字符，最多 3 条；否则给空字符串；",
    "- 组数尽量少，但不要把互不相干的功能点硬塞在一起。",
    "",
    `type 白名单：${allowed}`,
    "",
    "输出严格的 JSON，不要 markdown 代码块、不要任何解释。格式：",
    '{"groups":[{"type":"feat","scope":"","description":"...","body":"","files":["src/a.ts"]}]}',
    ...(truncated
      ? [
          "",
          "注意：diff 过长已被截断，已按文件分配额度。请只根据看到的内容分组；文件清单仍然是完整的，绝不能漏掉清单里的文件。",
        ]
      : []),
    ...(omitted.length > 0
      ? [
          "",
          `以下未跟踪文件读不到正文，只能按文件名判断：${omitted.join("、")}`,
        ]
      : []),
    "",
    `文件清单（共 ${files.length} 个）：`,
    ...fileLines,
    "",
    "以下是 diff：",
    "```",
    text,
    "```",
  ].join("\n");
}

/**
 * 解析模型返回的分组 JSON。
 *
 * 容错只做三件事：剥掉代码块 / 前后说明、认 `{groups:[...]}` 与裸数组、
 * files 认数组与逗号分隔字符串。**不猜**没给的东西：描述为空或没有文件的组直接丢掉，
 * 因为这种组提交不了，留着只会让界面在提交前报一条更难懂的错。
 */
export function parseCommitGroups(text: string): GeneratedGroups {
  const raw = text.trim();
  if (!raw) return { groups: [], raw };
  const json = extractJson(raw);
  if (!json) return { groups: [], raw };

  let value: unknown;
  try {
    value = JSON.parse(json);
  } catch {
    return { groups: [], raw };
  }

  const items = Array.isArray(value)
    ? value
    : isRecord(value) && Array.isArray(value.groups)
      ? value.groups
      : [];

  const groups: GeneratedGroup[] = [];
  for (const item of items) {
    if (!isRecord(item)) continue;
    const files = parseFiles(item.files);
    const description = stringOf(item.description) || stringOf(item.subject);
    if (files.length === 0 || !description.trim()) continue;

    const parsed = parseCommitMessage(description);
    const type = (stringOf(item.type).trim() || parsed.type || "").toLowerCase();
    groups.push({
      type: type || null,
      scope: stringOf(item.scope).trim() || parsed.scope,
      description: (parsed.type ? parsed.description : description).trim(),
      body: stringOf(item.body).trim() || (parsed.type ? parsed.body : ""),
      files,
    });
  }
  return { groups, raw };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function stringOf(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function parseFiles(value: unknown): string[] {
  const raw = Array.isArray(value)
    ? value.filter((item): item is string => typeof item === "string")
    : typeof value === "string"
      ? value.split(/[,，、\n]/)
      : [];
  const seen = new Set<string>();
  const files: string[] = [];
  for (const item of raw) {
    const path = item.trim().replace(/^\.\//, "");
    if (!path || seen.has(path)) continue;
    seen.add(path);
    files.push(path);
  }
  return files;
}

/** 从可能夹着说明文字 / 代码块的回答里取出第一段配平的 JSON 对象或数组。 */
function extractJson(text: string): string | null {
  const fenced = text.match(/```(?:json)?\s*\n([\s\S]*?)\n?```/i);
  const source = fenced ? fenced[1] : text;

  const objectAt = source.search(/\{\s*"groups"\s*:/);
  const arrayAt = source.search(/\[\s*\{/);
  let start = -1;
  if (objectAt >= 0 && arrayAt >= 0) start = Math.min(objectAt, arrayAt);
  else start = Math.max(objectAt, arrayAt);
  if (start < 0) start = source.search(/[[{]/);
  if (start < 0) return null;

  const open = source[start];
  const close = open === "{" ? "}" : "]";
  let depth = 0;
  let inString = false;
  let escaped = false;
  for (let index = start; index < source.length; index += 1) {
    const char = source[index];
    if (inString) {
      if (escaped) escaped = false;
      else if (char === "\\") escaped = true;
      else if (char === '"') inString = false;
      continue;
    }
    if (char === '"') inString = true;
    else if (char === open) depth += 1;
    else if (char === close) {
      depth -= 1;
      if (depth === 0) return source.slice(start, index + 1);
    }
  }
  return null;
}

/**
 * 解析模型返回的纯文本提交信息。
 *
 * 约定第一行是 header，其余是正文。解析不出的退化策略：整段当 description、type 留空，
 * 让用户手选——宁可少给一个字段，也不要把模型已经写好的内容丢掉重来。
 */
export function parseCommitMessage(text: string): GeneratedCommit {
  const raw = text.trim();
  if (!raw) return { type: null, scope: "", description: "", body: "", raw };

  // 模型很爱把内容包在 ``` 里，先剥掉，否则整段会被当成 description
  const lines = stripFence(raw).split("\n");
  const first = (lines.shift() ?? "").trim();
  const header = first.match(/^([\w-]+)(?:\(([^)]*)\))?:\s*(.+)$/);
  if (!header) return { type: null, scope: "", description: raw, body: "", raw };

  return {
    type: header[1].toLowerCase(),
    scope: (header[2] ?? "").trim(),
    description: tidyDescription(header[3]),
    body: lines.join("\n").trim(),
    raw,
  };
}

/**
 * 去掉模型爱加、但进了 git log 就是噪音的东西：包裹的引号、收尾的句号。
 *
 * 提示词里已经明说了不要，可小模型有一半概率照加；在这里抹掉比让它进提交历史便宜。
 */
function tidyDescription(text: string): string {
  return text
    .trim()
    .replace(/^[「『“"'《]+/, "")
    // 收尾可能是「」。』这种混合的一串，一次按字符集剥完，别指望剥两轮
    .replace(/[」』”"'》。．]+$/, "")
    .trim();
}

function stripFence(text: string): string {
  const fenced = text.match(/^```[^\n]*\n([\s\S]*?)\n?```$/);
  return fenced ? fenced[1] : text;
}

/**
 * 把模型给的 type 收敛到仓库白名单内。匹配不上返回 null，不猜。
 *
 * 前缀匹配是为了兜住白名单与模型词表的常见错位（`feat` ↔ `feature`、`fix` ↔ `bugfix`）。
 * 真有歧义时（白名单同时含 `feat` 和 `feature`）第一个命中即止，宁可让用户手选。
 */
export function normalizeType(type: string | null, allowed: string[]): string | null {
  if (!type) return null;
  // 统一小写再比：模型爱写 `Feat`，白名单里是 `feat`
  const lower = type.trim().toLowerCase();
  if (allowed.length === 0) return lower;
  if (allowed.includes(lower)) return lower;
  const byPrefix = allowed.find((value) => value.startsWith(lower) || lower.startsWith(value));
  return byPrefix ?? null;
}

// ---------------------------------------------------------------- 发布说明（标签说明）

/** 写发布说明要的输入：结构化清单，不是整份 changelog 的 Markdown */
export interface ReleaseNotesInput {
  version: string;
  from: string | null;
  breaking: { description: string; scope: string | null }[];
  sections: {
    heading: string;
    entries: { description: string; scope: string | null }[];
  }[];
}

/**
 * 发布说明的提示词。
 *
 * 三条约束是这类生成最容易跑偏的地方，所以写死在要求里：
 * 1. **不许编**——模型的常识会替它补上"性能提升 30%"这种不存在的结论，而发布说明是要
 *    对着代码负责的文本；
 * 2. **不写版本号与一级标题**——版本号由界面那一个输入框决定，标题由调用方（标签 / Release）
 *    提供，模型再写一遍就是重复；
 * 3. **破坏性变更单独成节**——升级的人只关心这一节，混在新增里等于没写。
 */
export function buildReleaseNotesPrompt(input: ReleaseNotesInput): string {
  const lines: string[] = [];
  lines.push("你在为一个 Git 仓库写这个版本的发布说明（Release Notes）。");
  lines.push("");
  lines.push(`版本：${input.version || "（未定）"}`);
  lines.push(`起始点：${input.from ?? "（第一次发布）"}`);
  lines.push("");
  if (input.breaking.length > 0) {
    lines.push("【破坏性变更】");
    for (const item of input.breaking) {
      lines.push(`- ${item.scope ? `${item.scope}: ` : ""}${item.description}`);
    }
    lines.push("");
  }
  for (const section of input.sections) {
    if (section.entries.length === 0) continue;
    lines.push(`【${section.heading}】`);
    for (const entry of section.entries) {
      lines.push(`- ${entry.scope ? `${entry.scope}: ` : ""}${entry.description}`);
    }
    lines.push("");
  }
  lines.push("要求：");
  lines.push("1. 只写上面清单里出现过的改动。不要添加清单里没有的功能，不要推测影响面，不要编造数据。");
  lines.push(
    "2. 输出 Markdown：先用一到两句话说明这个版本主要做了什么（不超过 80 字，不要用列表）；" +
      "然后按清单里的分组，每组一个 `### 分组名`，条目用 `- ` 起头、一条一行。",
  );
  lines.push(
    "3. 有【破坏性变更】时，最后加一节 `### 升级注意`，逐条写清升级的人要做什么；看不出要做什么就只陈述改了什么。",
  );
  lines.push("4. 不要输出 `# ` 一级标题，不要重复版本号，不要写「本次发布包含」「敬请期待」这类空话。");
  lines.push("5. 不要加 emoji，不要写「由 AI 生成」之类的说明文字。");
  lines.push("6. 全部用中文，措辞粒度与清单里的描述保持一致。");
  return lines.join("\n");
}

/**
 * 发布说明的微调提示词。接在首轮对话后面发，变更清单不用重发——
 * 和提交信息的微调同一个思路：只改被点名的毛病，已写对的部分不重新摇。
 */
export function buildNotesRefinePrompt(kind: RefineKind): string {
  if (kind === "shorter") {
    return [
      "上面这份发布说明太长了，请压缩得更简短。",
      "要求：保留开头的概述与全部破坏性变更，各分组只留最有代表性的条目；",
      "不要删除分组、不要新增清单里没有的内容、不要改变原有措辞的准确性。",
      "只输出发布说明正文，不要解释。",
    ].join("\n");
  }
  return [
    "上面这份发布说明太笼统了，请写得更具体。",
    "要求：点明每个条目具体改了哪个模块 / 哪个行为、解决了什么场景下的问题；",
    "只使用变更清单里确实有的信息，不要编造数据或影响面；",
    "仍然保持 `### 分组名` 与 `- ` 条目的 Markdown 结构，只输出发布说明正文，不要解释。",
  ].join("\n");
}