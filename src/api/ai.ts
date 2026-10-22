import { commitDiff } from "@/api/diff";
import {
  buildGroupPrompt,
  buildPrompt,
  normalizeEndpoint,
  normalizeType,
  parseCommitGroups,
  parseCommitMessage,
  redactKey,
  validateConfig,
  type AiConfig,
  type GeneratedCommit,
  type GeneratedGroups,
  type GroupPromptFile,
} from "@/lib/ai";
import { aiApiKeyGet } from "@/api/prefs";

export type {
  AiConfig,
  GeneratedCommit,
  GeneratedGroup,
  GeneratedGroups,
  GroupPromptFile,
} from "@/lib/ai";

/**
 * AI 生成提交信息的网络出口。
 *
 * 请求在前端 `fetch`，不进 Rust 侧：为一个 POST 引入含 TLS 的 HTTP 客户端不划算，
 * 而且这个请求里没有我们必须保密的 git 数据——它本来就要把 diff 发给用户自己配的
 * 那个模型服务。代价是 API Key 过一道 WebView，所以 Key 存在哪、谁能看到它，
 * 在设置页与 README 里都写明了。
 */

/** 单条提交信息的超时。取 60 秒：本地小模型慢，但让用户对着表单干等更久没有意义。 */
const REQUEST_TIMEOUT_MS = 60_000;

/** 分组要看整份改动，输出也长一些，给它更宽的预算。 */
const GROUP_TIMEOUT_MS = 90_000;

/**
 * 真正发请求的唯一出口。校验、取 key、超时、错误脱敏都在这里，
 * 单条生成与拆分分组只负责各自的提示词与解析。
 */
async function chat(
  config: AiConfig,
  prompt: string,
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

  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);

  let response: Response;
  try {
    response = await fetch(normalizeEndpoint(config.endpoint), {
      method: "POST",
      signal: controller.signal,
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${apiKey}`,
      },
      body: JSON.stringify({
        model: config.model.trim(),
        temperature,
        messages: [{ role: "user", content: prompt }],
      }),
    });
  } catch (err) {
    if (err instanceof DOMException && err.name === "AbortError") {
      throw new Error(`AI 请求超时（${timeoutMs / 1000} 秒未返回）`);
    }
    const reason = err instanceof Error ? err.message : String(err);
    throw new Error(`调用 AI 失败：${redactKey(reason, { ...config, apiKey })}`);
  } finally {
    clearTimeout(timer);
  }

  if (!response.ok) {
    const detail = await response.text().catch(() => "");
    throw new Error(
      `AI 返回 ${response.status}：${redactKey(detail, { ...config, apiKey }).slice(0, 200)}`,
    );
  }

  const data = (await response.json().catch(() => null)) as {
    choices?: { message?: { content?: unknown } }[];
  } | null;
  // content 在 OpenAI 规范里是 string，但 tool-call 类响应里会是数组（甚至对象）；
  // 不判类型直接 .trim() 会抛 "content.trim is not a function"，盖掉下面的友好文案。
  const rawContent = data?.choices?.[0]?.message?.content;
  const content = typeof rawContent === "string" ? rawContent.trim() : "";
  if (!content) {
    throw new Error("AI 返回为空，或响应不是 OpenAI 兼容格式，请检查 Base URL 与模型名");
  }
  return content;
}

/** 单条提交信息：带上 diff 与 type 白名单，返回可直接填进表单的一组字段。 */
export async function requestCommitMessage(
  config: AiConfig,
  diff: string,
  allowedTypes: string[],
): Promise<GeneratedCommit> {
  const content = await chat(
    config,
    buildPrompt(diff, allowedTypes),
    0.2,
    REQUEST_TIMEOUT_MS,
  );
  const parsed = parseCommitMessage(content);
  parsed.type = normalizeType(parsed.type, allowedTypes);
  return parsed;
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
    buildGroupPrompt(files, diff, allowedTypes, omitted),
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
 * 取待生成用的暂存区 diff。
 *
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
