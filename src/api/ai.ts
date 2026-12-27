import { commitDiff } from "@/api/diff";
import {
  budgetOf,
  buildGroupPrompt,
  buildNotesRefinePrompt,
  buildPrompt,
  buildRefinePrompt,
  buildReleaseNotesPrompt,
  buildRetryPrompt,
  normalizeEndpoint,
  normalizeType,
  parseCommitGroups,
  parseCommitMessage,
  redactKey,
  reviewCommit,
  validateConfig,
  type AiConfig,
  type GeneratedCommit,
  type GeneratedGroups,
  type GroupPromptFile,
  type RefineKind,
  type ReleaseNotesInput,
} from "@/lib/ai";
import { aiApiKeyGet } from "@/api/prefs";
import { aiUsageRecord, type AiUsagePurpose, type AiUsageRecord } from "@/api/usage";

export type {
  AiConfig,
  GeneratedCommit,
  GeneratedGroup,
  GeneratedGroups,
  GroupPromptFile,
  RefineKind,
  ReleaseNotesInput,
} from "@/lib/ai";

/**
 * AI 生成提交信息的网络出口。
 *
 * 请求在前端 `fetch`，不进 Rust 侧：为一个 POST 引入含 TLS 的 HTTP 客户端不划算，
 * 而且这个请求里没有我们必须保密的 git 数据——它本来就要把 diff 发给用户自己配的
 * 那个模型服务。代价是 API Key 过一道 WebView，所以 Key 存在哪、谁能看到它，
 * 在设置页与 README 里都写明了。
 */

/** 会话里的一条消息；只用到 user / assistant 两种角色 */
export interface ChatMessage {
  role: "user" | "assistant";
  content: string;
}

/**
 * 单条提交信息的空闲超时。流式响应里 **60 秒没有收到任何新数据** 才判定失败：
 * 本地小模型慢，但持续在吐字就不该被杀掉。
 */
const REQUEST_TIMEOUT_MS = 60_000;

/** 分组要看整份改动，输出也长一些，给更宽的空闲预算。 */
const GROUP_TIMEOUT_MS = 90_000;

/**
 * 服务端明确不接受某个可选参数（`enable_thinking` / `stream_options`）时用它跳出，
 * 由 `chat` 去掉那个参数重试一次。不并进普通错误：只有"参数不认识"才值得退化，
 * 限流 / 鉴权重试只会把真正的原因盖住。
 */
type OptionalParam = "enable_thinking" | "stream_options";

class UnknownParameter extends Error {
  constructor(
    public readonly param: OptionalParam,
    detail: string,
  ) {
    super(detail);
  }
}

/** 400 响应里同时出现参数名与"不认识"之类的措辞，才认作该参数不被支持 */
const REJECTED_WORD =
  "unknown|unrecogni\\w*|unsupported|unexpected|invalid|not supported|not permitted|extra input\\w*|extra field\\w*|additional propert\\w*|不支持|未知|无效|多余";
function parmRejected(param: string): RegExp {
  return new RegExp(
    `(?:${param})[^。.]{0,60}(?:${REJECTED_WORD})|(?:${REJECTED_WORD})[^。.]{0,60}(?:${param})`,
    "i",
  );
}
const THINKING_REJECTED = parmRejected("enable_thinking");
const STREAM_OPTIONS_REJECTED = parmRejected("stream_options|include_usage");

/** 服务端返回的 token 计数。字段名各家兼容写法略有差异，解析时都认 */
interface TokenUsage {
  promptTokens: number;
  completionTokens: number;
}

/**
 * 服务端正常回了响应（甚至回了 usage）但没有任何正文。
 * 带上 usage 抛出，失败记录才能把已计费的 token 记进去。
 */
class EmptyReplyError extends Error {
  constructor(public readonly usage: TokenUsage | null) {
    super("AI 返回为空，或响应不是 OpenAI 兼容格式，请检查 Base URL 与模型名");
  }
}

/** 调用方可选的钩子：流式增量与取消信号 */
export interface ChatHooks {
  /** 每收到一段增量回调一次，参数是**截至目前**的累计正文（不是这一片的增量） */
  onDelta?: (text: string) => void;
  /** 用户主动取消：触发后请求中断，以 AiCancelled 结束，且不计入失败用量 */
  signal?: AbortSignal;
}

