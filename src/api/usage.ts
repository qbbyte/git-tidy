import { call } from "@/api/client";

/** AI 请求的用途，和界面上的统计分组一一对应 */
export type AiUsagePurpose = "commit" | "split" | "release";

/** 一条 AI 用量记录（与 Rust 侧 store/usage.rs 的 UsageRecord 对应） */
export interface AiUsageRecord {
  /** Unix 毫秒 */
  ts: number;
  purpose: AiUsagePurpose;
  model: string;
  /** 只记主机与端口，不记完整 URL */
  endpointHost: string;
  promptTokens: number;
  completionTokens: number;
  /** 服务端没回 usage，token 数是按字符估的 */
  estimated: boolean;
  /** 本地日期 `YYYY-MM-DD`，用于按天汇总；旧记录可能为空串 */
  day: string;
  /** 失败但服务端明确回了 usage：token 仍计入消耗 */
  billed: boolean;
  durationMs: number;
  ok: boolean;
  error: string | null;
}

/** 本机 AI 用量记录，按时间从旧到新 */
export function aiUsageList() {
  return call<AiUsageRecord[]>("ai_usage_list", {});
}

/** 单个维度（用途 / 模型）的累计用量 */
export interface AiUsageBucket {
  requests: number;
  failed: number;
  /** 失败但服务端回了 usage（已计费）的请求数；与 failed 有重叠 */
  billed: number;
  estimated: number;
  promptTokens: number;
  completionTokens: number;
}

/** 全部历史累计（不受明细 2000 条上限影响） */
export interface AiUsageTotals {
  requests: number;
  failed: number;
  estimated: number;
  promptTokens: number;
  completionTokens: number;
  byPurpose: Record<string, AiUsageBucket>;
  byModel: Record<string, AiUsageBucket>;
  /** 按本地日期（YYYY-MM-DD）分桶的历史；没有值时视为空 */
  byDay?: Record<string, AiUsageTotals>;
}

/** 读全部历史的累计用量与分维度汇总 */
export function aiUsageTotals() {
  return call<AiUsageTotals>("ai_usage_totals", {});
}

/** 记一条用量（前端发请求，拿到结果或失败后回写）。失败不影响主流程 */
export function aiUsageRecord(record: AiUsageRecord) {
  return call<void>("ai_usage_record", { record });
}

/** 清空本机用量记录（明细与累计一起清） */
export function aiUsageClear() {
  return call<void>("ai_usage_clear", {});
}

/** 把 CSV 写到用户选定的导出路径 */
export function aiUsageExport(path: string, content: string) {
  return call<void>("ai_usage_export", { path, content });
}
