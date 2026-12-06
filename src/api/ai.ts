import { commitDiff } from "@/api/diff";
import {
  budgetOf,
  buildGroupPrompt,
  buildPrompt,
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
  type ReleaseNotesInput,
} from "@/lib/ai";
import { aiApiKeyGet } from "@/api/prefs";

export type {
  AiConfig,
  GeneratedCommit,
  GeneratedGroup,
  GeneratedGroups,
  GroupPromptFile,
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
 * 服务端明确不接受 `enable_thinking` 时用它跳出，由 `chat` 去掉这个参数重试一次。
 * 不并进普通错误：只有"参数不认识"才值得退化，限流 / 鉴权重试只会把真正的原因盖住。
 */
class UnknownParameter extends Error {}

/** 400 响应里同时出现参数名与"不认识"之类的措辞，才认作该参数不被支持 */
const REJECTED_WORD =
  "unknown|unrecogni\\w*|unsupported|unexpected|invalid|not supported|不支持|未知|无效";
const PARAM_REJECTED = new RegExp(
  `enable_thinking[^。.]{0,60}(?:${REJECTED_WORD})|(?:${REJECTED_WORD})[^。.]{0,60}enable_thinking`,
  "i",
);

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
): Promise<string> {
  // API key 不在通用偏好里，单独从 Rust 侧取——减少 key 在 IPC / 日志中的暴露面。
  // prefs_get 返回的 ai.apiKey 恒为空串，校验必须带上刚读到的那一份，
  // 否则设置里明明填过 key 也会被当成未配置。
  const apiKey = (await aiApiKeyGet()).trim();

  // 校验放在发请求的地方而不只在按钮上：任何调用方都必须自己拒「没填全」，
  // 否则换一个入口就会拿着空 key 出门。规则只有一份（lib/ai.ts）。
  const invalid = validateConfig({ ...config, apiKey });
  if (invalid) throw new Error(invalid);

  const payload = {
    model: config.model.trim(),
    temperature,
    messages,
    stream: true,
  };

  // 关闭思考模式：百炼等混合思考模型（deepseek-v4 系列、qwen3 系列）默认先吐一大段
  // 思维链，长 diff 下光思考就能吃掉几十秒，把"写一条提交信息"这种格式化任务的等待
  // 拖到超时。这是百炼的扩展参数；不认它的服务会在 400 里点名，那时去掉再发一次。
  try {
    return await post(config, apiKey, { ...payload, enable_thinking: false }, timeoutMs);
  } catch (err) {
    if (!(err instanceof UnknownParameter)) throw err;
    return await post(config, apiKey, payload, timeoutMs);
  }
}

/**
 * 发一次请求并读完响应。
 *
 * 优先按 SSE 流读：只有服务端回 `text/event-stream` 才走流式，否则按普通 JSON 处理
 * （有的网关忽略 `stream: true`）。流式下每收到一块数据就重置空闲计时，总时长不设死。
 */
async function post(
  config: AiConfig,
  apiKey: string,
  body: Record<string, unknown>,
  timeoutMs: number,
): Promise<string> {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const restart = () => {
    if (timer !== undefined) clearTimeout(timer);
    timer = setTimeout(() => controller.abort(), timeoutMs);
  };
  restart();

  const failure = (err: unknown) => {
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
      throw failure(err);
    }

    if (!response.ok) {
      // 错误响应体多半很小，读完整再脱敏：网关经常把请求头（含 key）原样回显
      const detail = await response.text().catch(() => "");
      const redacted = redactKey(detail, { ...config, apiKey }).slice(0, 200);
      if (response.status === 400 && PARAM_REJECTED.test(detail)) {
        throw new UnknownParameter(redacted);
      }
      throw new Error(`AI 返回 ${response.status}：${redacted}`);
    }

    const streamed =
      !!response.body && (response.headers.get("content-type") ?? "").includes("text/event-stream");
    let content: string;
    try {
      if (streamed) {
        content = await readEventStream(response, restart);
      } else {
        content = contentOf(await response.json().catch(() => null));
      }
    } catch (err) {
      throw failure(err);
    }

    // content 在 OpenAI 规范里是 string，但 tool-call 类响应里会是数组（甚至对象）；
    // 不判类型直接 .trim() 会抛 "content.trim is not a function"，盖掉下面的友好文案。
    if (!content) {
      throw new Error("AI 返回为空，或响应不是 OpenAI 兼容格式，请检查 Base URL 与模型名");
    }
    return content;
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

/** 非流式响应取第一段 content；类型不对就当空，交给上面统一报"返回为空"。 */
function contentOf(data: unknown): string {
  const choices = (data as { choices?: { message?: { content?: unknown } }[] } | null)?.choices;
  const raw = choices?.[0]?.message?.content;
  return typeof raw === "string" ? raw.trim() : "";
}

/** SSE 的结束标记，用来和"这一段没有正文"（空串）区分开 */
const DONE = Symbol("done");

/**
 * 读 SSE 流，按 `delta.content` 拼出最终文本。
 *
 * 每收到一块数据就重置空闲计时（`restart`）：首包晚到没关系，只要还在吐字就不该
 * abort。`reasoning_content`（思考过程）与心跳注释一律忽略——提交信息只要最终答案。
 */
async function readEventStream(response: Response, restart: () => void): Promise<string> {
  const reader = response.body!.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  let content = "";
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
      for (const event of events) {
        const piece = readEvent(event);
        if (piece === DONE) {
          finished = true;
          break;
        }
        content += piece;
      }
    }
    // 最后一个事件后面可能没有空行
    if (!finished && buffer.trim()) {
      const piece = readEvent(buffer);
      if (piece !== DONE) content += piece;
    }
  } finally {
    // 提前遇到 [DONE] 时 cancel 掉连接；已经读完则是个空操作
    await reader.cancel().catch(() => undefined);
  }
  return content.trim();
}