/** 用户主动取消生成（不是故障）：调用方应当静默处理，不弹报错 */
export class AiCancelled extends Error {
  constructor() {
    super("已取消生成");
    this.name = "AiCancelled";
  }
}

/**
 * 瞬时故障（限流 / 5xx / 网络抖动）：值得原样再试一次。
 * 鉴权失败、400、超时不算——重试只会把真正的原因盖住，或者再白等一轮。
 */
class TransientError extends Error {
  constructor(
    message: string,
    public readonly retryAfterMs = 0,
  ) {
    super(message);
  }
}

const RETRY_DELAY_MS = 700;
const MAX_RETRY_DELAY_MS = 5_000;

/** 429 可能带 Retry-After（秒）；按它等，但夹在 0.7–5 秒之间，别把界面卡太久 */
function retryDelayOf(err: TransientError): number {
  return Math.min(MAX_RETRY_DELAY_MS, Math.max(RETRY_DELAY_MS, err.retryAfterMs));
}

/** 可被取消打断的等待 */
function pause(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new AiCancelled());
      return;
    }
    const onAbort = () => {
      clearTimeout(timer);
      reject(new AiCancelled());
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}


/**
 * 真正发请求的唯一出口。校验、取 key、超时、错误脱敏都在这里，
 * 单条生成与拆分分组只负责各自的提示词与解析。
 *
 * `messages` 给的是整段对话而不是一句 prompt：重试要带上上一轮的回答，
 * 只发"你刚才写得不对"模型无从对照，只能瞎猜。
 */
async function chat(
  config: AiConfig,
  messages: ChatMessage[],
  temperature: number,
  timeoutMs: number,
  purpose: AiUsagePurpose,
  hooks?: ChatHooks,
): Promise<string> {
  // API key 不在通用偏好里，单独从 Rust 侧取——减少 key 在 IPC / 日志中的暴露面。
  // prefs_get 返回的 ai.apiKey 恒为空串，校验必须带上刚读到的那一份，
  // 否则设置里明明填过 key 也会被当成未配置。
  const apiKey = (await aiApiKeyGet()).trim();

  // 校验放在发请求的地方而不只在按钮上：任何调用方都必须自己拒「没填全」，
  // 否则换一个入口就会拿着空 key 出门。规则只有一份（lib/ai.ts）。
  const invalid = validateConfig({ ...config, apiKey });
  if (invalid) throw new Error(invalid);

  const payload: Record<string, unknown> = {
    model: config.model.trim(),
    temperature,
    messages,
    stream: true,
    // 让网关在流结束时补一块 usage（choices 为空）；不认这个参数的网关会在 400 里点名，
    // 那时由下面的循环删掉再发一次，不拿"用量统计"去换一次原本能成功的请求
    stream_options: { include_usage: true },
    // 关闭思考模式：百炼等混合思考模型（deepseek-v4 系列、qwen3 系列）默认先吐一大段
    // 思维链，长 diff 下光思考就能吃掉几十秒，把"写一条提交信息"这种格式化任务的等待
    // 拖到超时。这是百炼的扩展参数；不认它的服务会在 400 里点名，那时去掉再发一次。
    enable_thinking: false,
  };

  const startedAt = performance.now();
  let output = "";
  let usage: TokenUsage | null = null;
  let retried = false;
  // 本次尝试已经流出的累计正文：取消时要按它估算已产生的 token
  let partial = "";
  const sink: ChatHooks = {
    signal: hooks?.signal,
    onDelta: (text) => {
      partial = text;
      hooks?.onDelta?.(text);
    },
  };
  try {
    for (;;) {
      try {
        partial = "";
        const res = await post(config, apiKey, payload, timeoutMs, sink);
        output = res.content;
        usage = res.usage;
        break;
      } catch (err) {
        if (hooks?.signal?.aborted || err instanceof AiCancelled) throw new AiCancelled();
        if (err instanceof UnknownParameter) {
          // 只删服务端明确点名不认识的参数，每次重试删一个；两个都删了还报就照常抛
          if (err.param in payload) {
            delete payload[err.param];
            continue;
          }
          // 参数已经删过一次还报不认识：按普通 400 错误抛，别让内部异常类型漏到界面
          throw new Error(`AI 返回 400：${err.message}`);
        }
        // 瞬时故障原样重试一次：429 / 5xx / 网络抖动重试一次通常就过去了
        if (err instanceof TransientError && !retried) {
          retried = true;
          await pause(retryDelayOf(err), hooks?.signal);
          continue;
        }
        throw err;
      }
    }
  } catch (err) {
    if (err instanceof AiCancelled) {
      // 取消时流里可能已经输出了一部分正文：服务端通常按已生成的 token 计费，
      // 按估算记一条失败记录（界面会标「估算」），否则统计会少算；一点没出就不记，免得刷空记录
      if (partial.trim()) {
        recordUsage(config, purpose, messages, partial, null, startedAt, err);
      }
      throw err;
    }
    // 正常回了响应却正文为空时，服务端可能已经计费（带了 usage），随失败记录一起保留
    recordUsage(
      config,
      purpose,
      messages,
      "",
      err instanceof EmptyReplyError ? err.usage : null,
      startedAt,
      err,
    );
    throw err;
  }
  recordUsage(config, purpose, messages, output, usage, startedAt, null);
  return output;
}

