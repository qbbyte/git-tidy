import { call } from "@/api/client";
import type { AiConfig } from "@/lib/ai";

/** 与 Rust 侧 store/prefs.rs 的 Preferences 一一对应（camelCase）。 */
export type PullStrategy = "ff_only" | "rebase" | "merge";

/** 主题模式：跟随系统 / 月之亮面 / 月之暗面 / 羊皮纸 */
export type ThemeMode = "system" | "light" | "dark" | "sepia";

export interface FlowPrefixes {
  feature: string;
  hotfix: string;
  release: string;
}

export interface Columns {
  refs: boolean;
  author: boolean;
  time: boolean;
  sha: boolean;
}

export interface WindowState {
  width: number;
  height: number;
}

/** 远程认证：跟随系统（ssh-agent / ~/.ssh/config / 凭据管理器），或指定私钥文件 */
export type SshAuth = "system" | "key";

export interface SshConfig {
  auth: SshAuth;
  /** 私钥绝对路径。只记住位置，不复制私钥本身 */
  keyPath: string;
  /** 是否把同样的配置同时写进本机 `~/.ssh/config`（受管块），让终端等其它工具也生效 */
  syncSystem: boolean;
  /** 受管块对应的主机名，空串按 github.com 处理 */
  host: string;
}

/** 外部工具配置：外部编辑器命令模板与冲突合并工具名 */
export interface ToolsConfig {
  /**
   * 编辑器命令模板，支持 `{file}` `{line}` `{col}` 占位；
   * 没写 `{file}` 时文件绝对路径会追加为最后一个参数。空串 = 未配置
   */
  editor: string;
  /** `git mergetool --tool=<name>` 的工具名；空串 = 沿用 git 自己的 merge.tool */
  mergeTool: string;
}

/**
 * AI 接入配置的类型定义只有一份，在 `lib/ai.ts`（那里还管校验与解析）。
 * apiKey 明文存在本地 preferences.json，属本地桌面应用的取舍（详见 Rust 侧注释）。
 */
export type { AiConfig };

export interface Preferences {
  pullStrategy: PullStrategy;
  theme: ThemeMode;
  flowPrefixes: FlowPrefixes;
  autoUpdate: boolean;
  /** 已忽略的新版本号（不带 v）。启动提示命中同一版本就不再弹；null = 没忽略 */
  ignoredUpdateVersion: string | null;
  /** 后台自动抓取：打开仓库 / 窗口回到前台 / 定时静默 fetch，只更新远程跟踪引用 */
  autoFetch: boolean;
  /** 后台抓取间隔（分钟），Rust 侧夹在 1..=120 */
  fetchIntervalMin: number;
  columns: Columns;
  window: WindowState;
  /** 上次打开的仓库 id；null = 没记过，或用户主动关掉了。重启后按它自动开回去 */
  lastRepoId: number | null;
  ai: AiConfig;
  ssh: SshConfig;
  tools: ToolsConfig;
}

export function prefsGet() {
  return call<Preferences>("prefs_get", {});
}

/** 整份覆盖。返回的是实际存进去的值（含被夹取的窗口尺寸） */
export function prefsUpdate(next: Preferences) {
  return call<Preferences>("prefs_update", { next });
}

export function prefsReset() {
  return call<Preferences>("prefs_reset", {});
}

/** 设置文件在哪：设置页要把它显示出来 */
export function prefsPath() {
  return call<string>("prefs_path", {});
}

/** 存储来源：默认系统目录 / 便携模式 / 设置页指定 / 环境变量 / 启动参数 */
export type StorageSource = "default" | "portable" | "config" | "env" | "arg";

export interface StorageInfo {
  source: StorageSource;
  dataDir: string;
}

/** 当前存储来源与数据目录。位置在启动时解析，改完要重启 */
export function storageInfo() {
  return call<StorageInfo>("storage_info", {});
}

/**
 * 指定新的存储根。只写"下次启动用哪儿"，**不搬旧数据**，且下一次启动才生效。
 * 传入的必须是绝对路径（Rust 侧会再校验一次并建目录）。
 */
export function storageSetDataDir(path: string) {
  return call<void>("storage_set_data_dir", { path });
}

/** 清掉设置页指定的存储根，回到便携标记 / 系统默认。同样下一次启动生效 */
export function storageClearDataDir() {
  return call<void>("storage_clear_data_dir", {});
}

/// API key 不再随通用偏好返回，单独管理。
export function aiApiKeyGet() {
  return call<string>("ai_api_key_get", {});
}

export function aiApiKeySet(key: string) {
  return call<void>("ai_api_key_set", { key });
}

/** 一次 SSH 认证探测的结果 */
export interface SshProbe {
  ok: boolean;
  message: string;
  durationMs: number;
  code: number | null;
}

/**
 * 用**当前已保存**的认证配置连一次远端，只做认证、不碰仓库。
 * 设置页拿它回答"填完了能不能用"，所以调用前要先把改动存下去。
 */
export function sshProbe(host: string) {
  return call<SshProbe>("ssh_probe", { host });
}

/** 本机 ssh 配置文件的位置（`~/.ssh/config`）。写的是用户自己的文件，界面上要摆出来 */
export function sshConfigPath() {
  return call<string>("ssh_config_path", {});
}

export function openTerminal(repoId: number) {
  return call<string>("shell_open_terminal", { id: repoId });
}

export const PULL_STRATEGY_LABEL: Record<PullStrategy, string> = {
  ff_only: "只快进（合不进去就停）",
  rebase: "变基",
  merge: "合并（自动造合并提交）",
};