/** 解析一个 SSE 事件里的所有 `data:` 行，返回增量正文 / DONE / 空串。 */
function readEvent(event: string): string | typeof DONE {
  let text = "";
  for (const line of event.split(/\r?\n/)) {
    if (!line.startsWith("data:")) continue; // 注释(:)、event:、id: 都不关心
    const data = line.slice(5).trim();
    if (!data) continue;
    if (data === "[DONE]") return DONE;
    try {
      const payload = JSON.parse(data) as {
        choices?: { delta?: { content?: unknown } }[];
      };
      const delta = payload.choices?.[0]?.delta?.content;
      if (typeof delta === "string") text += delta;
    } catch {
      // 半截 JSON / 网关自定义心跳：跳过这一行，别让一行坏数据打断整段流
    }
  }
  return text;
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
): Promise<GeneratedCommit> {
  const messages: ChatMessage[] = [
    {
      role: "user",
      content: buildPrompt(diff, allowedTypes, styleSamples, budgetOf(config)),
    },
  ];
  const first = settle(parseCommitMessage(await chat(config, messages, 0.2, REQUEST_TIMEOUT_MS)), allowedTypes);

  const problem = reviewCommit(first);
  if (problem === null) return first;

  // 只重试一次：连「照着示例写」都做不到的模型，问第三遍也只是多花一次钱。
  // 重试把上一轮的回答一起带回去——只发「你写得不对」，模型无从对照，只能瞎猜。
  try {
    const again = await chat(
      config,
      [
        ...messages,
        { role: "assistant", content: first.raw },
        { role: "user", content: buildRetryPrompt(first.raw, problem) },
      ],
      0.2,
      REQUEST_TIMEOUT_MS,
    );
    const second = settle(parseCommitMessage(again), allowedTypes);
    // 重写出来还是不成句，就退回第一版：重试是为了更好，不是为了走个流程
    return second.type !== null && second.description !== "" ? second : first;
  } catch {
    // 重试失败不该把已经拿到的那一条一起扔掉
    return first;
  }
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
): Promise<GeneratedGroups> {
  const content = await chat(
    config,
    [{ role: "user", content: buildGroupPrompt(files, diff, allowedTypes, omitted) }],
    0.1,
    GROUP_TIMEOUT_MS,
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
 * 让模型把结构化变更清单写成一份发布说明（用作附注标签的正文 / Release 说明）。
 *
 * 输入是**已经分好组、已经过滤掉不合规提交**的清单，不是整份 changelog 的 Markdown：
 * 再让模型去解析一遍 Markdown 只会多一次出错的机会。返回纯文本，界面直接填进
 * 「标签说明」输入框，用户可以再改——生成的结果是草稿，不是最终稿。
 */
export async function requestReleaseNotes(
  config: AiConfig,
  input: ReleaseNotesInput,
): Promise<string> {
  const content = await chat(
    config,
    [{ role: "user", content: buildReleaseNotesPrompt(input) }],
    0.3,
    REQUEST_TIMEOUT_MS,
  );
  const text = stripFence(content).trim();
  if (!text) {
    throw new Error("AI 没有返回内容，请重试或换一个模型");
  }
  return text;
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