/**
 * 最近一次用量记录写入失败的原因：写入失败不能打断生成，但也不能完全无声，
 * 设置页的用量卡片会把它显示出来。由 `dismissUsageWriteError` 手动消掉。
 */
let usageWriteError: string | null = null;
/** 写入序号：并发记录时只有"最近一次发起"的成败决定警告状态，旧失败不盖新成功 */
let usageWriteSeq = 0;
let usageWriteOkSeq = 0;
let usageWriteFailSeq = 0;

export function getUsageWriteError(): string | null {
  return usageWriteError;
}

export function dismissUsageWriteError(): void {
  usageWriteError = null;
  usageWriteOkSeq = usageWriteSeq;
}

/**
 * 把一次逻辑调用的结果记到本机用量表里。
 *
 * 服务端回了 `usage` 就记准确值；没回（老网关 / 部分本地模型）就按字符估算并标 `estimated`，
 * 界面上会把估算值单独标出来。失败请求默认不记 token，只留次数、耗时和原因；
 * 但服务端明确回了 usage 的失败（如正文为空）说明实际已计费，此时 `billed = true` 保留 token。
 * 记录失败只吞掉——用量统计不该让一次已经成功的生成报错。
 */
function recordUsage(
  config: AiConfig,
  purpose: AiUsagePurpose,
  messages: ChatMessage[],
  output: string,
  usage: TokenUsage | null,
  startedAt: number,
  error: unknown,
): void {
  const ok = error === null;
  // 取消时已经流出的正文同样按估算计费（服务端多半已按已生成 token 扣费）
  const partialCancel = error instanceof AiCancelled && output.trim() !== "";
  const billed = (!ok && usage !== null) || partialCancel;
  const message = ok ? "" : error instanceof Error ? error.message : String(error);
  const ts = Date.now();
  const record: AiUsageRecord = {
    ts,
    day: usageDayOf(ts),
    purpose,
    model: config.model.trim(),
    endpointHost: endpointHostOf(config.endpoint),
    promptTokens: ok || billed ? (usage ? usage.promptTokens : estimatePromptTokens(messages)) : 0,
    completionTokens: ok || billed ? (usage ? usage.completionTokens : estimateTokens(output)) : 0,
    estimated: (ok || partialCancel) && usage === null,
    billed,
    durationMs: Math.max(0, Math.round(performance.now() - startedAt)),
    ok,
    error: ok ? null : message.slice(0, 300),
  };
  const seq = ++usageWriteSeq;
  void aiUsageRecord(record).then(
    () => {
      if (seq > usageWriteOkSeq) usageWriteOkSeq = seq;
      if (usageWriteOkSeq > usageWriteFailSeq) usageWriteError = null;
    },
    (err) => {
      const reason =
        err instanceof Error
          ? err.message
          : typeof err === "object" && err !== null && "message" in err
            ? String((err as { message: unknown }).message)
            : String(err);
      if (seq > usageWriteOkSeq) {
        usageWriteFailSeq = Math.max(usageWriteFailSeq, seq);
      }
      // 更新的写入已经成功，或已有更晚发起的失败在显示：旧失败不覆盖当前状态
      if (seq >= usageWriteFailSeq && seq > usageWriteOkSeq) {
        usageWriteError = `AI 用量记录写入失败：${reason}`;
      }
    },
  );
}

