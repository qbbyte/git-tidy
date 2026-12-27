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
  durationMs: number;
  ok: boolean;
  error: string | null;
}

/** 本机 AI 用量记录，按时间从旧到新 */
export function aiUsageList() {
  return call<AiUsageRecord[]>("ai_usage_list", {});
}

/** 记一条用量（前端发请求，拿到结果或失败后回写）。失败不影响主流程 */
export function aiUsageRecord(record: AiUsageRecord) {
  return call<void>("ai_usage_record", { record });
}

/** 清空本机用量记录 */
export function aiUsageClear() {
  return call<void>("ai_usage_clear", {});
}