/** 本地日期 `YYYY-MM-DD`：按天汇总用本地日历日，跨零点归属用户眼里的"今天" */
function usageDayOf(ts: number): string {
  const d = new Date(ts);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

/** 只留主机名与端口：完整 URL 的查询串里可能带着 token，不该进用量文件 */
function endpointHostOf(endpoint: string): string {
  try {
    return new URL(normalizeEndpoint(endpoint)).host;
  } catch {
    return "";
  }
}

/**
 * 粗略估算 token 数：汉字约 0.7 token/字，其它字符约 4 字符/token。
 * 只在服务端没给 usage 时兜底，精度够看趋势，不适合用于对账。
 */
function estimateTokens(text: string): number {
  let cjk = 0;
  let other = 0;
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    if (
      (code >= 0x2e80 && code <= 0x9fff) ||
      (code >= 0xf900 && code <= 0xfaff) ||
      (code >= 0xff00 && code <= 0xffef)
    ) {
      cjk += 1;
    } else {
      other += 1;
    }
  }
  return Math.ceil(cjk * 0.7 + other / 4);
}

function estimatePromptTokens(messages: ChatMessage[]): number {
  // 每条消息按 OpenAI 的格式额外加几枚角色/分隔符 token
  return messages.reduce((sum, message) => sum + estimateTokens(message.content) + 4, 2);
}

/**
 * 发一次请求并读完响应。
 *
 * 优先按 SSE 流读：只有服务端回 `text/event-stream` 才走流式，否则按普通 JSON 处理
 * （有的网关忽略 `stream: true`）。流式下每收到一块数据就重置空闲计时，总时长不设死。
 */
interface PostResult {
  content: string;
  usage: TokenUsage | null;
}

async function post(
  config: AiConfig,
  apiKey: string,
  body: Record<string, unknown>,
  timeoutMs: number,
  hooks?: ChatHooks,
): Promise<PostResult> {
  const controller = new AbortController();
  const external = hooks?.signal;
  if (external?.aborted) throw new AiCancelled();
  const onExternalAbort = () => controller.abort();
  external?.addEventListener("abort", onExternalAbort, { once: true });

  let timer: ReturnType<typeof setTimeout> | undefined;
  const restart = () => {
    if (timer !== undefined) clearTimeout(timer);
    timer = setTimeout(() => controller.abort(), timeoutMs);
  };
  restart();

  const failure = (err: unknown) => {
    if (external?.aborted || err instanceof AiCancelled) return new AiCancelled();
    if (err instanceof DOMException && err.name === "AbortError") {
      return new Error(`AI 请求超时（${timeoutMs / 1000} 秒没有收到新数据）`);
    }
    const reason = err instanceof Error ? err.message : String(err);
    return new Error(`调用 AI 失败：${redactKey(reason, { ...config, apiKey })}`);
  };

  try {
    let response: Response;
    try {
      response = await fetch(normalizeEndpoint(config.endpoint), {
        method: "POST",
        signal: controller.signal,
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${apiKey}`,
        },
        body: JSON.stringify(body),
      });
    } catch (err) {
      if (external?.aborted) throw new AiCancelled();
      // 超时不重试（再等一轮只是白等）；连接层失败（连不上、DNS、连接被重置）多半是抖动
      if (err instanceof DOMException && err.name === "AbortError") {
        throw failure(err);
      }
      const reason = err instanceof Error ? err.message : String(err);
      throw new TransientError(`调用 AI 失败：${redactKey(reason, { ...config, apiKey })}`);
    }

    if (!response.ok) {
      // 错误响应体多半很小，读完整再脱敏：网关经常把请求头（含 key）原样回显
      const detail = await response.text().catch(() => "");
      const redacted = redactKey(detail, { ...config, apiKey }).slice(0, 200);
      if (response.status === 400) {
        if (THINKING_REJECTED.test(detail)) {
          throw new UnknownParameter("enable_thinking", redacted);
        }
        if (STREAM_OPTIONS_REJECTED.test(detail)) {
          throw new UnknownParameter("stream_options", redacted);
        }
      }
      const message = `AI 返回 ${response.status}：${redacted}`;
      // 限流与网关 / 服务端临时故障值得原样再试一次
      if (response.status === 429 || response.status >= 500) {
        const header = response.headers.get("retry-after") ?? "";
        const seconds = /^\d+$/.test(header.trim()) ? Number(header.trim()) : 0;
        throw new TransientError(message, seconds * 1000);
      }
      throw new Error(message);
    }

    const streamed =
      !!response.body && (response.headers.get("content-type") ?? "").includes("text/event-stream");
    let content: string;
    let usage: TokenUsage | null = null;
    try {
      if (streamed) {
        const got = await readEventStream(response, restart, hooks?.onDelta);
        content = got.content;
        usage = got.usage;
      } else {
        const data = await response.json().catch(() => null);
        content = contentOf(data);
        usage = usageOf(data);
        if (content) hooks?.onDelta?.(content);
      }
    } catch (err) {
      throw failure(err);
    }

    // content 在 OpenAI 规范里是 string，但 tool-call 类响应里会是数组（甚至对象）；
    // 不判类型直接 .trim() 会抛 "content.trim is not a function"，盖掉下面的友好文案。
    if (!content) {
      // 把已解析出的 usage 一并带出去：响应为空不代表没产生计费
      throw new EmptyReplyError(usage);
    }
    return { content, usage };
  } finally {
    if (timer !== undefined) clearTimeout(timer);
    external?.removeEventListener("abort", onExternalAbort);
  }
}

/** 非流式响应取第一段 content；类型不对就当空，交给上面统一报"返回为空"。 */
function contentOf(data: unknown): string {
  const choices = (data as { choices?: { message?: { content?: unknown } }[] } | null)?.choices;
  const raw = choices?.[0]?.message?.content;
  return typeof raw === "string" ? raw.trim() : "";
}

/**
 * 从响应（非流式整包或 SSE 的一块）里取 `usage`。
 *
 * OpenAI 兼容规范是 prompt_tokens / completion_tokens，部分网关用 input_tokens /
 * output_tokens；两种都认，取不到返回 null（交给估算兜底）。
 */
function usageOf(data: unknown): TokenUsage | null {
  const raw = (data as { usage?: Record<string, unknown> } | null)?.usage;
  if (!raw || typeof raw !== "object") return null;
  const count = (value: unknown): number | null =>
    typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.round(value) : null;
  const prompt = count(raw.prompt_tokens ?? raw.input_tokens);
  const completion = count(raw.completion_tokens ?? raw.output_tokens);
  if (prompt === null && completion === null) return null;
  return { promptTokens: prompt ?? 0, completionTokens: completion ?? 0 };
}

/** SSE 的结束标记，用来和"这一段没有正文"（空串）区分开 */
const DONE = Symbol("done");

/**
 * 读 SSE 流，按 `delta.content` 拼出最终文本。
 *
 * 每收到一块数据就重置空闲计时（`restart`）：首包晚到没关系，只要还在吐字就不该
 * abort。`reasoning_content`（思考过程）与心跳注释一律忽略——提交信息只要最终答案。
 */
async function readEventStream(
  response: Response,
  restart: () => void,
  onDelta?: (text: string) => void,
): Promise<{ content: string; usage: TokenUsage | null }> {
  const reader = response.body!.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  let content = "";
  let usage: TokenUsage | null = null;
  let finished = false;
  try {
    while (!finished) {
      const { value, done } = await reader.read();
      if (done) break;
      restart();
      buffer += decoder.decode(value, { stream: true });
      // 事件之间以空行分隔；一个事件可能横跨多个数据块，所以按空行切而不是按行切
      const events = buffer.split(/\r?\n\r?\n/);
      buffer = events.pop() ?? "";
      let progressed = false;
      for (const event of events) {
        const piece = readEvent(event);
        if (piece === DONE) {
          finished = true;
          break;
        }
        if (piece.text) {
          content += piece.text;
          progressed = true;
        }
        if (piece.usage) usage = piece.usage;
      }
      if (progressed) onDelta?.(content);
    }
    // 最后一个事件后面可能没有空行
    if (!finished && buffer.trim()) {
      const piece = readEvent(buffer);
      if (piece !== DONE) {
        if (piece.text) {
          content += piece.text;
          onDelta?.(content);
        }
        if (piece.usage) usage = piece.usage;
      }
    }
  } finally {
    // 提前遇到 [DONE] 或取消时 cancel 掉连接；已经读完则是个空操作
    await reader.cancel().catch(() => undefined);
  }
  return { content: content.trim(), usage };
}

/** 解析一个 SSE 事件里的所有 `data:` 行，返回增量正文与（可能出现的）usage。 */
function readEvent(event: string): { text: string; usage: TokenUsage | null } | typeof DONE {
  let text = "";
  let usage: TokenUsage | null = null;
  for (const line of event.split(/\r?\n/)) {
    if (!line.startsWith("data:")) continue; // 注释(:)、event:、id: 都不关心
    const data = line.slice(5).trim();
    if (!data) continue;
    if (data === "[DONE]") return DONE;
    try {
      const payload = JSON.parse(data) as {
        choices?: { delta?: { content?: unknown } }[];
        usage?: unknown;
      };
      const delta = payload.choices?.[0]?.delta?.content;
      if (typeof delta === "string") text += delta;
      // include_usage 的结束块通常 choices 为空、只带 usage，单独收下来
      const got = usageOf(payload);
      if (got) usage = got;
    } catch {
      // 半截 JSON / 网关自定义心跳：跳过这一行，别让一行坏数据打断整段流
    }
  }
  return { text, usage };
}

/**
 * 一次生成留下的对话现场：首轮提示词 + 模型回答。
 * 「更短 / 更具体」微调接在后面发，diff 不必重发，模型也记得自己刚才写了什么。
 */
export interface CommitConversation {
  messages: ChatMessage[];
  allowedTypes: string[];
}

export interface CommitGeneration {
  result: GeneratedCommit;
  conversation: CommitConversation;
}

export interface CommitRequestOptions {
  /** 仓库历史用过的 scope，喂给提示词优先复用 */
  scopes?: string[];
  /** 仓库 commit.template 原文，只作结构参考 */
  template?: string;
  hooks?: ChatHooks;
}

/**
 * 单条提交信息：带上 diff 与 type 白名单，返回可直接填进表单的一组字段。
 *
 * `styleSamples` 是这个仓库最近的几条合规 subject，只作为语气与粒度的参照：
 * 同一个仓库里「修复登录态丢失」和「fix(auth): 修复 token 过期后仍复用旧缓存」是两种
 * 粒度，规则说不清哪个对，仓库自己的历史说得清。
 */
export async function requestCommitMessage(
  config: AiConfig,
  diff: string,
  allowedTypes: string[],
  styleSamples: string[] = [],
  options: CommitRequestOptions = {},
): Promise<CommitGeneration> {
  const { hooks } = options;
  const messages: ChatMessage[] = [
    {
      role: "user",
      content: buildPrompt(diff, allowedTypes, styleSamples, budgetOf(config), {
        scopes: options.scopes,
        template: options.template,
      }),
    },
  ];
  const firstRaw = await chat(config, messages, 0.2, REQUEST_TIMEOUT_MS, "commit", hooks);
  const first = settle(parseCommitMessage(firstRaw), allowedTypes);
  const conversation: CommitConversation = {
    messages: [...messages, { role: "assistant", content: firstRaw }],
    allowedTypes,
  };

  const problem = reviewCommit(first);
  if (problem === null) return { result: first, conversation };

  // 只重试一次：连「照着示例写」都做不到的模型，问第三遍也只是多花一次钱。
  // 重试把上一轮的回答一起带回去——只发「你写得不对」，模型无从对照，只能瞎猜。
  try {
    const retryMessages: ChatMessage[] = [
      ...conversation.messages,
      { role: "user", content: buildRetryPrompt(first.raw, problem) },
    ];
    const again = await chat(config, retryMessages, 0.2, REQUEST_TIMEOUT_MS, "commit", hooks);
    const second = settle(parseCommitMessage(again), allowedTypes);
    // 重写出来还是不成句，就退回第一版：重试是为了更好，不是为了走个流程
    const result = second.type !== null && second.description !== "" ? second : first;
    return {
      result,
      conversation: {
        messages: [...retryMessages, { role: "assistant", content: again }],
        allowedTypes,
      },
    };
  } catch (err) {
    // 用户主动取消就把取消传出去，别把已经取消的结果当成功返回
    if (err instanceof AiCancelled) throw err;
    // 重试失败不该把已经拿到的那一条一起扔掉
    return { result: first, conversation };
  }
}

/**
 * 连续微调时最多保留最近几条历史消息（不含首轮提示词）。
 * 每轮都重发全部对话会让 token 随点击次数线性上涨，而超过两轮的上下文对「改短一点」已无帮助。
 * 取奇数：`messages` 总长是偶数，去掉首轮后是 [assistant, user, assistant, ...] 的奇数长序列，
 * 从尾部取奇数条仍然以 assistant 开头、以 assistant 结尾，接上新 user 消息后不会出现连续两条 user。
 */
const MAX_REFINE_HISTORY = 5;

/**
 * 保留首轮提示词（diff 在里面）和最近两轮问答。
 */
function trimHistory(messages: ChatMessage[]): ChatMessage[] {
  if (messages.length <= MAX_REFINE_HISTORY + 1) return messages;
  const [first, ...rest] = messages;
  return [first, ...rest.slice(-MAX_REFINE_HISTORY)];
}

/**
 * 基于上一轮结果做定向微调（更短 / 更具体）。复用对话现场而不是重新生成：
 * 只改被点名的毛病，已经写对的部分不会被重摇一遍。
 */
export async function refineCommitMessage(
  config: AiConfig,
  conversation: CommitConversation,
  kind: RefineKind,
  hooks?: ChatHooks,
): Promise<CommitGeneration> {
  const messages: ChatMessage[] = [
    ...trimHistory(conversation.messages),
    { role: "user", content: buildRefinePrompt(kind) },
  ];
  const raw = await chat(config, messages, 0.2, REQUEST_TIMEOUT_MS, "commit", hooks);
  const result = settle(parseCommitMessage(raw), conversation.allowedTypes);
  return {
    result,
    conversation: {
      messages: [...messages, { role: "assistant", content: raw }],
      allowedTypes: conversation.allowedTypes,
    },
  };
}

/** 解析之后统一把 type 收敛进白名单。首次与重试共用，免得两边规则走岔 */
function settle(info: GeneratedCommit, allowedTypes: string[]): GeneratedCommit {
  return { ...info, type: normalizeType(info.type, allowedTypes) };
}

/**
 * 拆分提交的分组。文件清单是完整的，diff 允许被压缩——模型据此决定"哪些文件算一个功能点"。
 * 解析不出任何可用组时直接报错，不把空结果交给界面。
 */
export async function requestCommitGroups(
  config: AiConfig,
  files: GroupPromptFile[],
  diff: string,
  allowedTypes: string[],
  omitted: string[] = [],
  scopes: string[] = [],
  hooks?: ChatHooks,
): Promise<GeneratedGroups> {
  const content = await chat(
    config,
    [{ role: "user", content: buildGroupPrompt(files, diff, allowedTypes, omitted, scopes) }],
    0.1,
    GROUP_TIMEOUT_MS,
    "split",
    hooks,
  );
  const parsed = parseCommitGroups(content);
  if (parsed.groups.length === 0) {
    throw new Error(
      "AI 没有返回可用的分组（需要 {\"groups\":[...]} 形式的 JSON），请重试或换一个模型",
    );
  }
  return {
    raw: parsed.raw,
    groups: parsed.groups.map((group) => ({
      ...group,
      type: normalizeType(group.type, allowedTypes),
    })),
  };
}

/**
 * 一次发布说明生成留下的对话现场：首轮提示词（含变更清单）+ 模型回答。
 * 「更短 / 更具体」微调接在后面发，清单不必重发。
 */
export interface ReleaseNotesConversation {
  messages: ChatMessage[];
}

export interface ReleaseNotesGeneration {
  text: string;
  conversation: ReleaseNotesConversation;
}

/**
 * 让模型把结构化变更清单写成一份发布说明（用作附注标签的正文 / Release 说明）。
 *
 * 输入是**已经分好组、已经过滤掉不合规提交**的清单，不是整份 changelog 的 Markdown：
 * 再让模型去解析一遍 Markdown 只会多一次出错的机会。返回纯文本，界面直接填进
 * 「标签说明」输入框，用户可以再改——生成的结果是草稿，不是最终稿。
 */
export async function requestReleaseNotes(
  config: AiConfig,
  input: ReleaseNotesInput,
  hooks?: ChatHooks,
): Promise<ReleaseNotesGeneration> {
  const messages: ChatMessage[] = [{ role: "user", content: buildReleaseNotesPrompt(input) }];
  const content = await chat(config, messages, 0.3, REQUEST_TIMEOUT_MS, "release", hooks);
  const text = stripFence(content).trim();
  if (!text) {
    throw new Error("AI 没有返回内容，请重试或换一个模型");
  }
  return {
    text,
    conversation: { messages: [...messages, { role: "assistant", content: text }] },
  };
}

/**
 * 发布说明的定向微调（更短 / 更具体）。复用上一轮对话，只改被点名的毛病，
 * 不会把整份说明重新摇一遍。
 */
export async function refineReleaseNotes(
  config: AiConfig,
  conversation: ReleaseNotesConversation,
  kind: RefineKind,
  hooks?: ChatHooks,
): Promise<ReleaseNotesGeneration> {
  const messages: ChatMessage[] = [
    ...trimHistory(conversation.messages),
    { role: "user", content: buildNotesRefinePrompt(kind) },
  ];
  const raw = await chat(config, messages, 0.3, REQUEST_TIMEOUT_MS, "release", hooks);
  const text = stripFence(raw).trim();
  if (!text) {
    throw new Error("AI 没有返回内容，请重试或换一个模型");
  }
  return {
    text,
    conversation: { messages: [...messages, { role: "assistant", content: text }] },
  };
}

/** 模型爱把整段包进 ```markdown 围栏里；填进标签说明时那三个反引号是噪音 */
function stripFence(text: string): string {
  const trimmed = text.trim();
  const fenced = /^```[a-zA-Z]*\n([\s\S]*?)\n```$/.exec(trimmed);
  return fenced ? fenced[1] : trimmed;
}

/**
 * 取待生成用的暂存区 diff。 *
 * 只取已暂存内容（`--cached`），与提交按钮要落盘的范围完全一致：模型不该根据还没
 * `git add` 的草稿编造提交说明。空暂存区在这里就报错，不去问模型。
 */
export async function stagedDiff(repoId: number): Promise<string> {
  const diff = (await commitDiff(repoId)).trim();
  if (!diff) {
    throw new Error("暂存区没有改动：先 git add 要提交的文件，再让 AI 生成");
  }
  return diff;
}

/** 「测试连接」只发一句话，超时给短一点，别让人对着转圈等一分钟 */
const PROBE_TIMEOUT_MS = 20_000;

export interface AiProbeResult {
  /** 往返耗时（毫秒） */
  ms: number;
  /** 模型实际回的内容（截断后用于界面显示） */
  reply: string;
}

/**
 * 「测试连接」：发一条最小的非流式对话，验证 Base URL、API Key 与模型名是否都通。
 *
 * 不写用量统计：这不是真实生成，不该在用量表里占一条记录。
 * 参数退化（服务端不认 `enable_thinking`）与错误脱敏仍走与正式请求同一条 `post`。
 */
export async function probeAiConfig(config: AiConfig): Promise<AiProbeResult> {
  const apiKey = (await aiApiKeyGet()).trim();
  const invalid = validateConfig({ ...config, apiKey });
  if (invalid) throw new Error(invalid);

  const payload: Record<string, unknown> = {
    model: config.model.trim(),
    temperature: 0,
    messages: [{ role: "user", content: "只回复 OK 两个字母，不要解释。" }],
    stream: false,
    enable_thinking: false,
  };
  const startedAt = performance.now();
  for (;;) {
    try {
      const res = await post(config, apiKey, payload, PROBE_TIMEOUT_MS);
      return {
        ms: Math.round(performance.now() - startedAt),
        reply: res.content.trim().replace(/\s+/g, " ").slice(0, 40),
      };
    } catch (err) {
      if (err instanceof UnknownParameter) {
        if (err.param in payload) {
          delete payload[err.param];
          continue;
        }
        throw new Error(`AI 返回 400：${err.message}`);
      }
      throw err;
    }
  }
}
